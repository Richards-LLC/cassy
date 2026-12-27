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
                 If blocked, set status=blocked and send {worker_prefix}coordination action=message target=supervisor blocker=true summary=\"...\" message=\"...\" with the blocker. For merge requests, use merge_request=true. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn. Use kind=ask for a supervisor-only step; a kind=status with need: none also waits.",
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

            if worker == supervisor_name {
                return None;
            }

            let Some(_worker_session_id) = live_worker_session_id(data, worker) else {
                return None;
            };

            // Blocked tasks are EXCLUDED: `ready_tasks` contains both Open and Blocked
            // tasks, but a worker with only a Blocked task is genuinely stalled and may
            // still need an idle nudge. Including Blocked tasks here would suppress
            // WorkerIdle indefinitely for stalled workers.
            //
            // Checking by both display-name assignee (canonical DB path) and session-ID
            // assignee (legacy assignment path via agent_id_to_name) makes this robust
            // to either convention.
            let worker_is_busy = unfiltered_data
                .in_progress_tasks
                .iter()
                .chain(
                    unfiltered_data
                        .ready_tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Open),
                )
                .any(|t| task_assigned_to_worker(unfiltered_data, t, worker));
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
                // `ready_count` comes from the director's epic-filtered snapshot
                // (app::filter_director_agents_to_current_session), which tracks
                // only tasks visible to the current epic scope. The live global
                // `task action=ready` often shows more — confirmed mismatches of
                // "said 1, actual 10" and "said 14, actual 25" were traced to this
                // gap. Advertising a stale number causes the supervisor to
                // under-assign or over-assign, so we remove the specific count and
                // direct them to the live command instead.
                format!(
                    "{idle_summary}\n\
                     Ready tasks exist — check live: `{supervisor_prefix}task action=ready`\n\
                     Assign work: {supervisor_prefix}task action=update id=<task-id> assignee={worker}"
                )
            } else {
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

            // Blocked tasks are EXCLUDED (see WorkerIdle guard comment above).
            let worker_already_busy = data
                .in_progress_tasks
                .iter()
                .chain(
                    data.ready_tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Open),
                )
                .any(|t| cas_types::task_assignee_matches(t.assignee.as_deref(), agent_id, agent_name));
            if worker_already_busy {
                return None;
            }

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
