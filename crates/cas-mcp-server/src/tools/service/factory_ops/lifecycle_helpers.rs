//! Spawn lifecycle and task rendering helpers, worker target parsing and provisioner build checks.

use super::*;

/// How long a spawn request may sit in a non-terminal state before
/// `worker_status` calls it out as unconfirmed (GH #60).
///
/// Deliberately longer than a provisioning pass (git worktree add + submodule
/// init + hook install) and shorter than a supervisor's patience. A request
/// still `queued` past this point means nothing is consuming the queue at all —
/// the original incident, where two requests returned success-shaped receipts
/// and both daemon logs stayed zero bytes.
pub(super) const SPAWN_UNCONFIRMED_SECS: i64 = 90;

/// Window of spawn history worth showing. Older terminal rows are noise.
pub(super) const SPAWN_HISTORY_WINDOW_SECS: i64 = 1800;

/// cas-7fc3 (GH #1381): describe the live verification dispatch a parked
/// task is waiting on, so `worker_status` names the verifier as the next
/// action owner instead of the worker. A Blocked task counts only when the
/// documented verification wait is its sole hold.
pub(super) fn pending_verification_summary(cas_root: &std::path::Path, task: &cas_types::Task) -> Option<String> {
    let dispatch = cas_store::get_latest_verification_dispatch(cas_root, &task.id).ok()??;
    if !dispatch.is_live_at(chrono::Utc::now()) {
        return None;
    }
    if task.status == cas_types::TaskStatus::Blocked
        && !crate::tools::core::task::block_hold::blocked_only_by_verification_wait(
            cas_root, &task.id, &dispatch.id,
        )
    {
        return None;
    }
    let owner = crate::store::open_agent_store(cas_root)
        .ok()
        .and_then(|agents| agents.get(&dispatch.owner_agent_id).ok())
        .map(|agent| agent.name)
        .unwrap_or_else(|| dispatch.owner_agent_id.clone());
    Some(format!(
        "dispatch {} owned by {owner}, deadline {}",
        dispatch.id,
        dispatch.deadline_at.format("%Y-%m-%d %H:%M UTC")
    ))
}

/// Render the task a worker is holding, for `worker_status` (GH #67).
///
/// The roster already knew the assignment; it just never said so, and the
/// documented workaround was `git -C .cas/worktrees/<name> log/status` plus a
/// task lookup. An idle-looking worker with `cas-1234 (in progress)` next to it
/// is a different conversation from one with nothing assigned — that
/// distinction is the whole of GH #67 item 1.
///
/// Pure over its inputs so every branch is testable without a store.
pub(super) fn format_assigned_task_info(
    in_progress: Option<(&str, &str)>,
    assigned_open: Option<(&str, &str, bool)>,
    parked: Option<(&str, &str, cas_types::TaskStatus)>,
    parked_merge_already_integrated: bool,
    pending_verification: Option<&str>,
) -> String {
    const TITLE_CAP: usize = 60;
    let truncate = |title: &str| -> String {
        let title = title.trim();
        if title.chars().count() <= TITLE_CAP {
            return title.to_string();
        }
        let short: String = title.chars().take(TITLE_CAP).collect();
        format!("{}…", short.trim_end())
    };

    match (in_progress, assigned_open, parked) {
        (Some((id, title)), _, _) => {
            format!("\n    task: {id} (in progress) — {}", truncate(title))
        }
        // Assigned but not started: the dispatch grace window, or a worker that
        // never picked the task up. Naming it lets the supervisor tell those
        // apart without opening anything.
        (None, Some((id, title, true)), _) => format!(
            "\n    task: {id} (verification rejected; assigned worker inactive) — {} → WAITING ON YOU: resume the existing worker or replace it",
            truncate(title)
        ),
        (None, Some((id, title, false)), _) => {
            format!(
                "\n    task: {id} (assigned, not started) — {}",
                truncate(title)
            )
        }
        (None, None, Some((id, title, status)))
            if pending_verification.is_some()
                && ((status == cas_types::TaskStatus::AwaitingMerge
                    && parked_merge_already_integrated)
                    || status == cas_types::TaskStatus::Blocked) =>
        {
            // A merged delivery is closed or returned by its verdict. A worker
            // in the Blocked wait needs supervisor close recovery after PASS, and
            // nothing is promised for a FAIL.
            let outcome = if status == cas_types::TaskStatus::Blocked {
                "a PASS leaves remaining ordinary close recovery with the supervisor"
            } else {
                "a PASS closes it and a FAIL returns it to the worker"
            };
            format!(
                "\n    task: {id} (awaiting verification) — {} → WAITING ON VERIFIER: {}; {outcome}. Do not message the worker to close.",
                truncate(title),
                pending_verification.unwrap_or_default()
            )
        }
        (None, None, Some((id, title, status))) => {
            // Matched exhaustively on purpose: a catch-all would silently
            // relabel any status added to the parked set later.
            let (label, waiting) = match status {
                cas_types::TaskStatus::AwaitingMerge if parked_merge_already_integrated => (
                    "delivered-and-merged, awaiting merge verdict",
                    "WAITING ON VERDICT: inspect the task's merge and verification state",
                ),
                cas_types::TaskStatus::AwaitingMerge => (
                    "finished, awaiting merge",
                    "WAITING ON YOU: merge its branch, then it can close",
                ),
                cas_types::TaskStatus::Blocked => (
                    "blocked",
                    "WAITING ON YOU: clear the blocker or reassign — the worker cannot proceed",
                ),
                cas_types::TaskStatus::Open
                | cas_types::TaskStatus::InProgress
                | cas_types::TaskStatus::Closed => ("parked", "WAITING ON YOU: check the task"),
                cas_types::TaskStatus::Cancelled => (
                    "cancelled without delivery",
                    "WAITING ON YOU: no delivery or merge action is pending",
                ),
            };
            format!(
                "\n    task: {id} ({label}) — {} → {waiting}",
                truncate(title)
            )
        }
        (None, None, None) => "\n    task: none assigned".to_string(),
    }
}

/// Render the recent spawn lifecycle for `worker_status` (GH #60).
///
/// The enqueue receipt proves only that a row was inserted. This section is
/// what makes the documented supervisor guard — "call `worker_status` after
/// every `spawn_workers` and don't report dispatch complete until the worker
/// appears" — structural rather than a habit, and it names which worker each
/// request produced so two in-flight anonymous spawns can never be
/// cross-attributed.
///
/// Pure over its inputs so the interesting states are unit-testable without a
/// daemon, a queue, or a clock.
/// Render the undelivered-lifecycle-relay banner for `worker_status`
/// (cas-7787, GH #160).
///
/// Each row is a moment Cassy told the supervisor a lane was parked behind them
/// and the message did not arrive. In the reported session four of these went
/// completely unrecorded, so the supervisor's `worker_status` looked healthy
/// while three finished lanes waited on a human to notice.
///
/// Empty input renders NOTHING — a banner that appears when there is no
/// problem is a banner people learn to skip, and this one has to be believed
/// the one time it fires.
///
/// Queue and task lookups come in through [`RelayReader`], so the wording and
/// the empty case are unit-testable without a daemon, a queue, or a clock.
pub(super) fn format_undelivered_relay_section(
    rows: &[cas_store::UndeliveredLifecycleRelay],
    reader: &RelayReader<'_>,
) -> String {
    format_undelivered_relay_detail_at(rows, chrono::Utc::now(), false, reader)
}

/// What the session reading `worker_status` knows about a relay.
pub(super) struct RelayReader<'a> {
    /// The task is closed or cancelled. An unreadable task is not terminal.
    pub task_terminal: &'a dyn Fn(&str) -> bool,
    /// `message_ack` on this relay would succeed for the reader.
    pub can_acknowledge: &'a dyn Fn(&cas_store::UndeliveredLifecycleRelay) -> bool,
}

/// Unfinished tasks a worker-death relay names; `None` for other relays.
fn unfinished_death_tasks(
    row: &cas_store::UndeliveredLifecycleRelay,
    reader: &RelayReader<'_>,
) -> Option<Vec<String>> {
    let envelope = crate::prompt_revalidation::parse_worker_died_envelope(&row.prompt)?;
    let mut tasks = envelope.held_tasks;
    tasks.extend(envelope.recovered_tasks);
    tasks.extend(envelope.preserved_delivery_tasks);
    tasks.sort();
    tasks.dedup();
    tasks.retain(|task| !(reader.task_terminal)(task));
    Some(tasks)
}

pub(super) fn format_undelivered_relay_detail_at(
    rows: &[cas_store::UndeliveredLifecycleRelay],
    now: chrono::DateTime<chrono::Utc>,
    detail: bool,
    reader: &RelayReader<'_>,
) -> String {
    let stale_before = now - chrono::Duration::hours(24);
    let actionable = rows
        .iter()
        .filter(|row| unfinished_death_tasks(row, reader).is_none_or(|tasks| !tasks.is_empty()))
        .collect::<Vec<_>>();
    if actionable.is_empty() {
        return String::new();
    }
    let (recent, stale): (Vec<_>, Vec<_>) = actionable
        .into_iter()
        .partition(|row| detail || row.created_at >= stale_before);
    let total = recent.len() + stale.len();
    let displayed = if detail { recent.len() } else { recent.len().min(10) };
    let mut out = String::new();
    out.push_str(&format!(
        "🔴 UNDELIVERED SUPERVISOR RELAY ({total} total; displaying {displayed}) — these never reached you:\n",
    ));
    for row in recent.into_iter().take(displayed) {
        let what = row
            .summary
            .as_deref()
            .unwrap_or("task lifecycle transition");
        let can_acknowledge = (reader.can_acknowledge)(row);
        let acknowledge = row
            .notification_id()
            .filter(|_| can_acknowledge)
            .map(|id| {
                format!(
                    "; after reconciling: `coordination action=message_ack notification_id={id}`"
                )
            })
            .unwrap_or_default();
        out.push_str(&format!(
            "  • {what} (queued {}, source {}, stage {}{acknowledge})\n",
            row.created_at.to_rfc3339(),
            row.source,
            row.stage
        ));
        if let Some(hold_detail) = &row.detail {
            out.push_str(&format!("    {hold_detail}\n"));
        }
        if let Some(tasks) = unfinished_death_tasks(row, reader) {
            out.push_str(&format!("    unfinished: {}\n", tasks.join(", ")));
        }
        if !can_acknowledge {
            out.push_str(&format!(
                "    from session {}; this session cannot acknowledge it. Continue from the task.\n",
                row.factory_session.as_deref().unwrap_or("unknown"),
            ));
        }
        if detail {
            let next = if row.processed_at.is_some() {
                if can_acknowledge {
                    "reconcile the pending work and acknowledge this relay".to_string()
                } else {
                    "reconcile the pending work".to_string()
                }
            } else if let Some(at) = row.next_attempt_at {
                format!("recheck {}", at.to_rfc3339())
            } else {
                "retry when the recipient is ready".to_string()
            };
            out.push_str(&format!(
                "    age {}s; next: {next}\n",
                (now - row.created_at).num_seconds().max(0),
            ));
            if let Some(alert_id) = row.operator_alert_id {
                out.push_str(&format!("    operator alert #{alert_id} recorded\n"));
            }
        }
    }
    if !stale.is_empty() {
        const STALE_ACK_HINTS: usize = 5;
        let ack_ids = stale
            .iter()
            .filter(|row| (reader.can_acknowledge)(row))
            .filter_map(|row| row.notification_id())
            .collect::<Vec<_>>();
        let mut acks = ack_ids
            .iter()
            .take(STALE_ACK_HINTS)
            .map(|id| format!("`coordination action=message_ack notification_id={id}`"))
            .collect::<Vec<_>>();
        if ack_ids.len() > STALE_ACK_HINTS {
            acks.push(format!("and {} more", ack_ids.len() - STALE_ACK_HINTS));
        }
        out.push_str(&format!(
            "  + {} older than 24 h (oldest {}), not listed. Check each task{}\n",
            stale.len(),
            stale
                .iter()
                .map(|row| row.created_at)
                .min()
                .map(|at| at.format("%Y-%m-%d").to_string())
                .unwrap_or_default(),
            if acks.is_empty() {
                " (`factory action=worker_status detail=true` lists them)".to_string()
            } else {
                format!(", then clear it: {}", acks.join(", "))
            }
        ));
        const STALE_TASKS: usize = 10;
        let mut tasks = stale
            .iter()
            .filter_map(|row| unfinished_death_tasks(row, reader))
            .flatten()
            .collect::<Vec<_>>();
        tasks.sort();
        tasks.dedup();
        if !tasks.is_empty() {
            let more = tasks.len().saturating_sub(STALE_TASKS);
            tasks.truncate(STALE_TASKS);
            if more > 0 {
                tasks.push(format!("and {more} more"));
            }
            out.push_str(&format!("    unfinished: {}\n", tasks.join(", ")));
        }
    }
    out.push_str(
        "  These lanes may still be waiting on you. Open each task directly \
         (`task action=show id=<id>`) — a missing relay is not evidence the work was handled.\n\n",
    );
    out
}

/// Select launch records that can be stopped before their PTY has registered
/// an Agent row. `id` accepts either the eventual worker name or the durable
/// spawn-request id included in the launch receipt.
pub(super) fn select_launched_shutdown_targets(
    launched_workers: &[cas_store::SpawnLifecycle],
    requested_id: Option<&str>,
    requested_names: &[String],
    count: Option<i32>,
) -> Vec<cas_store::SpawnLifecycle> {
    if let Some(id) = requested_id {
        launched_workers
            .iter()
            .filter(|spawn| spawn.worker_name.as_deref() == Some(id) || spawn.id.to_string() == id)
            .cloned()
            .collect()
    } else if !requested_names.is_empty() {
        launched_workers
            .iter()
            .filter(|spawn| {
                spawn
                    .worker_name
                    .as_deref()
                    .is_some_and(|name| requested_names.iter().any(|requested| requested == name))
            })
            .cloned()
            .collect()
    } else if count.unwrap_or(0) == 0 {
        launched_workers.to_vec()
    } else {
        launched_workers
            .iter()
            .take(count.unwrap_or_default() as usize)
            .cloned()
            .collect()
    }
}

/// A spawn request still short of a terminal state after
/// `SPAWN_UNCONFIRMED_SECS` never registered a worker.
pub(super) fn spawn_unconfirmed(row: &cas_store::SpawnLifecycle, now: chrono::DateTime<chrono::Utc>) -> bool {
    !row.state.is_terminal() && (now - row.created_at).num_seconds() >= SPAWN_UNCONFIRMED_SECS
}

pub(super) fn format_spawn_lifecycle_section(
    rows: &[cas_store::SpawnLifecycle],
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    use cas_store::SpawnLifecycleState as State;

    let recent: Vec<&cas_store::SpawnLifecycle> = rows
        .iter()
        .filter(|row| (now - row.created_at).num_seconds() <= SPAWN_HISTORY_WINDOW_SECS)
        .collect();
    if recent.is_empty() {
        return String::new();
    }

    let mut out = String::from("\nRecent spawn requests:\n");
    let mut unconfirmed = 0usize;
    let mut failed = 0usize;

    for row in recent {
        let age = (now - row.created_at).num_seconds().max(0);
        let stale = spawn_unconfirmed(row, now);
        let who = row
            .worker_name
            .as_deref()
            .map(|name| format!(" → {name}"))
            .unwrap_or_else(|| {
                if row.requested_names.is_empty() {
                    String::new()
                } else {
                    format!(" → (requested {})", row.requested_names.join(", "))
                }
            });

        let status = match row.state {
            State::Registered => "registered".to_string(),
            State::Failed => "FAILED".to_string(),
            other if stale => format!("{} — UNCONFIRMED", other.as_str()),
            other => other.as_str().to_string(),
        };
        if row.state == State::Failed {
            failed += 1;
        } else if stale {
            unconfirmed += 1;
        }

        let reason = row
            .detail
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(|d| format!(" — {d}"))
            .unwrap_or_default();
        let task = row
            .task_id
            .as_deref()
            .map(|t| format!(" [task {t}]"))
            .unwrap_or_default();

        out.push_str(&format!(
            "  • request {}{}: {} ({age}s ago){}{}\n",
            row.id, who, status, task, reason
        ));
    }

    if failed > 0 || unconfirmed > 0 {
        out.push_str(&format!(
            "  ⚠ {failed} failed, {unconfirmed} unconfirmed after {SPAWN_UNCONFIRMED_SECS}s. \
             An UNCONFIRMED request means the worker never registered — treat it as not \
             dispatched, and check the daemon logs before re-spawning.\n"
        ));
    }

    out
}

// gate-audit[is_supervisor]: input Authenticated supervisor role enforcing worker-hold authority.
pub(super) fn worker_hold_role_gate(is_supervisor: bool, action: &str) -> Result<(), String> {
    if is_supervisor {
        Ok(())
    } else {
        Err(crate::gates::tag("H-45", format!(
            "coordination {action} rejected: only supervisors may change a worker's director hold state"
        )))
    }
}

pub(super) fn parse_worker_name_filter(filter: Option<&String>) -> std::collections::HashSet<String> {
    filter
        .into_iter()
        .flat_map(|names| parse_worker_name_list(names))
        .collect()
}

/// cas-4691 (GH #976): read a `worker_names` value in either shape a caller
/// sends. The parameter is a comma-separated string, but its plural name
/// invites a JSON array, and `shutdown_workers` rejected `["wild-phoenix-59"]`
/// as unknown while listing that worker as known. A value that parses as a
/// JSON array of strings is taken element by element; anything else is split
/// on commas with brackets and quotes stripped. Order is kept and repeats are
/// dropped.
pub(super) fn parse_worker_name_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let names: Vec<String> = match trimmed
        .starts_with('[')
        .then(|| serde_json::from_str::<Vec<String>>(trimmed).ok())
        .flatten()
    {
        Some(array) => array.iter().map(|name| strip_target_wrapping(name)).collect(),
        None => trimmed.split(',').map(strip_target_wrapping).collect(),
    };
    let mut unique = Vec::with_capacity(names.len());
    for name in names {
        if !name.is_empty() && !unique.contains(&name) {
            unique.push(name);
        }
    }
    unique
}

/// Trim one element of a target list down to the bare identifier.
///
/// The parameter is typed as a comma-separated string, but its plural name
/// invites a JSON array and callers write one (cas-2c05: a supervisor called
/// `worker_names=["quick-dolphin-15"]`). Left alone, the literal `["name"]`
/// text is compared against `name`, never matches, and the tool reports the
/// worker as unknown while printing it in the known list of the same message.
/// Accepting both shapes is bounded and explicit — brackets and quotes are
/// stripped, nothing else is guessed.
pub(super) fn strip_target_wrapping(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string()
}

/// The single definition of "does this worker answer to this target".
///
/// cas-2c05: the shutdown resolver matched `worker_names` against the name
/// ONLY, while the `id` selector matched name-or-id and the error message
/// printed a known-workers list built from a third filter. Those three
/// disagreeing about identity is the bug itself, so identity now has exactly
/// one definition and every caller uses it.
///
/// Names are compared case-insensitively; ids are not, because an id is opaque
/// and a case-folded comparison of opaque tokens invites false positives.
pub(super) fn worker_answers_to(worker: &cas_types::Agent, target: &str) -> bool {
    let target = target.trim();
    worker.name.eq_ignore_ascii_case(target)
        || worker.id == target
        || worker
            .cc_session_id
            .as_deref()
            .is_some_and(|session| session == target)
}

/// How many undrained spawn-queue rows `spawn_workers` scans when checking
/// whether a task_id already authorized a spawn (cas-549c, GH #96). The queue
/// is drained every daemon tick, so the pending set is small; this is a bound
/// against a pathologically backed-up queue, not a correctness knob.
pub(super) const SPAWN_QUEUE_DUPLICATE_SCAN: usize = 100;

pub(super) fn no_active_epic_guidance(why: &str) -> String {
    let tool_prefix = crate::tools::core::guidance::caller_prefix();
    format!(
        "No active EPIC found, and {why} Either name the work directly or open an EPIC:\n\
         0. Spawn for one existing open task (no EPIC needed): \
         {tool_prefix}factory action=spawn_workers count=1 task_id=<task-id>\n\
         1. Create EPIC: {tool_prefix}task action=create task_type=epic title=\"...\" description=\"...\"\n\
         2. Or assign existing EPIC: {tool_prefix}task action=start id=<epic-id>\n\
         3. Optionally gather requirements using the cas-supervisor skill's planning references\n\
         4. Break into tasks using the cas-supervisor skill's planning references\n\
         5. Then spawn workers to work on the tasks"
    )
}

pub(super) enum FactoryProvisionBuildCheck {
    Compatible,
    Mismatch(String),
    Skipped(&'static str),
}

pub(super) fn known_factory_build_id(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"))
}

pub(super) fn factory_provision_build_compatibility(
    session: &str,
    provisioner_build: Option<&str>,
) -> FactoryProvisionBuildCheck {
    let session_arg = shell_words::quote(session);
    let metadata_path = cas_sessions::session::metadata_path(session);
    let raw = match std::fs::read_to_string(&metadata_path) {
        Ok(raw) => raw,
        Err(_) => return FactoryProvisionBuildCheck::Skipped("session build metadata unavailable"),
    };
    let metadata = match serde_json::from_str::<SessionMetadata>(&raw) {
        Ok(metadata) => metadata,
        Err(_) => return FactoryProvisionBuildCheck::Skipped("session build metadata invalid"),
    };
    let Some(daemon_build) = known_factory_build_id(metadata.daemon_build_hash.as_deref()) else {
        return FactoryProvisionBuildCheck::Skipped("daemon build ID unavailable");
    };
    // On Linux the executable pin links the running daemon’s process image.
    if cas_delivery::factory_wire::session::daemon_identity_is_live(&metadata)
        && let Some(Ok(pinned)) = cas_sessions::provisioner::pinned_provisioner_build_hash(session)
    {
        return if known_factory_build_id(Some(&pinned)) == Some(daemon_build) {
            FactoryProvisionBuildCheck::Compatible
        } else {
            FactoryProvisionBuildCheck::Mismatch(format!(
                "provision_build_mismatch: factory session {session} daemon build {daemon_build} differs from its pinned provisioner build {pinned}. Update this factory daemon before spawning: run `cas factory reexec --session={session_arg}`."
            ))
        };
    }
    let Some(provisioner_build) = known_factory_build_id(provisioner_build) else {
        return FactoryProvisionBuildCheck::Skipped("provisioner build ID unavailable");
    };
    if daemon_build != provisioner_build {
        return FactoryProvisionBuildCheck::Mismatch(format!(
            "provision_build_mismatch: factory session {session} daemon build {daemon_build} differs from installed provisioner build {provisioner_build}. Try `cas factory reexec --session={session_arg}`. Only daemons too old to support reexec require stopping with `cas kill {session_arg}` and relaunching `cas factory` before spawning."
        ));
    }
    FactoryProvisionBuildCheck::Compatible
}
