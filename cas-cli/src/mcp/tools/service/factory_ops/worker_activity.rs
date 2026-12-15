//! Worker activity timestamps, inbox classification and status alerts.

use super::*;

/// cas-1ec7: check whether the event log shows recent I/O progress
/// (file edits or git commits) for the given agent session ID.
///
/// Used in `factory_worker_status` to suppress stale-detection for workers
/// that are in long CPU-bound operations (e.g., `cargo build`/`cargo test`
/// stretches that extend past the 30s heartbeat threshold). Heartbeat lag
/// alone is insufficient evidence of death when observable I/O is
/// progressing within the same window.
///
/// `events` should be pre-filtered to the stale time window (caller queries
/// `list_since(now - WORKER_STALE_SECS, …)` once and passes the slice here
/// to avoid one DB round-trip per agent).
///
/// Matching is done by `session_id == agent_id` (the CC session UUID, set
/// identically in `agent.id` and `event.session_id` since daemon.rs stores
/// both from the same session_id field).
pub(crate) fn has_recent_worker_io_activity(events: &[cas_types::Event], agent_id: &str) -> bool {
    use cas_types::EventType;
    events.iter().any(|e| {
        matches!(
            e.event_type,
            EventType::WorkerFileEdited | EventType::WorkerGitCommit
        ) && e.session_id.as_deref() == Some(agent_id)
    })
}

/// Return the age (seconds) and a short phase label of the worker's most recent
/// observable activity event (cas-86c5).
///
/// Scans `events` for any event whose `session_id == agent_id` and returns
/// `Some((elapsed_secs, phase))` for the freshest match, where `phase` is a
/// short human-readable label:
///
/// | EventType           | phase label |
/// |---------------------|-------------|
/// | WorkerFileEdited    | "editing"   |
/// | WorkerGitCommit     | "checkpoint"|
/// | WorkerSubagentSpawned / Completed | "spawning subagent" |
/// | anything else       | "activity"  |
///
/// Returns `None` when no matching event exists in the provided slice (which
/// the caller is expected to pre-filter to a reasonable recency window).
///
/// This is used in `factory_worker_status` to surface "last activity: Xs ago
/// (phase)" so a supervisor can distinguish a worker that is actively
/// investigating (no edits yet, but fresh checkpoint events) from one that is
/// truly stalled (no events of any kind for minutes).
pub(crate) fn last_worker_activity_secs(
    events: &[cas_types::Event],
    agent_id: &str,
) -> Option<(i64, &'static str)> {
    use cas_types::EventType;
    events
        .iter()
        .filter(|e| e.session_id.as_deref() == Some(agent_id) || e.entity_id == agent_id)
        .map(|e| {
            let elapsed = (chrono::Utc::now() - e.created_at).num_seconds().max(0);
            let phase: &'static str = match e.event_type {
                EventType::WorkerFileEdited => "editing",
                EventType::WorkerGitCommit => "checkpoint",
                EventType::WorkerSubagentSpawned | EventType::WorkerSubagentCompleted => {
                    "spawning subagent"
                }
                _ => "activity",
            };
            (elapsed, phase)
        })
        .min_by_key(|(elapsed, _)| *elapsed)
}

/// cas-a653 / cas-c2c2: fold transcript-freshness activity into
/// `last_worker_activity_secs` for **every** harness.
///
/// HISTORY: cas-a653 originally gated this on
/// `!HarnessCapabilities::supports_hooks` (Codex only), reasoning that
/// hook-capable harnesses (Claude, Grok) always get a Cassy event recorded
/// for their real work. That reasoning was falsified live, on this
/// factory, on the shipped binary: Claude worker `interrupt-fixer` was
/// reported `last activity: 401s ago ⚠ STALLED` at 2026-07-27T21:29:20Z
/// while its transcript's last record was 21:29:18.757Z — two seconds
/// earlier — with tool calls in every single minute since 21:22 (cas-c2c2).
/// The real defect was never "Codex has no hooks"; it's that Cassy's
/// **event store** only gets a row for the specific tool-use classes its
/// hooks are wired to translate into `WorkerFileEdited`/`WorkerGitCommit`/
/// subagent events (see `hooks::handlers`). A worker whose whole stretch of
/// work is e.g. `Bash`-driving a nested TUI — as `interrupt-fixer` was,
/// reproducing cas-4208 — produces tool calls the transcript records in
/// real time but that never touch the event store at all, hook support
/// notwithstanding. So the freeze is generic, not Codex-specific.
///
/// Fix: reuse the SAME primitive `cas factory is-wedged` / the director's
/// stall gate already trust — `wedged::effective_transcript_age`, which is
/// itself already harness-aware (Grok's `signals.json`-preferring path vs
/// Claude/Codex's plain transcript mtime, see `wedged::grok_activity_age`)
/// — against the worker's own resolved transcript/rollout path, and take
/// whichever of (event-store age, transcript age) is FRESHER (smaller).
/// Applying this universally, rather than re-gating on harness, is what
/// AC#2 requires this time; the harness dispatch now lives entirely inside
/// `effective_transcript_age` (AC#6 — Claude/Grok/Codex freshness-window
/// differences stay exactly where `wedged.rs` already defines them, this
/// function never re-derives or flattens them).
///
/// `None` in, `None` out when neither signal resolves — this never invents
/// an activity age from nothing.
pub(crate) fn last_worker_activity_secs_with_transcript(
    events: &[cas_types::Event],
    agent_id: &str,
    cli: cas_mux::SupervisorCli,
    transcript_path: Option<&std::path::Path>,
) -> Option<(i64, &'static str)> {
    let event_based = last_worker_activity_secs(events, agent_id);
    let Some(path) = transcript_path else {
        return event_based;
    };
    let Some(transcript_age) = crate::cli::factory::wedged::effective_transcript_age(path, cli)
    else {
        return event_based;
    };
    let transcript_secs = transcript_age.as_secs() as i64;
    match event_based {
        Some((secs, phase)) if secs <= transcript_secs => Some((secs, phase)),
        _ => Some((transcript_secs, "activity")),
    }
}

/// Fold the latest parsed harness turn-start watermark into stall freshness.
///
/// Transcript mtime remains useful for tool activity, but a concrete turn
/// record is stronger evidence and is the signal that makes Claude workers
/// participate in the same stall classification as Codex and Grok.
pub(super) fn last_worker_activity_secs_with_harness_turn(
    events: &[cas_types::Event],
    agent_id: &str,
    cli: cas_mux::SupervisorCli,
    transcript_path: Option<&std::path::Path>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<(i64, &'static str)> {
    let activity =
        last_worker_activity_secs_with_transcript(events, agent_id, cli, transcript_path);
    let turn_start = transcript_path
        .and_then(|path| {
            crate::mcp::tools::service::harness_observation::latest_turn_observations(path, cli)
                .wake
        })
        .map(|wake| ((now - wake.at).num_seconds().max(0), "turn start"));

    match (activity, turn_start) {
        (Some(existing), Some(turn)) if existing.0 <= turn.0 => Some(existing),
        (_, Some(turn)) => Some(turn),
        (existing, None) => existing,
    }
}

/// Latest explicit file-edit event for one worker.
pub(super) fn latest_worker_file_write_at(
    events: &[cas_types::Event],
    agent_id: &str,
) -> Option<chrono::DateTime<chrono::Utc>> {
    events
        .iter()
        .filter(|event| {
            event.event_type == cas_types::EventType::WorkerFileEdited
                && (event.session_id.as_deref() == Some(agent_id) || event.entity_id == agent_id)
        })
        .map(|event| event.created_at)
        .max()
}

pub(super) fn format_worker_progress_timestamps(
    last_outbound: Option<chrono::DateTime<chrono::Utc>>,
    last_file_write: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let render = |label: &str, at: Option<chrono::DateTime<chrono::Utc>>| match at {
        Some(at) => format!(
            "\n    {label}: {} ({}s ago)",
            at.to_rfc3339(),
            (now - at).num_seconds().max(0)
        ),
        None => format!("\n    {label}: unobserved"),
    };
    format!(
        "{}{}",
        render("last outbound message", last_outbound),
        render("last file write", last_file_write)
    )
}

/// Render the latest real harness turn observation for `worker_status`.
///
/// This is intentionally separate from `last activity`: transcript mtime is
/// useful freshness evidence, but it does not name the state transition a
/// supervisor needs when diagnosing a swallowed delivery. Only parsed harness
/// records reach this line; an unresolved artifact remains explicitly
/// unobserved.
pub(super) fn format_harness_turn_observation(
    cli: cas_mux::SupervisorCli,
    artifact_path: Option<&std::path::Path>,
) -> String {
    format_harness_turn_observation_at(cli, artifact_path, chrono::Utc::now())
}

pub(super) fn format_harness_turn_observation_at(
    cli: cas_mux::SupervisorCli,
    artifact_path: Option<&std::path::Path>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let Some(path) = artifact_path else {
        return format!(
            "\n    harness turn: unobserved ({} artifact unresolved)",
            cli.backend().name()
        );
    };
    let observations =
        crate::mcp::tools::service::harness_observation::latest_turn_observations(path, cli);
    let Some(wake) = observations.wake else {
        let completion = observations
            .completion
            .map_or_else(String::new, |completion| {
                format!(
                    "; completion observed at {} from {}",
                    completion.at.to_rfc3339(),
                    completion.evidence
                )
            });
        return format!(
            "\n    harness turn: unobserved (resolved {} artifact has no authoritative turn-start record{})",
            cli.backend().name(),
            completion
        );
    };
    let age = (now - wake.at).num_seconds().max(0);
    let reaction = observations.reaction.map_or_else(
        || "reaction unobserved".to_string(),
        |reaction| format!("reaction observed at {}", reaction.at.to_rfc3339()),
    );
    let completion = observations.completion.map_or_else(
        || "completion unobserved".to_string(),
        |completion| format!("completion observed at {}", completion.at.to_rfc3339()),
    );
    format!(
        "\n    harness turn: started {age}s ago at {} ({reaction}; {completion}; artifact-backed: {})",
        wake.at.to_rfc3339(),
        wake.evidence
    )
}

/// cas-78bf: elapsed time for the sustained assigned-but-unstarted state.
///
/// Assignment and the most recent harness-aware activity are both valid
/// baselines; whichever is newer starts (or resets) the quiet window. An
/// in-flight tool call is direct busy evidence and suppresses escalation.
pub(super) fn assigned_unstarted_elapsed_secs(
    assigned_at: chrono::DateTime<chrono::Utc>,
    last_activity_secs_ago: Option<i64>,
    threshold_secs: i64,
    in_flight_tool_call: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<i64> {
    if in_flight_tool_call {
        return None;
    }
    let assigned_elapsed = (now - assigned_at).num_seconds();
    if assigned_elapsed < 0 {
        return None;
    }
    let quiet_elapsed = last_activity_secs_ago
        .map(|activity_elapsed| assigned_elapsed.min(activity_elapsed))
        .unwrap_or(assigned_elapsed);
    (quiet_elapsed >= threshold_secs).then_some(assigned_elapsed)
}

pub(super) fn format_assigned_unstarted_status(
    task_id: &str,
    elapsed_secs: i64,
    threshold_secs: i64,
) -> String {
    format!(
        "\n    ⚠ ASSIGNED BUT UNSTARTED: {task_id} was assigned {elapsed_secs}s ago and remains unstarted with no recent activity (threshold: {threshold_secs}s; possible missed wake — inspect the queued task message)"
    )
}

/// cas-e728 (GH #105): does this harness publish an authoritative turn-start
/// artifact Cassy can read?
///
/// Every harness with a transcript publishes a readable turn-start artifact:
/// Codex and Grok use rollout/signals records, Claude uses top-level textual
/// `user` records (tool-result user records are excluded by the parser), and
/// agy uses `USER_INPUT`/`SYSTEM_MESSAGE` steps in its brain transcript. This
/// keeps stall classification artifact-backed instead of inferring wake state
/// from inbox persistence.
pub(super) fn harness_publishes_turn_start(cli: cas_mux::SupervisorCli) -> bool {
    matches!(
        cli,
        cas_mux::SupervisorCli::Claude
            | cas_mux::SupervisorCli::Codex
            | cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::Agy
    )
}

/// How many unseen inbox rows `worker_status` reads per worker in order to
/// classify them. Status is a human-facing summary, not a mailbox dump; past
/// this depth the exact composition of the backlog changes no verdict (a
/// worker with 200 unread rows is in trouble either way), and the authoritative
/// unread COUNT still comes from the store, so nothing is silently lost.
pub(super) const WORKER_INBOX_PEEK_LIMIT: usize = 200;

/// cas-f08d (GH #147): a live, not-yet-due reminder the worker is waiting on.
///
/// This is the receipt for the wait pattern every worker is told to follow —
/// act once, arm a reminder, end the turn — and it is the only evidence Cassy
/// has that a silent Claude worker went quiet ON PURPOSE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingReminderWait {
    /// Reminder ID, as the supervisor sees it in `remind_list`.
    pub(super) id: i64,
    /// Seconds until it fires (always > 0; due/overdue reminders are excluded).
    pub(super) due_in_secs: i64,
    /// When the reminder was armed. A reminder armed AFTER an unread reminder
    /// delivery is proof the worker woke, acted on that delivery, and re-armed:
    /// the row is stale bookkeeping, not unheard mail.
    pub(super) armed_at: chrono::DateTime<chrono::Utc>,
}

/// A single unseen prompt-queue row, reduced to what classification needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UnseenDelivery {
    /// Whether this row is a fired-reminder delivery rather than a message
    /// somebody sent the worker.
    pub(super) is_reminder_delivery: bool,
    pub(super) created_at: chrono::DateTime<chrono::Utc>,
}

impl UnseenDelivery {
    pub(super) fn from_queued(prompt: &cas_store::QueuedPrompt) -> Self {
        Self {
            is_reminder_delivery: is_reminder_delivery(&prompt.prompt),
            created_at: prompt.created_at,
        }
    }
}

/// A worker's inbox as `worker_status` reasons about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct WorkerInbox {
    /// Unread rows that still mean something — reminder deliveries the worker
    /// has demonstrably consumed are excluded (cas-f08d).
    pub(super) unread: usize,
    /// Age of the oldest such row.
    pub(super) oldest_unread_secs: Option<i64>,
    /// Set only when the worker is holding a live reminder and has nothing
    /// genuinely unread: the sanctioned wait, not a stall.
    pub(super) reminder_wait: Option<PendingReminderWait>,
}

/// Whether a queued prompt is the factory daemon delivering a fired reminder.
///
/// The wire format is owned by `cas_store`, which also writes it in
/// `fire_reminder` — producer and classifier share one definition on purpose,
/// so a future wording change fails to compile instead of silently reviving
/// this false positive.
pub(super) fn is_reminder_delivery(prompt: &str) -> bool {
    cas_store::parse_reminder_delivery_id(prompt).is_some()
}

/// cas-f08d (GH #147): decide what a worker's unseen rows actually mean.
///
/// The rule that keeps the wedge alarm honest: presence of a pending reminder
/// NEVER suppresses anything on its own. A reminder delivery is discounted only
/// when the worker armed a NEW reminder after that delivery arrived — that
/// ordering is the proof of wake. Anything else (a work message, a reminder
/// delivery with no later re-arm) stays unread and keeps its alarm.
///
/// `total_unread` and `store_oldest` are the store's authoritative figures;
/// `rows` is a bounded peek of the same set, so a backlog deeper than
/// [`WORKER_INBOX_PEEK_LIMIT`] can only ever under-discount — never invent
/// silence that is not there.
pub(super) fn classify_worker_inbox(
    total_unread: usize,
    store_oldest: Option<i64>,
    rows: &[UnseenDelivery],
    pending: Option<PendingReminderWait>,
    now: chrono::DateTime<chrono::Utc>,
) -> WorkerInbox {
    let consumed = |row: &UnseenDelivery| {
        row.is_reminder_delivery && pending.is_some_and(|wait| wait.armed_at > row.created_at)
    };
    let discounted = rows.iter().filter(|row| consumed(row)).count();
    let unread = total_unread.saturating_sub(discounted);
    let oldest_unread_secs = if unread == 0 {
        None
    } else {
        rows.iter()
            .find(|row| !consumed(row))
            .map(|row| (now - row.created_at).num_seconds().max(0))
            // Every peeked row was discounted yet the store still counts
            // unread rows beyond the peek window: keep the store's age rather
            // than reporting none.
            .or(store_oldest)
    };
    WorkerInbox {
        unread,
        oldest_unread_secs,
        reminder_wait: if unread == 0 { pending } else { None },
    }
}

/// Live, not-yet-due time-based reminders per target agent ID.
///
/// Only TIME-based reminders qualify. An event-based reminder may never fire at
/// all, so holding one proves nothing about whether the worker is awake — using
/// it to suppress the wedge alarm would mask a genuinely dead worker forever.
/// Where a worker holds several, the soonest-due one is reported: that is the
/// one that decides how long the quiet is expected to last.
pub(super) fn pending_reminder_waits(
    cas_root: &std::path::Path,
    now: chrono::DateTime<chrono::Utc>,
) -> std::collections::HashMap<String, PendingReminderWait> {
    use crate::store::open_reminder_store;

    let Ok(store) = open_reminder_store(cas_root) else {
        return std::collections::HashMap::new();
    };
    let Ok(pending) = store.list_all_pending() else {
        return std::collections::HashMap::new();
    };
    let mut waits: std::collections::HashMap<String, PendingReminderWait> =
        std::collections::HashMap::new();
    for reminder in pending {
        if reminder.trigger_type != cas_store::ReminderTriggerType::Time {
            continue;
        }
        let Some(trigger_at) = reminder.trigger_at else {
            continue;
        };
        let due_in_secs = (trigger_at - now).num_seconds();
        if due_in_secs <= 0 {
            continue;
        }
        let wait = PendingReminderWait {
            id: reminder.id,
            due_in_secs,
            armed_at: reminder.created_at,
        };
        waits
            .entry(reminder.target_id)
            .and_modify(|existing| {
                if wait.due_in_secs < existing.due_in_secs {
                    *existing = wait;
                }
            })
            .or_insert(wait);
    }
    waits
}

/// cas-f08d (GH #147): the state a healthy worker following the mandated wait
/// pattern is actually in.
///
/// Worker guidance forbids polling: check once, arm a reminder, end the turn.
/// That discipline is indistinguishable from a wedged pane by silence alone, so
/// before this line existed it was reported as `⚠ NOT WAKING` and answered with
/// a turn-breaking interrupt — punishing exactly the behaviour the factory asks
/// for. The banner must therefore say who will wake the worker and when, and
/// say plainly that interrupting is the wrong move.
pub(super) fn format_reminder_wait_status(
    last_activity: Option<(i64, &'static str)>,
    wait: PendingReminderWait,
) -> String {
    let quiet = match last_activity {
        Some((secs, phase)) => format!("quiet since {secs}s ago (last: {phase})"),
        None => "quiet with no activity in the last 10m".to_string(),
    };
    let due = format_due_in(wait.due_in_secs);
    format!(
        "\n    waiting on reminder #{} due in {due} — {quiet}, nothing unread. This is the sanctioned wait pattern (act once, arm a reminder, end the turn); the reminder will wake it, so do NOT interrupt or respawn",
        wait.id
    )
}

/// Human-readable "due in" for a reminder countdown.
pub(super) fn format_due_in(secs: i64) -> String {
    let minutes = secs / 60;
    let seconds = secs % 60;
    if minutes > 0 && seconds > 0 {
        format!("{minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

/// cas-e728 (GH #105): the honest replacement for `⚠ STALLED` on a
/// turn-unobservable worker that is still heartbeating.
///
/// States only what is known. Cassy cannot see Claude turn boundaries at all
/// (the same row says `harness turn: unobserved` two lines down), so this must
/// not assert that no turn is running — a worker twenty minutes into a
/// `cargo build` would read as free, and the supervisor's natural response is
/// to reset a live worker and discard its in-flight work.
pub(super) fn format_between_turns_status(
    last_activity: Option<(i64, &'static str)>,
    unread_inbox: usize,
) -> String {
    let mail = match unread_inbox {
        0 => "inbox empty — nothing is waiting on it".to_string(),
        1 => "1 unread message waiting".to_string(),
        n => format!("{n} unread messages waiting"),
    };
    match last_activity {
        Some((secs, phase)) => format!(
            "\n    between turns since {secs}s ago (last: {phase}); {mail}. Turn-based worker: Cassy cannot see Claude turn boundaries, so quiet is not evidence either way"
        ),
        None => format!(
            "\n    between turns: no activity in last 10m; {mail}. Turn-based worker: Cassy cannot see Claude turn boundaries, so quiet is not evidence either way"
        ),
    }
}

/// cas-e728 (GH #105): the real stall signal for a harness whose turns Cassy
/// cannot observe.
///
/// Silence alone proves nothing about a Claude worker — but silence *after it
/// was handed work* does. A message left unconsumed past the stall threshold
/// while the worker produced no activity means the wake-up did not take: the
/// harness is wedged (this repo's own CLAUDE.md documents a Claude UI crash
/// that leaves the process alive and heartbeating with a dead pane), the
/// delivery was lost, or the worker is stuck mid-turn. All three need a human,
/// and none are visible from the heartbeat — which the daemon stamps purely
/// from process liveness, independent of turn execution.
///
/// This is what keeps the alarm honest after `⚠ STALLED` was narrowed: the
/// flag moves from "it is quiet" (always true between turns) to "it was given
/// work and did not react" (only true when something is actually wrong).
pub(super) fn format_not_waking_status(
    last_activity: Option<(i64, &'static str)>,
    unread_inbox: usize,
    oldest_unread_secs: i64,
) -> String {
    let quiet = match last_activity {
        Some((secs, phase)) => format!("last activity {secs}s ago ({phase})"),
        None => "no activity in the last 10m".to_string(),
    };
    let plural = if unread_inbox == 1 { "" } else { "s" };
    format!(
        "\n    ⚠ NOT WAKING: {unread_inbox} message{plural} unread for {oldest_unread_secs}s and {quiet}. The worker was handed work and has not reacted — check its pane for a wedged harness, then re-send or respawn"
    )
}

/// Whether old unread mail is evidence that a worker failed to react.
///
/// An unread row is historical evidence. It becomes a NOT WAKING signal only
/// when the worker has also been inactive for the same sustained interval.
/// In particular, a recent activity / turn-start observation proves the worker
/// is alive *after* old inbox residue was created, so that residue must not
/// accuse the worker of failing to wake. Keep this predicate separate from the
/// broader `is_worker_stalled` classifier: cas-058e can extend the shared
/// liveness inputs without having to reconstruct this conjunction from an
/// output-formatting branch.
pub(super) fn has_unreacted_stale_inbox(
    unread_inbox: usize,
    oldest_unread_secs: Option<i64>,
    last_activity: Option<(i64, &'static str)>,
    inactivity_threshold_secs: i64,
) -> bool {
    unread_inbox > 0
        && oldest_unread_secs.is_some_and(|age| age >= inactivity_threshold_secs)
        && last_activity.is_none_or(|(age, _)| age >= inactivity_threshold_secs)
}

/// Render the highest-priority worker-status alert.
///
/// A confirmed InProgress stall is more urgent than a second assigned Open
/// task that has not started, so it must win when both states coexist.
///
/// cas-e728 (GH #105): `⚠ STALLED` is only honest when silence is evidence.
/// It is kept for a worker whose HEARTBEAT has lapsed (the genuine
/// no-heartbeat stall — that worker really has stopped, whatever its harness)
/// and for harnesses that publish a turn-start artifact. A heartbeating
/// worker on a turn-unobservable harness gets the between-turns line instead.
pub(super) fn format_priority_worker_status_alert(
    stalled: bool,
    last_activity: Option<(i64, &'static str)>,
    stall_threshold_secs: i64,
    assigned_unstarted: Option<(&str, i64, i64)>,
    turn_start_observable: bool,
    heartbeat_elapsed_secs: i64,
    inbox: WorkerInbox,
) -> Option<String> {
    let WorkerInbox {
        unread: unread_inbox,
        oldest_unread_secs,
        reminder_wait,
    } = inbox;
    if stalled {
        let heartbeat_lapsed = heartbeat_elapsed_secs >= WORKER_STALE_SECS;
        if !turn_start_observable && !heartbeat_lapsed {
            // Handed work and did not react: a real, actionable stall the
            // heartbeat cannot see. Old unread mail alone is not enough: the
            // worker must also have been inactive for the entire threshold.
            if has_unreacted_stale_inbox(
                unread_inbox,
                oldest_unread_secs,
                last_activity,
                stall_threshold_secs,
            ) {
                let oldest = oldest_unread_secs.expect("predicate requires unread age");
                return Some(format_not_waking_status(
                    last_activity,
                    unread_inbox,
                    oldest,
                ));
            }
            // A second assigned-but-unstarted task is a separate, still-valid
            // alarm — it is about an untouched assignment, not about silence —
            // so narrowing the stall flag must not swallow it.
            if let Some((task_id, elapsed, threshold)) = assigned_unstarted {
                return Some(format_assigned_unstarted_status(
                    task_id, elapsed, threshold,
                ));
            }
            // cas-f08d (GH #147): quiet WITH a live reminder and nothing
            // unread is the mandated wait, not an absence of news — name the
            // reminder that will end it instead of hedging.
            if let Some(wait) = reminder_wait {
                return Some(format_reminder_wait_status(last_activity, wait));
            }
            return Some(format_between_turns_status(last_activity, unread_inbox));
        }
        return Some(match last_activity {
            Some((secs, phase)) => format!(
                "\n    last activity: {secs}s ago ({phase}) ⚠ STALLED (no activity ≥{stall_threshold_secs}s while task in progress)"
            ),
            None => "\n    ⚠ STALLED: no activity in last 10m while task in progress".to_string(),
        });
    }

    assigned_unstarted.map(|(task_id, elapsed, threshold)| {
        format_assigned_unstarted_status(task_id, elapsed, threshold)
    })
}

/// cas-9829: whether a `worker_status` row should render the `⚠ STALLED`
/// marker instead of the soft "may be investigating or idle" hedge.
///
/// True when the worker has an in-progress task (a lease and/or a real
/// task assignment — see the `has_in_progress_task` computation in
/// `factory_worker_status`, cas-d165 Finding 2) AND there is no in-flight
/// tool call or live background process (cas-d165/cas-058e) AND either:
/// - its last observable activity is at/past `stall_threshold_secs`, or
/// - no activity was observed at all within the query window (`None`).
///
/// A worker with no in-progress task is never "stalled" in this sense —
/// idle-with-no-task is a distinct, already-signaled state (`WorkerIdle`).
///
/// `has_active_work` is the shared evidence cas-7e85 / cas-058e / `cas factory
/// is-wedged` consume —
/// checked first and short-circuits to "not stalled" unconditionally,
/// mirroring `transcript_confirms_stall_for_age`'s AC1 in
/// `director/events.rs`. Before this parameter existed, this
/// human-facing banner had no in-flight input at all and could render
/// `⚠ STALLED` for a worker `cas factory is-wedged` simultaneously
/// reported as `in-flight tool call: true` — two disagreeing notions of
/// "not working" for the same worker at the same instant.
pub(super) fn is_worker_stalled(
    has_in_progress_task: bool,
    last_activity_secs_ago: Option<i64>,
    stall_threshold_secs: i64,
    has_active_work: bool,
) -> bool {
    if !has_in_progress_task || has_active_work {
        return false;
    }
    match last_activity_secs_ago {
        Some(secs) => secs >= stall_threshold_secs,
        None => true,
    }
}

/// cas-8240 two-band liveness label for `factory_worker_status`:
///
/// * `elapsed >= WORKER_DEAD_SECS` → `" [DEAD]"` (hard escalation —
///   caller also surfaces the transcript path for salvage).
/// * `WORKER_STALE_SECS <= elapsed < WORKER_DEAD_SECS` → `" [stale]"`
///   (grace-window indicator — the worker slipped past the prune
///   without being `mark_stale`'d, but it's too early to declare it
///   dead).
/// * Otherwise → `""` (no label).
///
/// Leading space is intentional: the caller concatenates the returned
/// slice directly after the `heartbeat: <Xs ago>` segment, and an empty
/// string avoids a trailing space when the worker is fresh. Returning
/// `&'static str` keeps this allocation-free.
pub(super) fn liveness_label_for(elapsed_secs: i64) -> &'static str {
    if elapsed_secs >= WORKER_DEAD_SECS {
        " [DEAD]"
    } else if elapsed_secs >= WORKER_STALE_SECS {
        " [stale]"
    } else {
        ""
    }
}
