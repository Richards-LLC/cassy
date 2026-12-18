use std::collections::HashSet;

use cas_mux::SupervisorCli;
use cas_types::TaskStatus;

use crate::config::AutoPromptConfig;

use super::super::data::DirectorData;
use super::super::events::{self, DirectorEvent};
use super::merge_alerts::{is_merge_required_idle, merge_required_idle_prompt_text};
use super::{
    EpicCompletionOwnershipSource, EpicCompletionRoute, MergeAlertEvidence, Prompt,
    dispatchable_ready_count, epic_completion_context, epic_completion_is_current,
    live_worker_session_id, route_epic_completion, snapshot_stamp, task_assigned_to_worker,
    with_response_instructions,
};

/// Generate a prompt for a detected event
///
/// Returns `Some(Prompt)` if a prompt should be sent for this event,
/// or `None` if no prompt is needed or if the event type is disabled in config.
///
/// `data` may be epic-scoped (filtered to the currently-tracked epic, e.g. for
/// `WorkerIdle`'s ready-task counting — cas-405f). `unfiltered_data` must
/// always be the true, never-epic-filtered task snapshot; it backs
/// `TaskCompleted`'s render-time safety net (cas-6aaf / cas-dbbe), which needs
/// to see tasks outside the tracked epic to avoid confirming a false "has
/// closed" for a task that's merely out of the current epic's display scope.
/// Callers with only one snapshot available (e.g. most tests) may pass the
/// same value for both.
///
/// `merge_alert_evidence` (cas-6883) is the live git evidence a caller
/// already computed via `check_merge_alert_freshness` for THIS event, or
/// `None` when the caller skipped that check (most tests) or the event
/// isn't a merge-required idle signal. This function never runs git itself
/// (it stays a pure function over in-memory snapshots) — the freshness
/// re-check, including the decision to drop a stale alert entirely, is the
/// caller's responsibility (`revalidate_and_prompt_for_delivery`).
/// Thin shim over [`generate_prompt_at`] that stamps taskless-worker notices
/// with `Utc::now()`. Production callers use `generate_prompt_at` and pass the
/// instant the delivery-time snapshot was actually read, so the stamp names the
/// snapshot's age rather than the render's (cas-ae6d / GH #100). Mirrors the
/// `detect_changes` / `detect_changes_at` clock-injection pattern in events.rs.
///
/// Test-only: every production caller has a real snapshot instant to pass, so
/// keeping this out of non-test builds means no prompt can quietly stamp a
/// notice with render time instead of read time.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub fn generate_prompt(
    event: &DirectorEvent,
    data: &DirectorData,
    unfiltered_data: &DirectorData,
    supervisor_name: &str,
    config: &AutoPromptConfig,
    supervisor_cli: SupervisorCli,
    worker_cli: SupervisorCli,
    gated_task_ids: &HashSet<String>,
    merge_alert_evidence: Option<&MergeAlertEvidence>,
) -> Option<Prompt> {
    generate_prompt_at(
        event,
        data,
        unfiltered_data,
        supervisor_name,
        config,
        supervisor_cli,
        worker_cli,
        gated_task_ids,
        merge_alert_evidence,
        chrono::Utc::now(),
    )
}

/// [`generate_prompt`] with the snapshot instant injected.
///
/// `snapshot_at` is when `unfiltered_data` was read from the store. Idle /
/// registration notices that report "nothing dispatchable" carry it verbatim so
/// the recipient can tell a genuinely-empty queue from a notice built against a
/// snapshot that has since been overtaken by an assignment (cas-ae6d, GH #100).
#[allow(clippy::too_many_arguments)]
pub fn generate_prompt_at(
    event: &DirectorEvent,
    data: &DirectorData,
    unfiltered_data: &DirectorData,
    supervisor_name: &str,
    config: &AutoPromptConfig,
    supervisor_cli: SupervisorCli,
    worker_cli: SupervisorCli,
    gated_task_ids: &HashSet<String>,
    merge_alert_evidence: Option<&MergeAlertEvidence>,
    snapshot_at: chrono::DateTime<chrono::Utc>,
) -> Option<Prompt> {
    // Check global enable flag first
    if !config.enabled {
        return None;
    }
    let supervisor_prefix = supervisor_cli.backend().capabilities().tool_prefix;
    let worker_prefix = worker_cli.backend().capabilities().tool_prefix;

    match event {
        DirectorEvent::QaWalkAttention { text, .. } => Some(Prompt {
            merge_ready: false, merge_alert: None, target: supervisor_name.into(), text: text.clone(),
            stall_nudge_task: None, retract_worker: None, retract_task: None, retract_epic: None,
            drop_if_worker_assigned: None, durable_retry: false,
        }),
        DirectorEvent::SupervisorStalled { .. } => None,
        DirectorEvent::TaskAssigned {
            task_id,
            task_title,
            worker,
        } => {
            // A supervisor may own a gate task, but is never a worker to be
            // handed the worker assignment template. Keep this delivery-time
            // defence even though the detector also excludes supervisors: a
            // queued event can outlive detector state or be generated by a
            // direct caller.
            if !config.on_task_assigned || worker == supervisor_name {
                return None;
            }

            let text = format!(
                "You have been assigned a new task:\n\
                 Task ID: {task_id}\n\
                 Title: {task_title}\n\n\
                 View full details: {worker_prefix}task action=show id={task_id}\n\
                 Start working: {worker_prefix}task action=start id={task_id}\n\
                 Successful task action=start is authoritative assignment acceptance; no prose ACK is required. A concise execution plan is optional.\n\
                 {test_policy}\n\
                 While working, post progress notes with {worker_prefix}task action=notes.\n\
                 If blocked, set status=blocked and send {worker_prefix}coordination action=message target=supervisor blocker=true summary=\"...\" message=\"...\" with the blocker. For merge requests, use merge_request=true. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn.",
                test_policy = crate::task_assignment::WORKER_ASSIGNMENT_TEST_POLICY,
            );

            Some(Prompt {
                merge_ready: false, merge_alert: None,
                target: worker.clone(),
                text: with_response_instructions(&text, supervisor_name, worker_cli),
                retract_worker: None,
                retract_task: None,
                retract_epic: None,
                drop_if_worker_assigned: None,
                // cas-ae6d (GH #100): the assignment wake-up is the one prompt
                // whose loss strands a worker — the detector announces a
                // (task, assignee) pair exactly once, so a swallowed PTY write
                // is permanent. Make it durable so a Codex/Grok worker whose
                // pane isn't ready still gets woken by the retrying queue lane.
                stall_nudge_task: None,
                durable_retry: true,
            })
        }

        DirectorEvent::TaskCompleted {
            task_id,
            task_title,
            worker,
        } => {
            // See TaskAssigned above. A supervisor closing their own gate is
            // not a worker completion and must not receive advice to assign
            // another task to themselves or close a still-active epic.
            if !config.on_task_completed || worker == supervisor_name {
                return None;
            }

            // cas-6aaf: check current task state before emitting guidance.
            //
            // `TaskCompleted` fires when a task disappears from `in_progress_tasks`,
            // which happens when it transitions to `Closed`. However, lease churn
            // can also cause a task to temporarily regress to `Open` (lease expired
            // → status reset to Open). We check the current snapshot to distinguish
            // the two cases and avoid emitting "please close" guidance for a task
            // the worker has already closed.
            //
            // cas-dbbe: deliberately re-check against `unfiltered_data`, not
            // `data`. `data` may be epic-scoped to whatever epic the director
            // currently tracks; a task belonging to a SECOND epic being worked
            // concurrently in the same session would be absent from `data`'s
            // ready/in_progress lists regardless of its true status, which
            // would make this safety net rubber-stamp a false "has closed"
            // instead of catching it.
            //
            // State resolution:
            //   - task absent from ready+in_progress → terminal or otherwise
            //     unavailable; actor-aware close notices come from lifecycle
            //   - task in ready_tasks as Open       → lease expired, still needs close
            //   - task in in_progress_tasks         → still being worked (edge case)
            let in_ready = unfiltered_data
                .ready_tasks
                .iter()
                .any(|t| t.id == *task_id && t.status == cas_types::TaskStatus::Open);
            let in_progress = unfiltered_data
                .in_progress_tasks
                .iter()
                .any(|t| t.id == *task_id);

            let text = if in_ready {
                // Task regressed to Open (lease expired) — worker needs to close it.
                format!(
                    "Worker {worker} was working on task {task_id} ({task_title}) but \
                     it is now Open (lease may have expired).\n\n\
                     Next steps:\n\
                     - Ask the worker to close: {worker_prefix}task action=close id={task_id}\n\
                     - If they have uncommitted work, they should commit first, then close\n\
                     - If close triggers verification, the worker handles it (not you)\n\n\
                     Remember: workers close their own tasks, supervisors close epics."
                )
            } else if in_progress {
                // Still in progress — stale event, nothing to do.
                return None;
            } else {
                // GH #1124: disappearance from active sets carries the old
                // assignee, not the closing actor (and may be cancellation).
                // Actual closes already use the durable lifecycle relay, which
                // records the authenticated actor and suppresses supervisor
                // self-echoes. Do not add a second, falsely attributed notice
                // or recommend assigning work to a possibly shut-down assignee.
                return None;
            };

            Some(Prompt {
                merge_ready: false, merge_alert: None,
                target: supervisor_name.to_string(),
                text: with_response_instructions(&text, worker, supervisor_cli),
                retract_worker: None,
                retract_task: None,
                retract_epic: None,
                drop_if_worker_assigned: None,
                stall_nudge_task: None,
                durable_retry: false,
            })
        }

        // Blocked tasks belong to the durable task_blocked episode. The
        // lifecycle outbox owns its first alert and bounded deadline escalation.
        DirectorEvent::TaskBlocked { .. } => None,

        DirectorEvent::WorkerIdle {
            worker,
            active_task,
        } => {
            if !config.on_worker_idle {
                return None;
            }

            // Guard (cas-c790): supervisor / team-lead is never an idle worker.
            // The event detector filters this at the source (is_worker_agent_name),
            // but defense-in-depth here catches any path that bypasses the upstream
            // gate (e.g. supervisor name in worker_names on resume/reconnect — the
            // recurrence described in cas-c790 / cas-b67d).
            if worker == supervisor_name {
                return None;
            }

            // Defense-in-depth for stale queued events: only emit an idle nudge
            // when the current authoritative snapshot still contains this worker.
            // If the worker was shut down, crashed, or belonged to another session,
            // a stale WorkerIdle event must not tell the supervisor to assign into
            // the void.
            // Liveness gate only — the assignee interpolation below uses the
            // display name (`worker`), not this session ID. `task mine` matches
            // on display name, and `task update assignee=<session-id>` gets
            // silently normalized back to the display name (update.rs:176-186,
            // cas-dbbb). Advertising the session id here just adds a spurious
            // normalization warning on every assignment.
            let Some(_worker_session_id) = live_worker_session_id(data, worker) else {
                return None;
            };

            // Guard (cas-889d / cas-dbbb): suppress idle nudge if the worker already
            // has an active in_progress task OR an assigned-but-not-yet-started Open
            // task in the current snapshot. Checking in_progress_tasks alone misses
            // the window between `task.update assignee=<name>` (status stays Open)
            // and the worker calling `task start` (status becomes InProgress) — the
            // director would incorrectly re-fire WorkerIdle during that gap.
            //
            // Blocked tasks are EXCLUDED: `ready_tasks` contains both Open and Blocked
            // tasks, but a worker with only a Blocked task is genuinely stalled and may
            // still need an idle nudge. Including Blocked tasks here would suppress
            // WorkerIdle indefinitely for stalled workers.
            //
            // Checking by both display-name assignee (canonical DB path) and session-ID
            // assignee (legacy assignment path via agent_id_to_name) makes this robust
            // to either convention.
            //
            // cas-ae6d (GH #100): checked against `unfiltered_data` — the
            // delivery-time read — so an assignment outside the tracked epic
            // still counts as busy. Defense-in-depth only: the primary guard is
            // `revalidate_event_for_delivery_with_context`, which applies the
            // same predicate to the same snapshot before this function is
            // called. This arm is what remains reachable when the event carried
            // an `active_task` whose lease has since expired.
            let worker_is_busy = unfiltered_data
                .in_progress_tasks
                .iter()
                .chain(
                    unfiltered_data
                        .ready_tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Open),
                )
                .any(|t| {
                    t.assignee.as_deref() == Some(worker.as_str())
                        || unfiltered_data
                            .agent_id_to_name
                            .iter()
                            .any(|(id, name)| name == worker && t.assignee.as_deref() == Some(id))
                });
            if worker_is_busy && active_task.is_none() {
                return None;
            }

            if let Some(task) = active_task {
                if task.task_status == TaskStatus::Blocked {
                    return None;
                }
                let text = if is_merge_required_idle(task) {
                    merge_required_idle_prompt_text(
                        worker,
                        task,
                        unfiltered_data,
                        supervisor_prefix,
                        merge_alert_evidence,
                    )
                } else {
                    let rejection = task
                        .close_rejected_reason
                        .as_deref()
                        .map(|reason| format!(", close rejected ({reason})"))
                        .unwrap_or_default();
                    format!(
                        "Worker {worker} is idle while task {} ({}) is still {}{}.\n\
                         This is a worker-lifecycle idle signal, not a task completion.\n\
                         Check live state: `{supervisor_prefix}task action=show id={}`\n\
                         If close was rejected, resolve the rejection before acting on the task as closed.\n\
                         Next action: message {worker} with its next step, or reassign {}.",
                        task.task_id, task.task_title, task.task_status, rejection, task.task_id, task.task_id
                    )
                };

                // cas-e48f: MERGE REQUIRED alerts are tagged with
                // `retract_task` (this task's own live merge state), NOT
                // `retract_worker` (the named worker's assignment state) —
                // the two can diverge in both directions (see `Prompt::
                // retract_task` doc). The plain informational close-rejected
                // wording (the `else` branch above, e.g. Blocked parks) is
                // still genuinely about worker idleness, so it keeps
                // `retract_worker`.
                let (retract_worker, retract_task) = if is_merge_required_idle(task) {
                    (None, Some(task.task_id.clone()))
                } else {
                    (Some(worker.clone()), None)
                };

                return Some(Prompt {
                    merge_ready: false, merge_alert: None,
                    target: supervisor_name.to_string(),
                    text: with_response_instructions(&text, worker, supervisor_cli),
                    retract_worker,
                    retract_task,
                    retract_epic: None,
                    drop_if_worker_assigned: None,
                    stall_nudge_task: None,
                    durable_retry: false,
                });
            }

            // Count only truly-dispatchable tasks (Open + unassigned). See
            // `dispatchable_ready_count` for why `ready_tasks.len()` is wrong.
            //
            // cas-ae6d (GH #100): deliberately still `data`, NOT
            // `unfiltered_data`. The epic/session scoping is load-bearing here:
            // `unfiltered_data` is the whole task DB, so counting from it makes
            // every backlog task in the store — other epics, abandoned earlier
            // sessions — read as dispatchable work for THIS worker, and the
            // stand-down branch below becomes unreachable in any repo with a
            // backlog. `data` is reloaded on this same tick whenever the DB
            // changed (`refresh_data`), and `snapshot_at` below names exactly
            // when that read happened.
            let ready_count = dispatchable_ready_count(data, gated_task_ids);
            let idle_summary = if data
                .agents
                .iter()
                .find(|agent| agent.name == *worker)
                .is_some_and(|agent| agent.latest_activity.is_some())
            {
                format!("Worker {worker} finished its task and is now free with no assigned tasks.")
            } else {
                format!(
                    "Worker {worker} has not started a task yet and is idle with no assigned tasks."
                )
            };

            let text = if ready_count > 0 {
                // D-3 (cas-405f): do NOT embed the snapshot count here.
                //
                // `ready_count` comes from the director's epic-filtered snapshot
                // (app::filter_director_agents_to_current_session), which tracks
                // only tasks visible to the current epic scope. The live global
                // `task action=ready` often shows more — confirmed mismatches of
                // "said 1, actual 10" and "said 14, actual 25" were traced to this
                // gap. Advertising a stale number causes the supervisor to
                // under-assign or over-assign, so we remove the specific count and
                // direct them to the live command instead.
                //
                format!(
                    "{idle_summary}\n\
                     Ready tasks exist — check live: `{supervisor_prefix}task action=ready`\n\
                     Assign work: {supervisor_prefix}task action=update id=<task-id> assignee={worker}"
                )
            } else {
                // Do NOT suggest "closing the epic" here — the task snapshot may
                // be stale (cas-b67d D-3): the director refresh window is 2s, and
                // recently-created tasks may not yet be visible. Obeying "close the
                // epic" advice from a stale snapshot would orphan live open work.
                // Direct the supervisor to verify with a live query instead.
                format!(
                    "{idle_summary}\n\
                     No dispatchable tasks in current snapshot ({}) — verify with \
                     `{supervisor_prefix}task action=ready` before acting.\n\
                     If genuinely idle, assign new work or stand down this worker.",
                    snapshot_stamp(snapshot_at)
                )
            };

            Some(Prompt {
                merge_ready: false, merge_alert: None,
                target: supervisor_name.to_string(),
                text: with_response_instructions(&text, worker, supervisor_cli),
                retract_worker: Some(worker.clone()),
                retract_task: None,
                retract_epic: None,
                drop_if_worker_assigned: Some(worker.clone()),
                stall_nudge_task: None,
                durable_retry: false,
            })
        }

        DirectorEvent::WorkerStalled {
            worker,
            task_id,
            elapsed_secs,
            escalate,
        } => {
            if !config.on_worker_stalled {
                return None;
            }

            // Guard (cas-c790 pattern): supervisor is never a "worker" for
            // this purpose; and only nudge/escalate for a worker that's
            // still in the live snapshot (stale queued event otherwise).
            if worker == supervisor_name || live_worker_session_id(data, worker).is_none() {
                return None;
            }

            let elapsed_mins = elapsed_secs / 60;
            let assigned_but_unstarted = data.ready_tasks.iter().any(|task| {
                task.id == *task_id
                    && task.status == TaskStatus::Open
                    && task_assigned_to_worker(data, task, worker)
            });

            if assigned_but_unstarted {
                let text = format!(
                    "Worker {worker} has remained assigned-but-unstarted and inactive on task \
                     {task_id} for about {elapsed_mins}m — the worker is alive, but there is no \
                     recent transcript or task activity.\n\n\
                     Check the worker pane and delivery state, then either ask the worker to run \
                     `{worker_prefix}task action=start id={task_id}` or recover the worker if it \
                     is wedged. The normal just-assigned grace window has already elapsed."
                );

                return Some(Prompt {
                    merge_ready: false, merge_alert: None,
                    target: supervisor_name.to_string(),
                    text: with_response_instructions(&text, worker, supervisor_cli),
                    retract_worker: None,
                    retract_task: None,
                    retract_epic: None,
                    drop_if_worker_assigned: None,
                    stall_nudge_task: None,
                    durable_retry: false,
                });
            }

            if !escalate {
                // First detection: auto-nudge the worker directly — a
                // single re-poke often unsticks a stalled agent (cas-9829).
                let text = format!(
                    "You have gone quiet on task {task_id} for about {elapsed_mins}m \
                     (heartbeat is fine, but no tool calls/file edits/commits observed).\n\n\
                     If you are still working, post a progress note now: \
                     {worker_prefix}task action=notes id={task_id} notes=\"...\" note_type=progress\n\
                     If you are blocked, report it: \
                     {worker_prefix}task action=notes id={task_id} notes=\"...\" note_type=blocker\n\
                     If you are done, close the task: {worker_prefix}task action=close id={task_id}"
                );

                Some(Prompt {
                    merge_ready: false, merge_alert: None,
                    target: worker.clone(),
                    text: with_response_instructions(&text, supervisor_name, worker_cli),
                    retract_worker: None,
                    retract_task: None,
                    retract_epic: None,
                    drop_if_worker_assigned: None,
                    stall_nudge_task: Some(task_id.clone()),
                    durable_retry: true,
                })
            } else {
                // Still stalled after the nudge — escalate to the supervisor.
                //
                // cas-728b: the old advice ("consider shutdown + respawn
                // (safe if the worktree is clean)") pointed at the exact
                // anti-pattern that destroyed in-flight work before
                // (silent-owl-56, 2026-04-23): a clean worktree mid-task
                // means un-persisted work + full in-flight context loss, not
                // "safe". Point at the actual triage triad instead —
                // `is-wedged` classifies before anyone kills anything.
                // cas-73b89: a worker with nothing pending to wake it will
                // not resume on its own; say so, so a message is the obvious fix.
                let pending_wake = data.agents.iter().any(|agent| {
                    agent.name == *worker
                        && events::worker_has_pending_wake(data, agent)
                });
                let cause = if pending_wake {
                    "an auto-nudge did not unstick it"
                } else {
                    "no reminder or message is pending to wake it, so it will not resume on \
                     its own. If it is waiting, message it to continue"
                };
                let text = format!(
                    "Worker {worker} has been stalled on task {task_id} for about \
                     {elapsed_mins}m — alive heartbeat, no activity, and {cause}.\n\n\
                     Triage before acting:\n\
                     1. `cas factory is-wedged {worker}` — classifies Alive / Wedged / \
                     Starved / Dead from PID + transcript evidence.\n\
                     2. `cas factory debug {worker}` — tail the transcript to see the \
                     last in-flight tool call.\n\
                     3. Only `cas factory kill {worker}` if is-wedged reports Wedged or \
                     Dead — a clean worktree does NOT mean safe to kill: it means \
                     un-persisted work and full in-flight context loss if the worker \
                     was still genuinely working."
                );

                Some(Prompt {
                    merge_ready: false, merge_alert: None,
                    target: supervisor_name.to_string(),
                    text: with_response_instructions(&text, worker, supervisor_cli),
                    retract_worker: None,
                    retract_task: None,
                    retract_epic: None,
                    drop_if_worker_assigned: None,
                    stall_nudge_task: None,
                    durable_retry: false,
                })
            }
        }

        DirectorEvent::AgentRegistered {
            agent_id,
            agent_name,
        } => {
            if !config.on_worker_ready {
                return None;
            }

            // Don't notify about supervisor registering
            if agent_name == supervisor_name {
                return None;
            }

            // Guard (cas-889d / cas-dbbb): suppress registration nudge if the
            // newly-registered worker already has an active in_progress task OR an
            // assigned-but-not-yet-started Open task (reconnect after session restart,
            // or assignment during the registration window). Check both ID-keyed and
            // name-keyed assignees for the same reason as WorkerIdle above.
            //
            // Blocked tasks are EXCLUDED (see WorkerIdle guard comment above).
            let worker_already_busy = data
                .in_progress_tasks
                .iter()
                .chain(
                    data.ready_tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Open),
                )
                .any(|t| {
                    t.assignee.as_deref() == Some(agent_id.as_str())
                        || t.assignee.as_deref() == Some(agent_name.as_str())
                });
            if worker_already_busy {
                return None;
            }

            // cas-ae6d: same scoping rule as WorkerIdle above — session/epic
            // scope is load-bearing for dispatch advice; the notice is stamped
            // with when that snapshot was read instead.
            let ready_count = dispatchable_ready_count(data, gated_task_ids);
            let text = if ready_count > 0 {
                format!(
                    "Worker {agent_name} has registered and is awaiting its first task.\n\
                     Ready tasks exist — check live: `{supervisor_prefix}task action=ready`\n\
                     Assign work: {supervisor_prefix}task action=update id=<task-id> assignee={agent_name}"
                )
            } else {
                format!(
                    "Worker {agent_name} has registered and is awaiting its first task.\n\
                     No dispatchable tasks in current snapshot ({}) — verify with \
                     `{supervisor_prefix}task action=ready` before acting.",
                    snapshot_stamp(snapshot_at)
                )
            };

            Some(Prompt {
                merge_ready: false, merge_alert: None,
                target: supervisor_name.to_string(),
                text: with_response_instructions(&text, agent_name, supervisor_cli),
                retract_worker: Some(agent_name.clone()),
                retract_task: None,
                retract_epic: None,
                drop_if_worker_assigned: Some(agent_name.clone()),
                stall_nudge_task: None,
                durable_retry: false,
            })
        }

        DirectorEvent::EpicStarted { .. } => {
            // No prompt needed - supervisor already knows since they started the epic
            None
        }

        DirectorEvent::EpicCompleted { .. } => {
            // No prompt needed - supervisor already knows since they orchestrated the epic
            // completion (closed tasks, merged branches, shut down workers)
            None
        }

        DirectorEvent::EpicAllSubtasksClosed {
            epic_id,
            epic_title,
        } => {
            if !config.on_epic_completed {
                return None;
            }

            // Direct callers (and a queued event that crossed a state change)
            // bypass the normal revalidation wrapper. Refuse to render an
            // all-subtasks-closed template unless the snapshot still proves
            // that claim; in particular an AwaitingMerge child is neither
            // terminal nor merged and makes closing the epic false advice.
            if !epic_completion_is_current(unfiltered_data, epic_id) {
                return None;
            }

            // cas-9fff: stamp ownership in the payload. Hard suppress only when
            // epic_verification_owner is an explicit other agent — full
            // session-affinity / focus routing lives in
            // `revalidate_event_for_delivery_with_focus` (which has focus
            // context). generate_prompt may be called without focus, so it
            // must not re-suppress session-affinity deliveries that already
            // passed revalidation.
            let factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
            let ctx = epic_completion_context(unfiltered_data, epic_id, supervisor_name, None);
            if let Some(ref owner) = ctx.owner {
                let self_ids: Vec<&str> = std::iter::once(supervisor_name)
                    .chain(ctx.supervisor_id.as_deref())
                    .collect();
                if !self_ids.iter().any(|id| *id == owner.as_str()) {
                    tracing::info!(
                        target: "cas::coordination",
                        epic_id = %epic_id,
                        supervisor = %supervisor_name,
                        owner = %owner,
                        "generate_prompt suppressed EpicAllSubtasksClosed for non-owner"
                    );
                    return None;
                }
            }
            let route = route_epic_completion(
                supervisor_name,
                ctx.supervisor_id.as_deref(),
                factory_session.as_deref(),
                ctx.owner.as_deref(),
                // Prefer delivering a stamped prompt once revalidation (or a
                // direct test) admitted the event — force affinity so we get
                // a Deliver route for stamping rather than Suppress.
                true,
                true,
                ctx.owner_live_in_this_session,
                false,
                ctx.epic_present,
            );
            let (owner_label, source, owner_session) = match route {
                EpicCompletionRoute::Suppress { .. } => {
                    // Should be unreachable given the force-affinity flags
                    // above; keep a safe unresolved stamp if it happens.
                    (
                        supervisor_name.to_string(),
                        EpicCompletionOwnershipSource::Unresolved,
                        factory_session.clone(),
                    )
                }
                EpicCompletionRoute::Deliver {
                    owner,
                    source,
                    owner_session,
                } => (owner, source, owner_session),
            };

            let source_label = match source {
                EpicCompletionOwnershipSource::VerificationOwner => "epic_verification_owner",
                EpicCompletionOwnershipSource::SessionAffinity => "session_affinity",
                EpicCompletionOwnershipSource::UnreachableOwnerFallback => {
                    "unreachable_owner_fallback"
                }
                EpicCompletionOwnershipSource::Unresolved => "unresolved",
            };
            let session_label = owner_session
                .as_deref()
                .or(factory_session.as_deref())
                .unwrap_or("(unknown session)");

            let ownership_banner = match source {
                EpicCompletionOwnershipSource::UnreachableOwnerFallback => {
                    format!(
                        "OWNERSHIP: owner={owner_label} (UNREACHABLE — fallback delivery) \
                         session={session_label} source={source_label}\n\
                         Do NOT close this epic or shutdown_workers unless you confirm you own it.\n\n"
                    )
                }
                EpicCompletionOwnershipSource::Unresolved => {
                    format!(
                        "OWNERSHIP: owner={owner_label} session={session_label} source={source_label}\n\
                         Owner could not be verified — decline if this is not your epic.\n\n"
                    )
                }
                _ => {
                    format!(
                        "OWNERSHIP: owner={owner_label} session={session_label} source={source_label}\n\n"
                    )
                }
            };

            let text = format!(
                "{ownership_banner}\
                 All subtasks of epic '{epic_title}' ({epic_id}) are now closed.\n\n\
                 Next steps:\n\
                 - Verify the integrated result\n\
                 - Close the epic: {supervisor_prefix}task action=close id={epic_id} reason=\"All subtasks complete\"\n\
                 - Shut down idle workers if no more work"
            );

            Some(Prompt {
                merge_ready: false, merge_alert: None,
                target: supervisor_name.to_string(),
                text,
                retract_worker: None,
                retract_task: None,
                retract_epic: Some(epic_id.clone()),
                drop_if_worker_assigned: None,
                stall_nudge_task: None,
                durable_retry: false,
            })
        }
    }
}
