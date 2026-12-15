//! Turn-start inbox surfacing for factory agents (cas-7a01, GH #155).
//!
//! # Why this file exists
//!
//! Cassy had a delivery path and no surfacing path. The daemon wrote a message
//! into a Claude teammate's inbox file, stamped the queue row
//! `stage=delivered`, and stopped — nothing anywhere read that queue back and
//! put it in front of the recipient. Every hook handler in `hooks/` touched the
//! prompt queue exactly once, and that one touch was an *enqueue*
//! (`handlers_events/pre_tool.rs`, the `SendMessage` auto-route). "Delivery ≠
//! surfacing" was not a race or a filter: the surfacing half was never built.
//!
//! The consequences were reported three times (GH #130, #139, #155): a
//! non-urgent message to an idle Claude worker could sit unread across turns
//! the worker took, while `message_status` reported `delivered` and
//! `wake: unobserved`. Only urgent messages ever arrived, because the urgent
//! path is structurally different — an unconditional PTY interrupt that
//! bypasses the inbox entirely.
//!
//! # What this does
//!
//! On `UserPromptSubmit`, a factory agent's unread queue rows are drained and
//! injected into the turn that is starting. The drain writes its surfacing
//! receipt in the same transaction it selects the rows, so:
//!
//! - A row that reaches the model is always receipted (never re-injected —
//!   that is the GH #124 storm, cas-ceae).
//! - A row whose receipt failed to persist was never returned, so it stays
//!   unread and is retried at the next turn start (never silently dropped —
//!   that is GH #139).
//!
//! There is no third state. The storm guard and the silent-drop guard are the
//! same invariant read from two directions, which is why the atomicity lives
//! in the store rather than in a policy here.
//!
//! # What this deliberately does not do
//!
//! It does not consume an inbox *drain*: `inbox_poll` remains non-consuming
//! exactly as cas-ef14 left it. Only an actual injection into a turn marks a
//! row seen.

use std::path::Path;

use cas_core::hooks::types::HookInput;
use cas_store::{PromptQueueStore, QueuedPrompt};

fn assignment_is_stale_for_recipient(
    queue: &dyn PromptQueueStore,
    task_store: &dyn crate::store::TaskStore,
    row: &QueuedPrompt,
    recipient: &str,
) -> bool {
    let Some(task_id) = crate::prompt_revalidation::assignment_solicited_task_id(&row.prompt) else {
        return false;
    };
    // Recovery bodies quote historical work; only the store's authenticated
    // row predicate can exempt them from a fresh assignment's stale check.
    match queue.is_abandonment_recovery(row.id) {
        Ok(true) => return false,
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(prompt_id = row.id, %error, "could not classify abandonment recovery at hook surface");
        }
    }
    let Ok(task) = task_store.get(&task_id) else {
        return false;
    };
    crate::prompt_revalidation::assignment_stale_task(
        &row.prompt,
        task.status,
        task.assignee.as_deref(),
        recipient,
    )
    .is_some()
}

/// cas-0660: a Director merge alert is withdrawn once its task is neither
/// parked nor active, because `request_changes` reopened it or a merge closed
/// it. The daemon revalidates the alert before it types it into a pane; this
/// is the same decision for the hook, which would otherwise render the queued
/// text under its original heading. Anything it cannot read stays surfaced.
fn director_merge_alert_is_withdrawn(task_store: &dyn crate::store::TaskStore, row: &QueuedPrompt) -> bool {
    use crate::ui::factory::daemon::runtime::{delivery::parse_director_prompt, teams::DIRECTOR_AGENT_NAME};
    if row.origin != Some(cas_store::QueueOrigin::Daemon) || row.source != DIRECTOR_AGENT_NAME {
        return false;
    }
    let Some(evidence) = parse_director_prompt(&row.target, &row.prompt).and_then(|prompt| prompt.merge_alert) else {
        return false;
    };
    task_store.get(&evidence.task_id).is_ok_and(|task| {
        !matches!(
            task.status,
            crate::types::TaskStatus::InProgress | crate::types::TaskStatus::Blocked | crate::types::TaskStatus::AwaitingMerge
        )
    })
}

/// Rows surfaced into a single turn.
///
/// Bounded because the injection lands in the model's context window: an agent
/// returning from a long absence with a large backlog must still get a usable
/// turn. Anything beyond this stays unread and surfaces at the next turn — it
/// is not dropped.
const SURFACE_LIMIT: usize = 10;
const ORDINARY_MAIL_CHARS: usize = 800 - "[incoming messages]\n".len();

fn first_body_required(row: &QueuedPrompt) -> bool {
    let prompt = row.prompt.trim();
    crate::state_snapshot::blocker(row)
        || crate::prompt_revalidation::parse_merge_request_envelope(prompt).is_some()
        || cas_types::parse_verification_dispatch_envelope(prompt).is_some()
        || cas_types::parse_lifecycle_envelope(prompt).is_some_and(|event| {
            event.new_status == cas_types::TaskStatus::AwaitingMerge
        })
        || matches!(
            row.kind.as_deref(),
            Some("premerge_candidate_ready" | "director_ready_to_merge" | "task_awaiting_merge")
        )
}

fn preserve_body(row: &QueuedPrompt) -> bool {
    first_body_required(row)
        || row.urgent
        || row.operator.is_some()
        || matches!(row.origin, Some(cas_store::QueueOrigin::PairedDevice { .. }))
        || row.prompt.contains("<cas-assignment ")
        || matches!(
            row.source.as_str(),
            crate::ui::factory::daemon::runtime::queue_and_events::SUPERVISOR_STARTUP_SOURCE
                | crate::supervisor_auto_clear::SOURCE
        )
        || crate::state_snapshot::fired_reminder(row)
}

fn needs_mail_preview(row: &QueuedPrompt) -> bool {
    !row.attachments.is_empty() || cas_store::hook_surface_cost(&row.prompt) > ORDINARY_MAIL_CHARS
}

fn compact_mail_body(row: &QueuedPrompt, budget: usize) -> String {
    use crate::prompt_revalidation::{WorkerActionKind, first_task_id_token};

    let lifecycle = cas_types::parse_lifecycle_envelope(&row.prompt);
    let worker_action = crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt);
    let action = lifecycle
        .as_ref()
        .and_then(|event| event.transition.as_deref())
        .or_else(|| worker_action.as_ref().map(|event| match event.kind {
            WorkerActionKind::Status => "status",
            WorkerActionKind::Ready => "ready",
        }))
        .or(row.kind.as_deref())
        .unwrap_or("message");
    let task = lifecycle
        .as_ref()
        .map(|event| event.task_id.clone())
        .or_else(|| worker_action.and_then(|event| event.task_id))
        .or_else(|| first_task_id_token(&row.prompt))
        .or_else(|| row.summary.as_deref().and_then(first_task_id_token))
        .filter(|task| task.len() <= 80);
    let sha = lifecycle
        .as_ref()
        .and_then(|event| event.branch_tip.as_deref())
        .or_else(|| {
            row.prompt
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find(|word| word.len() == 40 && word.bytes().all(|b| b.is_ascii_hexdigit()))
        });

    let mut body = format!("Action: {}", action.chars().take(70).collect::<String>());
    if let Some(sha) = sha.filter(|sha| sha.len() <= 64) {
        body.push_str(&format!(" · SHA: {sha}"));
    }
    if let Some(artifact) = row.attachments.first().filter(|artifact| artifact.artifact_id.len() <= 80) {
        match task {
            Some(task) => body.push_str(&format!(
                "\nEvidence: artifact action=fetch task_id={task} id={}", artifact.artifact_id
            )),
            None => body.push_str(&format!(
                "\nEvidence: artifact action=show id={}", artifact.artifact_id
            )),
        }
    } else {
        if let Some(task) = &task {
            body.push_str(&format!(" · Task: {task}"));
        }
        body.push_str(&format!("\nFull message: coordination action=inbox_poll notification_id={}", row.id));
    }
    let preview = row.prompt.trim();
    let room = budget.saturating_sub(body.chars().count() + 2);
    if room > 0 && !preview.is_empty() {
        body.push('\n');
        body.extend(preview.chars().take(room));
        if preview.chars().count() > room {
            body.push('…');
        }
    }
    body
}

/// cas-bf890 (GH #1215 §3): digest notices one turn may fold into its single
/// digest row. They cost one line, not a body, so the bound is generous;
/// anything past it folds into the next turn's row.
const DIGEST_LIMIT: usize = 50;

/// cas-bf890: notices the digest row names one by one before `+N more`.
const DIGEST_DAEMON_NAMED: usize = 6;

/// What one digest entry spends beyond its summary: `#`, a ten-digit id, a
/// space and the `; ` joint.
const DIGEST_ENTRY_FRAME_CHARS: usize = 14;

/// cas-bf890: the lane a surfaced row renders in. Peer-supervisor and
/// operator traffic leads the block with its own label and is never folded;
/// everything else keeps its delivery order behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum InboxLane {
    Operator,
    PeerSupervisor,
    Ordinary,
}

impl InboxLane {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Operator => "[operator] ",
            Self::PeerSupervisor => "[peer supervisor] ",
            Self::Ordinary => "",
        }
    }
}

/// cas-bf890: classify `row` by its server-stamped origin, never by its
/// caller-settable `source`: a paired Commander device is the operator; a
/// Cloud peer-mailbox envelope CAS itself wrote, or a registered agent whose
/// registry role is supervisor (another one: `own_names` excludes an echo),
/// is a peer supervisor. The same stamps the daemon's wake gate reads
/// (`FactoryDaemon::supervisor_wake_class`), so the label cannot be forged by
/// spelling a name.
pub(crate) fn inbox_lane(
    row: &QueuedPrompt,
    supervisor_ids: &std::collections::HashMap<String, String>,
    own_names: &[String],
) -> InboxLane {
    match row.origin.as_ref() {
        Some(cas_store::QueueOrigin::PairedDevice { .. }) => InboxLane::Operator,
        Some(cas_store::QueueOrigin::Daemon)
            if crate::cloud::peer_mailbox::parse_envelope(&row.prompt).is_some() =>
        {
            InboxLane::PeerSupervisor
        }
        Some(cas_store::QueueOrigin::RegisteredAgent { agent_id }) => supervisor_ids
            .get(agent_id)
            .filter(|name| !own_names.iter().any(|own| own.eq_ignore_ascii_case(name)))
            .map_or(InboxLane::Ordinary, |_| InboxLane::PeerSupervisor),
        _ => InboxLane::Ordinary,
    }
}

/// cas-bf890: registry id to name for every supervisor among the senders of
/// `rows`; empty when no row came from a registered agent.
fn supervisor_senders(
    cas_root: &Path,
    rows: &[QueuedPrompt],
) -> std::collections::HashMap<String, String> {
    let mut found = std::collections::HashMap::new();
    let ids: Vec<&str> = rows
        .iter()
        .filter_map(|row| match row.origin.as_ref() {
            Some(cas_store::QueueOrigin::RegisteredAgent { agent_id }) => Some(agent_id.as_str()),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return found;
    }
    let Ok(agents) = crate::store::open_agent_store(cas_root) else {
        return found;
    };
    for id in ids {
        if let Ok(agent) = agents.get(id)
            && matches!(agent.role, crate::types::AgentRole::Supervisor)
        {
            found.insert(id.to_string(), agent.name.clone());
        }
    }
    found
}

/// cas-bf890: the one digest row that stands for `notices`. It names a few by
/// id and summary and says how to read any of them whole.
// gate[N-83 notice]: Inbox digest notices
fn digest_row(notices: &[QueuedPrompt], budget: usize) -> Option<String> {
    if notices.is_empty() {
        return None;
    }
    let (agent, daemon): (Vec<&QueuedPrompt>, Vec<&QueuedPrompt>) = notices
        .iter()
        .partition(|row| matches!(row.origin, Some(cas_store::QueueOrigin::RegisteredAgent { .. })));
    let named: Vec<&QueuedPrompt> = agent
        .into_iter()
        .chain(daemon.iter().copied().take(DIGEST_DAEMON_NAMED))
        .collect();
    let summary_chars = (budget / named.len()).saturating_sub(DIGEST_ENTRY_FRAME_CHARS);
    let named: Vec<String> = named
        .into_iter()
        .map(|row| {
            let summary = row
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|summary| !summary.is_empty())
                .unwrap_or("system notice");
            let summary = super::utils::truncate_str(summary, summary_chars);
            format!("#{} {summary}", row.id)
        })
        .collect();
    let more = daemon.len().saturating_sub(DIGEST_DAEMON_NAMED);
    Some(format!(
        "[digest] {} inbox update{}: {}{}. Read one whole with \
         inbox_poll notification_id=<id>.",
        notices.len(),
        if notices.len() == 1 { "" } else { "s" },
        named.join("; "),
        if more > 0 { format!("; +{more} more") } else { String::new() },
    ))
}

/// Resolve the queue recipient names this agent answers to.
///
/// A worker answers to exactly one name. A supervisor answers to two: its pane
/// name and the logical `"supervisor"` alias that the whole factory addresses
/// it by (the daemon resolves `target == "supervisor"` to the pane at delivery
/// time). Surfacing only the pane name would leave every supervisor-addressed
/// message — which is nearly all of them — invisible.
fn recipient_aliases(input: &HookInput) -> Vec<String> {
    // cas-3bf1 (GH #176): delegated to the shared resolver so this hook and the
    // MCP `inbox_poll` can never again disagree about who a supervisor is.
    crate::harness_policy::inbox_aliases(
        &std::env::var("CAS_AGENT_NAME").unwrap_or_default(),
        crate::harness_policy::is_supervisor(input),
    )
}

/// Factory environment is inherited by children. Only the parent owns its
/// inbox and turn-context receipt; child hook payloads identify themselves.
///
/// cas-7bfa (GH #1209): a Claude Agent Teams member is launched with
/// `--agent-id <name>@<team>` (`supervisor@<team>` for the supervisor; see
/// `teams.rs`), and Claude Code puts that `agent_id`, plus its `agent_type`,
/// in EVERY hook payload. Treating any `agent_id` as a child made every Teams
/// worker and supervisor a "subagent" to its own hooks (Claude Code 2.1.300's
/// hook-input builder sets `agent_id: ctx?.agentId, agent_type: ctx?.agentType
/// ?? mainThreadAgentType`). Tool-boundary and
/// turn-start mail surfacing then never ran: 373 of 373 PostToolUse hooks
/// were empty in one worker session, and a message stayed gated for the whole
/// turn. A subagent's id is a bare hex string with no `@`; only the
/// session's own teammate id counts as the parent.
pub(crate) fn owns_factory_inbox(input: &HookInput) -> bool {
    crate::harness_policy::is_factory_agent(input) && !is_child_hook(input)
}

/// Whether this hook comes from a subagent rather than the session's own
/// main thread (shared with the supervisor foreground guard, cas-4acdf).
pub(crate) fn is_child_hook(input: &HookInput) -> bool {
    // A child always arrives with its own `agent_id` (a hex id, alongside its
    // `agent_type`). An `agent_type` on its own is the main thread's type:
    // Claude Code fills it from `--agent-type` (`general-purpose`,
    // `team-lead`, `director`) for every hook of a Teams member.
    input
        .agent_id
        .as_deref()
        .is_some_and(|agent_id| !is_own_teammate_id(input, agent_id))
        || input.subagent_type.is_some()
        || input.transcript_path.as_deref().is_some_and(|path| {
            Path::new(path).components().any(|part| part.as_os_str() == "subagents")
        })
}

/// Whether `agent_id` is this session's own Agent Teams identity:
/// `<CAS_AGENT_NAME>@<team>`, or `supervisor@<team>` for a supervisor, where
/// the team is the factory session when one is set.
fn is_own_teammate_id(input: &HookInput, agent_id: &str) -> bool {
    let Some((local, team)) = agent_id.split_once('@') else {
        return false;
    };
    if let Some(session) = factory_session()
        && !team.eq_ignore_ascii_case(&session)
    {
        return false;
    }
    let name = std::env::var("CAS_AGENT_NAME").unwrap_or_default();
    (!name.is_empty() && local.eq_ignore_ascii_case(name.trim()))
        || (crate::harness_policy::is_supervisor(input)
            && local.eq_ignore_ascii_case(crate::harness_policy::SUPERVISOR_ALIAS))
}

/// cas-b5e4 (GH #989): the newest inbox stamp (epoch milliseconds) across
/// every recipient name this agent answers to, read without opening a store.
/// `None` when nothing was ever enqueued for it.
pub(crate) fn inbox_signal_stamp(cas_root: &Path, input: &HookInput) -> Option<i64> {
    if !owns_factory_inbox(input) {
        return None;
    }
    let mut names = recipient_aliases(input);
    names.push("all_workers".to_string());
    names
        .iter()
        .filter_map(|name| cas_store::read_inbox_signal(cas_root, name))
        .max()
}

fn factory_session() -> Option<String> {
    std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Drain and render this agent's unread mail for the turn that is starting.
///
/// `None` when there is nothing to surface, when Cassy is not initialised, or
/// when the agent has no resolvable factory identity. Every failure is silent
/// by design: a hook that errors is a hook the harness may disable, and losing
/// prompt capture to a queue problem would be a worse bug than the one this
/// fixes.
///
/// cas-1f0c: the rendered bodies fit [`cas_store::HOOK_SURFACE_BUDGET_CHARS`];
/// a row that does not fit stays unread and the block says so.
pub fn surface_factory_inbox(cas_root: Option<&Path>, input: &HookInput) -> Option<String> {
    let snapshot = cas_root.and_then(|root| crate::state_snapshot::surface(root, input));
    let mut budget = hook_body_budget(snapshot.as_ref().map_or(0, |text| text.chars().count()));
    let mail = surface_factory_inbox_with_transport_delivery(
        cas_root, input, Surfacing::TurnStart, &mut budget,
    ).and_then(|outcome| outcome.text);
    let parts: Vec<_> = mail.into_iter().chain(snapshot).collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The turn a tool-boundary surfacing runs inside, read from the transcript.
pub(crate) struct CurrentTurn<'a> {
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub prompt: &'a str,
}

/// Surfacing at a tool boundary, inside a turn (cas-b5e4, GH #989).
///
/// The transport path may already have injected a queue row as the prompt
/// that started this turn, so rows handed off before the turn began are
/// excluded (cas-9568). A row handed off after the turn began reached a busy
/// recipient mid-turn and is surfaced now, within one tool call, unless its
/// body is the turn's own prompt. Without a known turn only unmarked rows are
/// eligible. Rendered bodies spend `budget` (cas-1f0c). Keep the completion
/// result so an overflow or failed drain is retried at the next boundary.
// gate[N-90 notice]: Inbox tool-boundary block
pub(crate) fn surface_factory_inbox_after_tool_result(
    cas_root: Option<&Path>,
    input: &HookInput,
    turn: Option<CurrentTurn<'_>>,
    budget: &mut usize,
) -> Option<SurfacingOutcome> {
    surface_factory_inbox_with_transport_delivery(
        cas_root,
        input,
        Surfacing::ToolBoundary(turn),
        budget,
    )
}

/// cas-1f0c: what one hook's additional context may hold in total. Claude
/// Code keeps hook context whole only up to about 10,000 characters and shows
/// a short preview past that. Mail is bounded by
/// [`cas_store::HOOK_SURFACE_BUDGET_CHARS`] plus its frames and notes; the
/// rest (supervisor reminder) must fit what is left.
pub(crate) const HOOK_CONTEXT_CAP_CHARS: usize = 9_500;

/// cas-1f0c: what a hook's mail block may spend beyond its bodies: the
/// header and the notes (already shown, withdrawn, not shown, sent in full).
pub(crate) const HOOK_MAIL_NOTES_RESERVE_CHARS: usize = 1_500;

/// cas-1f0c: the body budget for a hook whose output already carries
/// `reserved` characters of other context (PostToolUse lessons and
/// guardrail warnings), so bodies, notes and that context stay within
/// [`HOOK_CONTEXT_CAP_CHARS`] together.
pub(crate) fn hook_body_budget(reserved: usize) -> usize {
    cas_store::HOOK_SURFACE_BUDGET_CHARS.min(
        HOOK_CONTEXT_CAP_CHARS.saturating_sub(reserved + HOOK_MAIL_NOTES_RESERVE_CHARS),
    )
}

/// cas-1f0c: what one hook surfacing did.
pub(crate) struct SurfacingOutcome {
    /// The `[incoming messages]` block, if anything was shown or noted.
    pub text: Option<String>,
    /// Every row the surfacing selected was resolved: shown, withdrawn, or
    /// too long for any hook (a Claude Teams copy then carries the body).
    /// `false` when a drain failed or a row only lacked room this time, so a
    /// later tool boundary retries.
    pub complete: bool,
}

/// cas-1f0c: surface, at a tool boundary, the rows this turn's own prompt
/// names with a `CAS wake: message N` pointer.
///
/// A Claude Teams inbox carries a pointer instead of the body, and the
/// teammate-message turn it starts fires no UserPromptSubmit, so the body
/// would otherwise reach the agent only by its own `inbox_poll`. The same
/// path recovers a pointer-woken turn whose turn-start hook failed or ran out
/// of room. Rows already shown are not drained again (the store's receipt
/// decides), so this never duplicates a body.
///
/// `first_boundary` is true at the first tool boundary of a turn no
/// UserPromptSubmit served. Only then does the block carry the turn-start
/// notes (already shown, withdrawn, did not fit), which no hook has given
/// yet; an `[already shown]` note can also come from a `[cas #N …]` envelope.
///
/// cas-6ccb: `polled_before` also shows, in the same block, rows read with
/// `inbox_poll` before that turn start and never acknowledged, so one row
/// gets one note (the repeat), not also "[already shown]".
pub(crate) fn surface_turn_prompt_rows(
    cas_root: &Path,
    input: &HookInput,
    prompt: &str,
    first_boundary: bool,
    polled_before: Option<chrono::DateTime<chrono::Utc>>,
    budget: &mut usize,
) -> Option<SurfacingOutcome> {
    if !names_wake_pointer(prompt) && !(first_boundary && !envelope_ids(prompt).is_empty()) {
        return None;
    }
    surface_factory_inbox_with_transport_delivery(
        Some(cas_root),
        input,
        Surfacing::TurnPrompt {
            prompt,
            notes: first_boundary,
            polled_before,
        },
        budget,
    )
}

/// cas-1f0c: whether `prompt` names any row by a pointer wake. Reads no store.
pub(crate) fn names_wake_pointer(prompt: &str) -> bool {
    !wake_named_ids(prompt).is_empty()
}

enum Surfacing<'a> {
    TurnStart,
    ToolBoundary(Option<CurrentTurn<'a>>),
    /// cas-1f0c: a tool boundary handling the rows its turn's prompt names.
    TurnPrompt {
        prompt: &'a str,
        notes: bool,
        polled_before: Option<chrono::DateTime<chrono::Utc>>,
    },
    /// cas-6ccb: once per turn, at a tool boundary, rows polled before the
    /// turn began and never acknowledged (independent of new mail).
    PolledUnacked(chrono::DateTime<chrono::Utc>),
}

/// cas-6ccb (GH #1215): once per turn, at its first tool boundary, show the
/// direct rows this agent read with `inbox_poll` before the turn began and
/// never acknowledged. A turn-start hook already does this for typed turns;
/// a teammate-message turn has none, and new mail need not have arrived.
// gate[N-92 notice]: Polled-unacked repeat
pub(crate) fn surface_polled_unacked(
    cas_root: &Path,
    input: &HookInput,
    turn_started_at: chrono::DateTime<chrono::Utc>,
    budget: &mut usize,
) -> Option<SurfacingOutcome> {
    surface_factory_inbox_with_transport_delivery(
        Some(cas_root),
        input,
        Surfacing::PolledUnacked(turn_started_at),
        budget,
    )
}

fn surface_factory_inbox_with_transport_delivery(
    cas_root: Option<&Path>,
    input: &HookInput,
    surfacing: Surfacing<'_>,
    budget: &mut usize,
) -> Option<SurfacingOutcome> {
    if !owns_factory_inbox(input) {
        return None;
    }
    let cas_root = cas_root?;
    let aliases = recipient_aliases(input);
    if aliases.is_empty() {
        return None;
    }
    let session = factory_session();
    let queue = crate::store::open_prompt_queue_store(cas_root).ok()?;
    if let Err(error) = crate::qa_post_release::refresh_batch_notices(cas_root, queue.as_ref(), &aliases[0], session.as_deref()) {
        tracing::warn!(%error, "batch notice revalidation deferred before inbox surfacing");
        return None;
    }
    let task_store = crate::store::open_task_store_local(cas_root).ok();

    let turn_prompt = match &surfacing {
        Surfacing::TurnStart => Some(input.submitted_prompt().unwrap_or_default()),
        Surfacing::TurnPrompt { prompt, .. } => Some(*prompt),
        Surfacing::ToolBoundary(_) | Surfacing::PolledUnacked(_) => None,
    };
    let wake_ids = turn_prompt.map(wake_named_ids).unwrap_or_default();
    // Turn-start notes go to the first hook that serves a turn: UserPromptSubmit,
    // or the first tool boundary of a teammate turn that fired none.
    let notes = matches!(
        surfacing,
        Surfacing::TurnStart | Surfacing::TurnPrompt { notes: true, .. }
    );
    // cas-7ce4: read before this turn's drain, so only an earlier surfacing
    // counts as "already shown".
    let already_shown = if notes {
        already_surfaced_envelopes(&*queue, turn_prompt.unwrap_or_default(), &aliases)
    } else {
        Vec::new()
    };
    let mut rows: Vec<QueuedPrompt> = Vec::new();
    let mut over_budget: Vec<(i64, usize)> = Vec::new();
    let mut withheld: Vec<i64> = Vec::new();
    let mut polled_unacked: Vec<i64> = Vec::new();
    let mut carried: Vec<QueuedPrompt> = Vec::new();
    // cas-6ccb: a turn-start hook runs as its turn begins.
    let turn_started = chrono::Utc::now();
    let mut drain_failed = false;
    for alias in &aliases {
        let drains = match &surfacing {
            // cas-ad92: a pointer wake names the row whose body the harness
            // holds back until the next turn boundary; surface it into the
            // wake turn first, over the daemon's transport claim.
            // cas-6ccb (GH #1215): a row read with inbox_poll in an earlier
            // turn and never acknowledged is shown once more.
            Surfacing::TurnStart => vec![
                cas_store::HookDrain::WakeNamed(&wake_ids),
                cas_store::HookDrain::Unseen,
                cas_store::HookDrain::PolledBefore(turn_started),
            ],
            Surfacing::ToolBoundary(Some(turn)) => {
                vec![cas_store::HookDrain::DeliveredAfter(turn.started_at)]
            }
            Surfacing::PolledUnacked(at) => vec![cas_store::HookDrain::PolledBefore(*at)],
            Surfacing::ToolBoundary(None) => vec![cas_store::HookDrain::WithoutTransport],
            Surfacing::TurnPrompt { polled_before, .. } => {
                let mut drains = vec![cas_store::HookDrain::WakeNamed(&wake_ids)];
                drains.extend(polled_before.map(cas_store::HookDrain::PolledBefore));
                drains
            }
        };
        for drain in drains {
            let repeat_of_poll = matches!(drain, cas_store::HookDrain::PolledBefore(_));
            let remaining = SURFACE_LIMIT.saturating_sub(rows.len());
            if remaining == 0 {
                break;
            }
            // Keep the full-body admission budget. In particular a Teams
            // body too long for any hook must stay unread for its full copy.
            let found = match queue.surface_for_recipient_within_budget(
                alias,
                session.as_deref(),
                drain,
                remaining,
                *budget,
            ) {
                Ok(found) => found,
                Err(error) => {
                    drain_failed = true;
                    tracing::debug!(
                        target: "cas::coordination",
                        recipient = %alias,
                        %error,
                        "cas-7a01: turn-start inbox surfacing failed"
                    );
                    continue;
                }
            };
            over_budget.extend(found.over_budget);
            for row in found.rows {
                match crate::qa_post_release::batch_notice_deliverable(cas_root, queue.as_ref(), &row) {
                    Ok(true) => {}
                    result => {
                        if let Err(error) = result {
                            tracing::warn!(prompt_id = row.id, %error, "batch notice revalidation deferred");
                            drain_failed = true;
                        }
                        withheld.push(row.id);
                        continue;
                    }
                }
                // Transport-delivered rows remain eligible for this hook
                // so a wake the harness dropped can recover. Revalidate
                // assignment/start boilerplate before rendering it: the
                // task may have moved beyond Open while the row waited.
                if task_store.as_ref().is_some_and(|store| {
                    assignment_is_stale_for_recipient(queue.as_ref(), store.as_ref(), &row, alias)
                }) {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "suppress_stale_assignment_at_hook_surface",
                        prompt_id = row.id,
                        recipient = %alias,
                        "cas-7c1a: withheld stale assignment boilerplate from turn-start surfacing"
                    );
                    withheld.push(row.id);
                    continue;
                }
                if task_store
                    .as_ref()
                    .is_some_and(|store| director_merge_alert_is_withdrawn(store.as_ref(), &row))
                {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "suppress_withdrawn_director_alert_at_hook_surface",
                        prompt_id = row.id,
                        recipient = %alias,
                        "cas-0660: withheld a Director merge alert whose task left the merge states"
                    );
                    withheld.push(row.id);
                    continue;
                }
                // A supervisor's two aliases are two distinct recipient
                // keys in the receipt table, so a broadcast row can come
                // back from both. Injecting it twice into one turn is the
                // duplicate this task must not create.
                if rows.iter().any(|existing| existing.id == row.id) {
                    continue;
                }
                // A row injected as this turn's own prompt is already in
                // front of the model; its receipt is now correct, and
                // rendering it again would duplicate it.
                if let Surfacing::ToolBoundary(Some(turn)) = &surfacing
                    && !row.prompt.trim().is_empty()
                    && turn.prompt.contains(row.prompt.trim())
                {
                    continue;
                }
                // cas-7aca: so is a row whose typed wake line started it.
                // cas-582dd, cas-eb1d: except a peer supervisor's message or a
                // fired reminder, whose body no wake line carries and no
                // unnamed inbox_poll would show.
                if turn_prompt.is_some_and(|prompt| prompt.contains(&crate::state_snapshot::wake_line(&row)))
                    && !first_body_required(&row)
                    && !needs_mail_preview(&row)
                    && crate::cloud::peer_mailbox::parse_envelope(&row.prompt).is_none()
                    && !crate::state_snapshot::fired_reminder(&row)
                {
                    carried.push(row);
                    continue;
                }
                *budget = budget.saturating_sub(cas_store::hook_surface_cost(&row.prompt));
                if repeat_of_poll {
                    polled_unacked.push(row.id);
                }
                rows.push(row);
            }
        }
    }
    // cas-bf890: the first surfacing of a turn folds every unread digest
    // notice into one row. The daemon never transports these, so this is
    // their only automatic path.
    let mut digest: Vec<QueuedPrompt> = Vec::new();
    if notes {
        for alias in &aliases {
            match queue.surface_for_recipient_within_budget(
                alias,
                session.as_deref(),
                cas_store::HookDrain::NoticeDigest,
                DIGEST_LIMIT.saturating_sub(digest.len()),
                0,
            ) {
                Ok(found) => {
                    for row in found.rows {
                        if !crate::qa_post_release::batch_notice_deliverable(cas_root, queue.as_ref(), &row)
                            .unwrap_or_else(|error| {
                                tracing::warn!(prompt_id = row.id, %error, "batch notice revalidation deferred");
                                drain_failed = true;
                                false
                            }) { continue; }
                        if !digest.iter().any(|existing| existing.id == row.id) {
                            digest.push(row);
                        }
                    }
                }
                Err(error) => {
                    drain_failed = true;
                    tracing::debug!(
                        target: "cas::coordination",
                        recipient = %alias,
                        %error,
                        "cas-bf890: digest notice surfacing failed"
                    );
                }
            }
        }
        if !digest.is_empty() {
            crate::harness_policy::mirror_receipts_across_aliases_with_source(
                &*queue,
                &digest,
                &aliases,
                cas_store::SurfacingSource::HookSurfaced,
            );
        }
    }
    over_budget.sort_unstable();
    over_budget.dedup_by_key(|(id, _)| *id);
    over_budget.retain(|(id, _)| !rows.iter().any(|row| row.id == *id));
    // A row that would fit an empty block only lacked room this time.
    let complete = !drain_failed
        && over_budget
            .iter()
            .all(|(_, cost)| *cost > cas_store::HOOK_SURFACE_BUDGET_CHARS);

    let mut block_notes: Vec<String> = Vec::new();
    block_notes.extend(polled_unacked_note(&polled_unacked));
    if notes {
        // Polled recovery references carry [not acknowledged], without
        // an additional [already shown] note.
        let already_shown: Vec<i64> = already_shown
            .iter()
            .copied()
            .filter(|id| !rows.iter().any(|row| row.id == *id))
            .collect();
        block_notes.extend(already_shown_note(&already_shown));
        // cas-1f0c: the wake promised this turn the body or a reason.
        let withdrawn: Vec<i64> = withheld
            .iter()
            .copied()
            .filter(|id| wake_ids.contains(id))
            .collect();
        block_notes.extend(withdrawn_note(&withdrawn));
        block_notes.extend(over_budget_note(&over_budget, &*queue));
        // cas-1f0c: a named row whose full body was re-sent as a Teams copy
        // is not rendered here (the copy carries it).
        let sent_in_full: Vec<i64> = wake_ids
            .iter()
            .copied()
            .filter(|id| {
                !rows.iter().chain(&carried).any(|row| row.id == *id)
                    && !already_shown.contains(id)
                    && aliases.iter().any(|alias| {
                        queue
                            .teams_body_fallback_claimed(*id, alias)
                            .unwrap_or(false)
                    })
            })
            .collect();
        block_notes.extend(sent_in_full_note(&sent_in_full));
    }
    if !carried.is_empty() {
        crate::harness_policy::mirror_receipts_across_aliases_with_source(
            &*queue,
            &carried,
            &aliases,
            cas_store::SurfacingSource::HookSurfaced,
        );
    }
    if !rows.is_empty() {
        // cas-3bf1 (GH #176): a surfacing retires the row for the WHOLE
        // identity, not just the alias that happened to fetch it. Without
        // this, a row drained under `warm-jaguar-96` keeps no receipt under
        // `supervisor`, so the other reader re-injects it on a later turn —
        // and the in-turn dedupe above only covers duplicates WITHIN one
        // turn, never across them.
        crate::harness_policy::mirror_receipts_across_aliases_with_source(
            &*queue,
            &rows,
            &aliases,
            cas_store::SurfacingSource::HookSurfaced,
        );
    }
    // cas-bfef: those receipts say hook_surfaced, but a wake line is not the
    // body. Mark them, so the first inbox_poll that renders the body reads as
    // the first delivery. A repeat of a polled row had its body from that poll.
    let compact = crate::state_snapshot::enabled(input);
    for row in carried.iter().chain(rows.iter().filter(|row| {
        !preserve_body(row) && (
            needs_mail_preview(row)
            || (compact && !polled_unacked.contains(&row.id) && crate::state_snapshot::wake(row).is_some())
        )
    })) {
        for alias in &aliases {
            if let Err(error) = queue.record_wake_line_only(row.id, alias) {
                tracing::debug!(prompt_id = row.id, %alias, %error, "cas-bfef: could not mark a wake-line-only receipt");
            }
        }
    }
    // cas-bf890: peer-supervisor and operator rows lead the block.
    // cas-062b: operator rows keep their send order; other lanes keep
    // their delivery order.
    let supervisor_ids = supervisor_senders(cas_root, &rows);
    rows.sort_by_key(|row| {
        let lane = inbox_lane(row, &supervisor_ids, &aliases);
        (lane, if lane == InboxLane::Operator { row.id } else { 0 })
    });
    let lanes: Vec<InboxLane> = rows
        .iter()
        .map(|row| inbox_lane(row, &supervisor_ids, &aliases))
        .collect();
    if matches!(surfacing, Surfacing::TurnStart)
        && input.submitted_prompt().is_some_and(|prompt| {
            !prompt.trim().is_empty()
                && super::prompt_capture::is_operator_terminal_prompt(input, prompt.trim())
        })
    {
        let earlier: Vec<i64> = rows
            .iter()
            .zip(&lanes)
            .filter(|(_, lane)| **lane == InboxLane::Operator)
            .map(|(row, _)| row.id)
            .collect();
        block_notes.extend(operator_sent_first_note(&earlier));
    }
    let digest_line = digest_row(&digest, *budget);
    if let Some(line) = &digest_line {
        *budget = budget.saturating_sub(line.chars().count());
    }
    Some(SurfacingOutcome {
        text: render_block(&block_notes, &rows, &lanes, digest_line, compact, &polled_unacked),
        complete,
    })
}

/// cas-1f0c: the `[incoming messages]` block: notes first, then the rows.
/// `None` when there is neither.
///
/// cas-bf890: `rows` arrive lane-ordered with their `lanes`; the digest row,
/// when there is one, closes the block as a single line.
fn render_block(
    notes: &[String],
    rows: &[QueuedPrompt],
    lanes: &[InboxLane],
    digest: Option<String>,
    compact: bool,
    polled_unacked: &[i64],
) -> Option<String> {
    if notes.is_empty() && rows.is_empty() && digest.is_none() {
        return None;
    }
    let mut out = String::from("[incoming messages]\n");
    for note in notes {
        out.push_str(note);
        out.push('\n');
    }
    render_rows(&mut out, rows, lanes, compact, polled_unacked);
    if let Some(digest) = digest {
        out.push('\n');
        out.push_str(&digest);
        out.push('\n');
    }
    Some(out)
}

/// cas-062b: Commander messages the operator sent before typing this turn's
/// pane prompt. The hook can only follow the typed prompt, so it says which
/// came first; without this the typed prompt was answered first.
// gate[N-88 notice]: Inbox send-order note
fn operator_sent_first_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "[send order] The operator sent message {} below from Commander before typing this \
         turn's prompt in the pane. Answer in send order: these first, oldest first, then the \
         typed prompt.",
        id_list(ids)
    ))
}

/// cas-6ccb (GH #1215): rows shown again because they were read with
/// `inbox_poll` in an earlier turn and never acknowledged.
fn polled_unacked_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "[not acknowledged] Message {} is a one-time repeat from inbox_poll. Skip if handled.",
        id_list(ids)
    ))
}

/// cas-1f0c: a row the wake named whose assignment no longer applies. Its
/// receipt is written, so without this the wake's promise of a body would end
/// in silence.
// gate[N-85 notice]: Inbox withdrawn note
fn withdrawn_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "[withdrawn] Message {} named by this turn's CAS wake is an assignment or merge alert for \
         a task that no longer needs it, so CAS did not show it. No action is needed.",
        id_list(ids)
    ))
}

/// cas-1f0c: named rows whose body the daemon's time fallback claimed to
/// send in full as a Teams copy. A crash between claim and write leaves no
/// copy, so the note also names `inbox_poll`.
// gate[N-87 notice]: Inbox sent-in-full note
fn sent_in_full_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "[sent in full] Message {} is sent to you in full as its own teammate message (or \
         read it with inbox_poll notification_id=<id>).",
        id_list(ids)
    ))
}

/// cas-1f0c: rows left unread because their bodies did not fit this block.
// gate[N-86 notice]: Inbox not-shown-here note and pending list
fn over_budget_note(
    rows: &[(i64, usize)],
    queue: &dyn cas_store::PromptQueueStore,
) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let (too_long, no_room): (Vec<(i64, usize)>, Vec<(i64, usize)>) = rows
        .iter()
        .copied()
        .partition(|(_, cost)| *cost > cas_store::HOOK_SURFACE_BUDGET_CHARS);
    let ids = |rows: &[(i64, usize)]| id_list(&rows.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    let mut notes = Vec::new();
    if !too_long.is_empty() {
        notes.push(format!(
            "[not shown here] Message {} is too long for this block and stays unread. Its full \
             text comes as its own message; if it is not in your prompt, run inbox_poll \
             notification_id=<id>.",
            ids(&too_long)
        ));
    }
    if !no_room.is_empty() {
        notes.push(format!(
            "[not shown here] Message {} did not fit in this block and stays unread; it is \
             retried automatically at the next eligible turn or tool boundary.",
            ids(&no_room)
        ));
    }
    let mut note = notes.join("\n");
    // Keep the id/summary list inside the hook's existing notes allowance.
    let labels: Vec<_> = rows.iter().map(|(id, _)| format!("#{id} ")).collect();
    let fixed = labels.iter().map(|s| s.chars().count()).sum::<usize>()
        + rows.len().saturating_sub(1) * 2
        + "\nPending: ".len();
    let summary_limit =
        HOOK_MAIL_NOTES_RESERVE_CHARS.saturating_sub(note.chars().count() + fixed) / rows.len();
    let named: Vec<_> = rows
        .iter()
        .zip(labels)
        .map(|((id, _), label)| {
            let summary = match queue.queued_prompt(*id) {
                Ok(row) => row
                    .and_then(|row| row.summary)
                    .unwrap_or_else(|| "no summary".into()),
                Err(error) => {
                    tracing::warn!(prompt_id = id, %error, "overflow summary unavailable");
                    "summary unavailable".into()
                }
            };
            let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
            format!(
                "{label}{}",
                summary
                    .chars()
                    .take(summary_limit.min(80))
                    .collect::<String>()
            )
        })
        .collect();
    note.push_str("\nPending: ");
    note.push_str(&named.join("; "));
    Some(note)
}

fn id_list(ids: &[i64]) -> String {
    ids.iter()
        .map(|id| format!("#{id}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// cas-7bfa (GH #1209): record that this turn's own prompt carried queued
/// rows. Claude Code renders a held Agent Teams copy as a teammate-message
/// turn, and that turn fires no UserPromptSubmit hook, so nothing ever
/// stamped those rows. They stayed `gated` behind later delivered rows and
/// raised false "delivery stalled — recipient unread" notices. At the turn's
/// first tool boundary, each row this turn's prompt really carries takes over
/// the transport claim and is stamped `hook_surfaced`, which marks it
/// delivered. Nothing is rendered: the body is already the turn's prompt.
///
/// "Really carries" means all three hold: the prompt names the row's
/// `[cas #N …]` envelope, the row's own body text appears in the prompt, and
/// the row is addressed to this agent and already holds a transport receipt
/// (`transport_claimed` or `transport_delivered`). An envelope quoted inside
/// another message, or one naming a row no transport ever handed over,
/// therefore never confirms an undelivered row (cas-7bfa review).
///
/// Returns the rows recorded, in id order, so a caller can build on them
/// (cas-1f0c renders pointer-only copies).
pub(crate) fn record_turn_prompt_envelopes(
    cas_root: &Path,
    input: &HookInput,
    prompt: &str,
) -> Vec<QueuedPrompt> {
    let ids = envelope_ids(prompt);
    if ids.is_empty() || !owns_factory_inbox(input) {
        return Vec::new();
    }
    let Ok(queue) = crate::store::open_prompt_queue_store(cas_root) else {
        return Vec::new();
    };
    let aliases = recipient_aliases(input);
    let carried: Vec<i64> = ids
        .into_iter()
        .filter(|id| turn_prompt_carries_row(&*queue, prompt, &aliases, *id))
        .collect();
    if carried.is_empty() {
        return Vec::new();
    }
    let session = factory_session();
    let mut recorded: Vec<QueuedPrompt> = Vec::new();
    for alias in &aliases {
        if let Ok(rows) =
            queue.surface_wake_named_for_recipient(alias, session.as_deref(), &carried)
        {
            recorded.extend(rows);
        }
    }
    recorded.sort_by_key(|row| row.id);
    recorded.dedup_by_key(|row| row.id);
    recorded
}

/// Whether the turn `prompt` delivered queue row `id` to one of `aliases`:
/// a row addressed to them, directly or as a broadcast, for which one of
/// them holds a transport receipt, and whose body text is in the prompt
/// (cas-7bfa). cas-1f0c: the receipt is read per alias, so a broadcast's
/// full-body Teams copy is recorded too.
fn turn_prompt_carries_row(
    queue: &dyn cas_store::PromptQueueStore,
    prompt: &str,
    aliases: &[String],
    id: i64,
) -> bool {
    let Ok(Some(row)) = queue.queued_prompt(id) else {
        return false;
    };
    let body = row.prompt.trim();
    if body.is_empty()
        || !prompt.contains(body)
        || !(row.target == "all_workers"
            || aliases.iter().any(|alias| alias.eq_ignore_ascii_case(&row.target)))
    {
        return false;
    }
    aliases.iter().any(|alias| {
        matches!(
            queue.recipient_receipt(id, alias),
            Ok(Some(
                cas_store::SurfacingSource::TransportClaimed
                    | cas_store::SurfacingSource::TransportDelivered
            ))
        )
    })
}

/// cas-7ce4: the `[cas #N …]` message ids in a submitted prompt. The daemon
/// stamps every queued message's body with this envelope, so a teams copy
/// Claude Code renders as a teammate message names its row.
pub(crate) fn envelope_ids(prompt: &str) -> Vec<i64> {
    const MARKER: &str = "[cas #";
    let mut ids = Vec::new();
    let mut rest = prompt;
    while let Some(start) = rest.find(MARKER) {
        rest = &rest[start + MARKER.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(id) = digits.parse::<i64>()
            && rest[digits.len()..].starts_with(' ')
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// cas-7ce4: messages this turn's prompt names that were already put in front
/// of this agent before this turn: by a hook (turn start or tool boundary) or
/// by its own `inbox_poll`. The prompt names a message by its `[cas #N …]`
/// envelope or by a `CAS wake: message N` pointer.
///
/// cas-1f0c: since a Claude Teams inbox carries only a pointer, the teammate
/// block Claude Code renders after the body was shown holds no second body;
/// this note tells the agent the pointer is to something it already has. The
/// receipt is read per alias, so a broadcast (`target = all_workers`, read
/// state per recipient) is covered too.
fn already_surfaced_envelopes(
    queue: &dyn cas_store::PromptQueueStore,
    prompt: &str,
    aliases: &[String],
) -> Vec<i64> {
    let mut ids = envelope_ids(prompt);
    for id in wake_named_ids(prompt) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.into_iter()
        .filter(|id| {
            aliases.iter().any(|alias| {
                matches!(
                    queue.recipient_receipt(*id, alias),
                    Ok(Some(
                        cas_store::SurfacingSource::HookSurfaced
                            | cas_store::SurfacingSource::InboxPoll
                    ))
                )
            })
        })
        .collect()
}

// gate[N-84 notice]: Inbox already-shown note
fn already_shown_note(ids: &[i64]) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "[already shown] Message {} was shown before this turn. Act only if still pending.",
        id_list(ids)
    ))
}

/// cas-ad92: the message ids named by daemon pointer wakes in a submitted
/// prompt (`CAS wake: message {id} from …`, see `pointer_wake_payload`).
/// cas-7aca: also a typed supervisor wake line (`wake: … (msg {id}) · state
/// below`, see [`crate::state_snapshot::wake_line`]).
/// A named id only selects among rows already addressed to this recipient.
pub(crate) fn wake_named_ids(prompt: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    for id in prompt.lines().filter_map(wake_line_id) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// cas-7a05: the one anchored wake-line parse. A wake starts its line, after
/// any paste wrapper; a handle quoted mid-sentence names no wake.
pub(crate) fn wake_line_id(line: &str) -> Option<i64> {
    let line = line.trim_start().trim_start_matches("\x1b[200~");
    let line = line
        .strip_prefix("<pasted_content")
        .and_then(|rest| rest.split_once('>'))
        .map_or(line, |(_, body)| body.trim_start());
    let rest = line.strip_prefix("CAS wake: message ").or_else(|| {
        let (wake, _) = line.strip_prefix("wake: ")?.split_once(") · state below")?;
        wake.rsplit_once(" (msg ").map(|(_, id)| id)
    })?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Render surfaced rows for injection into the turn.
///
/// Pure so the shape is testable without a store. The rendering states the
/// sender and the message id for every row, because the recipient's only way
/// to acknowledge or reply is to name that id back.
#[cfg(test)]
pub(crate) fn render_surfaced(rows: &[QueuedPrompt]) -> String {
    render_block(&[], rows, &[], None, false, &[]).unwrap_or_default()
}

fn render_rows(
    out: &mut String,
    rows: &[QueuedPrompt],
    lanes: &[InboxLane],
    compact: bool,
    polled_unacked: &[i64],
) {
    for (index, row) in rows.iter().enumerate() {
        let label = lanes.get(index).copied().unwrap_or(InboxLane::Ordinary).label();
        let preserve = preserve_body(row);
        let preview = needs_mail_preview(row);
        if compact && !preserve && !polled_unacked.contains(&row.id)
            && let Some(wake) = crate::state_snapshot::wake(row)
        {
            out.push_str(&wake);
            out.push('\n');
            if preview {
                let budget = ORDINARY_MAIL_CHARS - wake.chars().count() - 2;
                out.push_str(&compact_mail_body(row, budget));
                out.push('\n');
            }
            continue;
        }
        let reply_hint = crate::mcp::tools::service::agent_search_system::message::commander_reply_framing(row)
            .unwrap_or_default();
        let mut frame = format!(
            "\n--- {label}from {} (message {}{}) ---\n{}\n{}",
            row.source,
            row.id,
            if row.urgent { ", urgent" } else { "" },
            crate::mcp::tools::service::agent_search_system::message::first_message_provenance(row),
            reply_hint,
        );
        if !preserve && frame.chars().count() >= cas_store::HOOK_SURFACE_ROW_OVERHEAD_CHARS {
            frame = format!("\n--- {label}message {} ---\n", row.id);
        }
        if !preserve && preview {
            let budget = ORDINARY_MAIL_CHARS - frame.chars().count() - 1;
            out.push_str(&frame);
            out.push_str(&compact_mail_body(row, budget));
        } else {
            out.push_str(&frame);
            out.push_str(row.prompt.trim());
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::{
        ConfirmationSource, NotificationPriority, PromptQueueStore, SqlitePromptQueueStore,
    };
    use chrono::Utc;
    use tempfile::TempDir;

    fn row(id: i64, source: &str, prompt: &str) -> QueuedPrompt {
        QueuedPrompt {
            reference_only: false,
            id,
            source: source.to_string(),
            target: "worker-1".to_string(),
            prompt: prompt.to_string(),
            created_at: Utc::now(),
            processed_at: None,
            factory_session: Some("session".to_string()),
            summary: None,
            priority: NotificationPriority::Normal,
            acked_at: None,
            urgent: false,
            origin: None,
            operator: None,
            recipient_device_id: None,
            kind: None,
            attachments: Vec::new(),
        }
    }

    /// The injected block must name the sender and the message id: a recipient
    /// that cannot identify the message cannot ack or reply to it.
    #[test]
    fn rendering_names_sender_and_message_id() {
        let rendered = render_surfaced(&[
            row(7640, "supervisor", "start cas-7a01"),
            row(7641, "peer", "first line\nsecond line"),
        ]);
        let (heading, bodies) = rendered.split_once("\n\n").unwrap();
        assert!(heading.chars().count() <= 80, "{heading}");
        assert_eq!(heading.lines().count(), 1, "{heading}");
        assert_eq!(bodies.lines().filter(|line| line.starts_with("--- from ")).count(), 2, "{bodies}");
        assert!(bodies.starts_with("--- from supervisor (message 7640) ---"), "{bodies}");
        assert!(bodies.contains("--- from peer (message 7641) ---"), "{bodies}");
        assert!(bodies.contains("\nstart cas-7a01\n"), "{bodies}");
        assert!(bodies.ends_with("\nfirst line\nsecond line\n"), "{bodies}");
    }

    #[test]
    fn ordinary_mail_uses_a_bounded_preview_and_actionable_mail_keeps_its_body() {
        let dir = TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(dir.path()).unwrap();
        queue.init().unwrap();
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let proof = "測".repeat(2_000);
        let body = format!("Review passed for cas-eb51\n{proof}\nSHA: {sha}");
        let id = queue.enqueue_with_session("peer", "worker-1", &body, "session").unwrap();
        let drained = queue.surface_for_recipient_within_budget(
            "worker-1", Some("session"), cas_store::HookDrain::Unseen, 1, cas_store::HOOK_SURFACE_BUDGET_CHARS,
        ).unwrap();
        assert_eq!(drained.rows.len(), 1);
        let preview = render_surfaced(&drained.rows);
        assert!(preview.chars().count() <= 800);
        assert!(preview.contains("Review passed"));
        assert!(preview.contains("cas-eb51") && preview.contains(sha));
        assert!(preview.contains(&format!("coordination action=inbox_poll notification_id={id}")));
        let named = queue.poll_named_for_recipient("worker-1", Some("session"), &[id]).unwrap();
        assert_eq!(named[0].prompt, body);

        let mut attached = drained.rows[0].clone();
        attached.attachments.push(cas_types::ArtifactRef {
            artifact_id: "art-12345678".into(),
            name: "proof.txt".into(),
            mime: "text/plain".into(),
            size_bytes: 2048,
            sha256: "a".repeat(64),
        });
        let preview = render_surfaced(&[attached]);
        assert!(preview.chars().count() <= 800);
        let fetch = "artifact action=fetch task_id=cas-eb51 id=art-12345678";
        assert!(preview.contains(fetch));

        let detail = "Details for the recipient. ".repeat(50);
        let blocker = crate::prompt_revalidation::attach_blocker_envelope(&detail, "peer", Some("cas-eb51"));
        let merge = format!(
            "{detail}\n<cas-merge-request>{{\"task_id\":\"cas-eb51\",\"branch_tip\":\"{sha}\",\"target_branch\":\"main\",\"target_branch_tip\":\"{sha}\"}}</cas-merge-request>"
        );
        let dispatch = crate::prompt_revalidation::verification_dispatch_envelope(
            "dispatch-1", "cas-eb51", "supervisor", "2030-01-01T00:00:00Z",
            "peer", Some(&detail), Some(sha), None,
        );
        for (kind, body) in [("worker_status:blocked", blocker), ("ask", merge), ("task_assignment", dispatch)] {
            let mut mail = row(7642, "peer", &body);
            mail.kind = Some(kind.into());
            let rendered = render_block(&[], &[mail], &[], None, true, &[]).unwrap();
            assert!(rendered.contains(&body), "{kind} must reach the recipient in full");
        }
    }

    /// cas-7f81: the hook surface renders the same operator header the MCP
    /// path does, so a verified Commander message reads as the user on both.
    #[test]
    fn rendering_keeps_the_operator_header_on_hook_surfaced_rows() {
        let mut verified = row(81, "commander:Daniel@iphone-15", "Status please");
        verified.origin = Some(cas_store::QueueOrigin::PairedDevice {
            device_id: "dev-42".into(),
        });
        let rendered = render_surfaced(&[verified]);
        assert!(
            rendered.contains("[cas #81 operator Daniel@iphone-15 verified "),
            "{rendered}"
        );

        assert!(
            !rendered.contains("coordination action=message target=operator"),
            "a mirrored answer must not request a second operator message: {rendered}"
        );
        let spoofed = row(82, "commander:Daniel@iphone-15", "Status please");
        let rendered = render_surfaced(&[spoofed]);
        assert!(rendered.contains("[cas #82 unverified:Daniel@iphone-15 "), "{rendered}");
        assert!(!rendered.contains("in_reply_to=82"), "{rendered}");
    }

    /// cas-1f0c round 3: PostToolUse lessons and guardrail warnings share
    /// the hook output with the mail, so they are reserved inside the cap.
    #[test]
    fn reserved_context_shrinks_the_body_budget() {
        assert_eq!(hook_body_budget(0), cas_store::HOOK_SURFACE_BUDGET_CHARS);
        let lessons = 4_000;
        let budget = hook_body_budget(lessons);
        assert!(budget < cas_store::HOOK_SURFACE_BUDGET_CHARS);
        assert!(lessons + budget + HOOK_MAIL_NOTES_RESERVE_CHARS <= HOOK_CONTEXT_CAP_CHARS);
        assert_eq!(hook_body_budget(HOOK_CONTEXT_CAP_CHARS), 0);

    }

    #[test]
    fn envelope_ids_read_the_message_stamp_cas_7ce4() {
        assert_eq!(
            envelope_ids(
                "[cas #4184530 supervisor-authored 9s replay]\nbody [cas #12 agent-authored 0s first]"
            ),
            vec![4184530, 12]
        );
        assert!(envelope_ids("see [cas #abc] or [cas #12x] or cas #13").is_empty());
        let note = already_shown_note(&[7, 9]).unwrap();
        assert!(
            note.contains("#7, #9") && note.contains("already shown"),
            "{note}"
        );
        assert!(already_shown_note(&[]).is_none());
    }

    #[test]
    fn wake_named_ids_reads_the_daemons_pointer_wake() {
        let wake = crate::ui::factory::daemon::runtime::delivery::pointer_wake_payload(
            "supervisor",
            Some(4182255),
        );
        assert_eq!(wake_named_ids(&wake), vec![4182255]);
        assert_eq!(wake_named_ids(&format!("{wake}\n  {wake}")), vec![4182255]);
        let anonymous =
            crate::ui::factory::daemon::runtime::delivery::pointer_wake_payload("supervisor", None);
        assert!(wake_named_ids(&anonymous).is_empty());
        assert!(wake_named_ids("please read CAS wake: message 7 later").is_empty());
        // cas-7aca: a typed wake line, as Claude wraps a pasted turn.
        let pasted = "<pasted_content id=\"1\">wake: status from w (msg 77) · state below</pasted_content>";
        assert_eq!(wake_named_ids(pasted), vec![77]);
        // cas-7a05: an operator quoting a handle mid-sentence names no wake.
        assert!(wake_named_ids("it said wake: status from w (msg 9) · state below").is_empty());
    }

    #[test]
    fn rendering_marks_urgent_rows() {
        let mut urgent = row(1, "supervisor", "stop");
        urgent.urgent = true;
        assert!(render_surfaced(&[urgent]).contains("urgent"));
    }

    #[test]
    fn turn_start_does_not_replay_a_transport_delivered_spawn_brief_after_progress() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &cas_root);
        let task_store = crate::store::open_task_store(&cas_root).unwrap();
        let mut task = cas_types::Task::new(
            "cas-7c1e".to_string(),
            "spawn brief already acted on".to_string(),
        );
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some("worker-1".to_string());
        task_store.add(&task).unwrap();

        let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
        let prompt = "You were spawned for task cas-7c1e — \"spawn brief already acted on\" — and it is assigned to you now."
            .to_string()
            + "\nStart with `mcp__cs__task action=show id=cas-7c1e`, then `mcp__cs__task action=start id=cas-7c1e` before you change any code.";
        let id = queue
            .enqueue_with_summary(
                "director",
                "worker-1",
                &prompt,
                Some("session"),
                Some("Assigned task: cas-7c1e"),
            )
            .unwrap();
        queue.mark_transport_delivered(id).unwrap();
        queue
            .record_recipient_surfaced(
                id,
                "worker-1",
                cas_store::SurfacingSource::TransportDelivered,
            )
            .unwrap();

        env.set("CAS_AGENT_NAME", "worker-1");
        env.set("CAS_FACTORY_SESSION", "session");
        let mut input = HookInput {
            hook_event_name: "UserPromptSubmit".to_string(),
            ..Default::default()
        };
        input.agent_role = Some("worker".to_string());

        assert_eq!(
            surface_factory_inbox(Some(&cas_root), &input),
            None,
            "a stale spawn brief must be consumed without replaying task-start boilerplate"
        );
    }

    /// cas-78d3 (GH #165) — the regression this whole task exists for.
    ///
    /// The payload literal below is the CONTRACT: it is the shape Claude Code
    /// actually sends on `UserPromptSubmit`, submitted text under the key
    /// **`prompt`**. Cassy's `HookInput` matched only `user_prompt`/`userPrompt`,
    /// so on every real turn `user_prompt` deserialized to `None`,
    /// `handle_user_prompt_submit` hit its empty-prompt early return, and the
    /// surfacing block never ran — which is why `acked_via = 'hook_surfaced'`
    /// had zero rows in production while the store-side code that writes it was
    /// shipped, correct and fully unit-tested.
    ///
    /// This asserts the whole seam in one pass: raw JSON in the real shape →
    /// handler → injected context → `acked_via` persisted. Do not rewrite the
    /// literal to use `user_prompt`; that is precisely the assumption that made
    /// the bug invisible for a full release.
    #[test]
    fn stalled_nudge_hooks_skip_routine_alarm_at_turn_and_tool_boundaries() {
        let mut env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("worker-stall-hook")),
            ("CAS_FACTORY_SESSION", Some("stall-hook-session")),
        ]);
        let temp = TempDir::new().unwrap();
        env.set("CAS_ROOT", temp.path());
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let outcome = store.enqueue_worker_stall_nudge("worker-stall-hook", "you are stalled",
            "stall-hook-session", "cas-stall-hook", "worker-attention:hook-test").unwrap();
        let id = match outcome {
            cas_store::EnqueueIdempotentResult::Created(id) | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
        };
        let mut input: HookInput = serde_json::from_str(r#"{
            "session_id":"hook-stall", "cwd":"/tmp", "hook_event_name":"UserPromptSubmit", "prompt":"continue"
        }"#).unwrap();
        input.agent_role = Some("worker".into());
        let at_turn = surface_factory_inbox(Some(temp.path()), &input);
        let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
        let at_tool = surface_factory_inbox_after_tool_result(Some(temp.path()), &input, None, &mut budget)
            .and_then(|outcome| outcome.text);
        let in_turn = surface_factory_inbox_after_tool_result(Some(temp.path()), &input,
            Some(CurrentTurn { started_at: Utc::now(), prompt: "continue" }), &mut budget)
            .and_then(|outcome| outcome.text);
        assert!(at_turn.is_none() && at_tool.is_none() && in_turn.is_none(),
            "automatic hook surfacing must leave premise-sensitive nudges to the daemon");
        let queued = store.queued_prompt(id).unwrap().unwrap();
        assert!(queued.processed_at.is_none() && queued.acked_at.is_none(),
            "skipped nudges must not acquire false delivery receipts");
    }

    #[test]
    fn claude_real_payload_surfaces_mail_and_stamps_hook_surfaced() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        env.set("CAS_ROOT", temp.path());
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let id = store
            .enqueue_with_session("supervisor", "worker-78d3", "ship cas-78d3", "sess-78d3")
            .unwrap();

        env.set("CAS_AGENT_NAME", "worker-78d3");
        env.set("CAS_FACTORY_SESSION", "sess-78d3");

        let mut input: HookInput = serde_json::from_str(
            r#"{
                 "session_id": "s-78d3",
                 "transcript_path": "/tmp/transcript.jsonl",
                 "cwd": "/tmp",
                 "hook_event_name": "UserPromptSubmit",
                 "prompt": "continue"
               }"#,
        )
        .expect("Claude's real UserPromptSubmit payload must deserialize");
        input.agent_role = Some("worker".to_string());

        assert_eq!(
            input.submitted_prompt(),
            Some("continue"),
            "Claude sends the submitted text as `prompt`; if this is None the \
             handler bails before surfacing and GH #165 is back"
        );

        let out = super::super::prompt_capture::handle_user_prompt_submit(&input, Some(temp.path()))
            .expect("handler must not error");
        let context = out
            .user_prompt_context()
            .expect("mail must be injected into the turn");
        assert!(
            context.contains("ship cas-78d3"),
            "surfaced context missing the message body: {context}"
        );

        let report = store
            .message_delivery_report(id)
            .unwrap()
            .expect("row must exist");
        assert_eq!(
            report.confirmation_source,
            ConfirmationSource::HookSurfaced,
            "a row injected into a live turn must be acked hook_surfaced — an \
             unacked row is the 100%-unreconciled steady state of GH #165"
        );
    }

    /// The empty-prompt early return used to sit ABOVE the surfacing block, so
    /// a blank prompt silently withheld a factory agent's mail. Surfacing must
    /// not depend on a capture precondition it has nothing to do with.
    #[test]
    fn a_blank_prompt_still_surfaces_mail() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        env.set("CAS_ROOT", temp.path());
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        store
            .enqueue_with_session("supervisor", "worker-blank", "urgent context", "sess-blank")
            .unwrap();

        env.set("CAS_AGENT_NAME", "worker-blank");
        env.set("CAS_FACTORY_SESSION", "sess-blank");

        let mut input = HookInput {
            hook_event_name: "UserPromptSubmit".to_string(),
            user_prompt: Some("   ".to_string()),
            ..Default::default()
        };
        input.agent_role = Some("worker".to_string());

        let out =
            super::super::prompt_capture::handle_user_prompt_submit(&input, Some(temp.path()))
                .expect("handler must not error");

        assert!(
            out.user_prompt_context()
                .is_some_and(|c| c.contains("urgent context")),
            "a blank prompt is still a turn the recipient is taking; mail \
             withheld from it is mail withheld indefinitely"
        );
    }

    /// AC2/AC3 core: a row surfaced once is receipted at injection time, so a
    /// second turn start never re-injects it. This is the GH #124 storm guard.
    #[test]
    fn a_surfaced_row_is_never_surfaced_twice() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        env.set("CAS_ROOT", temp.path());
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        store
            .enqueue_with_session("supervisor", "worker-1", "do the thing", "session")
            .unwrap();

        let first = store
            .surface_unseen_for_recipient("worker-1", Some("session"), 10)
            .unwrap();
        assert_eq!(first.len(), 1, "the message must reach the first turn");

        let second = store
            .surface_unseen_for_recipient("worker-1", Some("session"), 10)
            .unwrap();
        assert!(
            second.is_empty(),
            "re-injecting a receipted row into a later turn is the GH #124 storm"
        );
    }
}
