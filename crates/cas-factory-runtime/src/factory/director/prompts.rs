//! Auto-prompting system for the Director
//!
//! Generates prompts based on detected Cassy state changes and injects them
//! into the appropriate agent's terminal.

use std::collections::HashSet;
use std::path::Path;

use cas_mux::SupervisorCli;
use cas_types::TaskStatus;

use super::integration::{self, Liveness, Observation};
use crate::factory::director::data::{DirectorData, TaskSummary};
use crate::factory::director::events::DirectorEvent;

pub mod merge_alerts;
mod templates;

use merge_alerts::is_merge_required_idle;
pub use merge_alerts::{
    fresh_merge_alert_tip_evidence, merge_pipeline_action_guidance, pr_publication_guidance,
    refresh_ci_merge_signal, resolve_merge_target_for_task, target_is_protected_default,
};
pub use merge_alerts::{
    MergeAlertEvidence, MergeAlertFreshness, check_merge_alert_freshness,
    check_merge_alert_freshness_for_task,
};
#[cfg(any(test, feature = "test-support"))]
pub use templates::generate_prompt;
pub use templates::generate_prompt_at;

/// Task ids that are Open but have at least one unmet `Blocks` dependency (a
/// blocker task whose status isn't Closed). Mirrors the exact semantics of
/// `TaskStore::list_ready()`'s SQL predicate (`crates/cas-store`), which
/// `DirectorData.ready_tasks` does NOT apply — that bucket only splits on
/// `task.status` (see `crates/cas-factory/src/director.rs`), so a
/// discussion-gated/dependency-blocked task can otherwise leak into
/// `dispatchable_ready_count` and get surfaced as "ready tasks exist —
/// assign" even though the live `task action=ready` query would correctly
/// exclude it (cas-09d0 bug report point 3).
///
/// `non_closed_task_ids` should be every task id NOT in a Closed state —
/// derivable from `ready_tasks ∪ in_progress_tasks ∪ epic_tasks`, since
/// together those three buckets exhaustively cover every non-closed
/// `TaskStatus` (see the bucketing switch in `director.rs::load_with_stores`).
/// A blocker id absent from that set is therefore closed (or no longer
/// exists), matching `list_ready()`'s `blocker.status != 'closed'` check.
pub fn compute_gated_task_ids(
    non_closed_task_ids: &HashSet<&str>,
    blocks_deps: &[cas_types::Dependency],
) -> HashSet<String> {
    blocks_deps
        .iter()
        .filter(|d| d.dep_type == cas_types::DependencyType::Blocks)
        .filter(|d| non_closed_task_ids.contains(d.to_id.as_str()))
        .map(|d| d.from_id.clone())
        .collect()
}

/// Count tasks that are actually dispatchable to an idle worker.
///
/// `DirectorData::ready_tasks` conflates `Open` and `Blocked` (see
/// `crates/cas-factory/src/director.rs`). Blocked tasks cannot be started, and
/// Closed tasks never appear in `ready_tasks` at all, but this count decides
/// whether the `WorkerIdle` / `AgentRegistered` prompts should offer an assign
/// command. Count only `Open`, unassigned, and not dependency-gated (cas-09d0)
/// tasks. See cas-177f.
fn dispatchable_ready_count(data: &DirectorData, gated_task_ids: &HashSet<String>) -> usize {
    data.ready_tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Open
                && t.assignee.is_none()
                && !gated_task_ids.contains(&t.id)
                && !data.start_gated_task_ids.contains(&t.id)
        })
        .count()
}

/// Render the instant a delivery-time snapshot was read, for notices that
/// report an absence ("no dispatchable tasks") — the one claim whose truth
/// decays (cas-ae6d, GH #100). Second-resolution UTC keeps it readable and
/// directly comparable to `task action=ready` output timestamps.
pub fn snapshot_stamp(snapshot_at: chrono::DateTime<chrono::Utc>) -> String {
    format!("snapshot {}", snapshot_at.format("%Y-%m-%d %H:%M:%SZ"))
}

fn live_worker_session_id(data: &DirectorData, worker_name: &str) -> Option<String> {
    data.agents
        .iter()
        .find(|agent| agent.name == worker_name)
        .map(|agent| agent.id.clone())
        .or_else(|| {
            data.agent_id_to_name
                .iter()
                .find_map(|(id, name)| (name == worker_name).then(|| id.clone()))
        })
}

pub fn task_assigned_to_worker(data: &DirectorData, task: &TaskSummary, worker: &str) -> bool {
    assignee_is_worker(data, task.assignee.as_deref(), worker)
}

/// Whether a stored assignee means this session's worker, by name or by id.
pub(crate) fn assignee_is_worker(data: &DirectorData, assignee: Option<&str>, worker: &str) -> bool {
    cas_types::task_assignee_matches(assignee, "", worker)
        || data
            .agent_id_to_name
            .iter()
            .any(|(id, name)| name == worker && cas_types::task_assignee_matches(assignee, id, ""))
}

/// cas-ed6c: `pub` re-export of the same lease-independent
/// assignment predicate the `WorkerIdle` delivery-time revalidation arm
/// already uses (`revalidate_event_for_delivery_with_context`), so the
/// inbox-retraction sweep (`TeamsManager::prune_stale_idle_alerts`, wired
/// in `lifecycle.rs`) can never disagree with it about what "this worker
/// is no longer idle" means. Checks the task store's InProgress +
/// open-Ready assignee fields directly — independent of the lease table,
/// which cas-d165 already established goes blind mid-task (leases expire
/// ~30 min in; a worker can hold a genuine assignment with no active
/// lease at all).
pub fn worker_now_has_real_assignment(data: &DirectorData, worker: &str) -> bool {
    worker_has_open_or_in_progress_assignment(data, worker)
}

/// Whether an `EpicAllSubtasksClosed` occurrence is still actionable.
///
/// Only positive, authoritative evidence makes an occurrence stale: the epic
/// is now Closed, or a non-closed subtask is present again. A missing epic is
/// unverifiable rather than stale, so it deliberately returns `true`. This
/// fail-open direction keeps transient/incomplete snapshots from suppressing
/// or retracting a legitimate supervisor notification.
pub fn epic_completion_is_current(data: &DirectorData, epic_id: &str) -> bool {
    let Some(epic) = data.epic_tasks.iter().find(|epic| epic.id == epic_id) else {
        return true;
    };
    if matches!(epic.status, TaskStatus::Closed | TaskStatus::Cancelled) {
        return false;
    }

    !data
        .ready_tasks
        .iter()
        .chain(data.in_progress_tasks.iter())
        .any(|task| {
            task.epic.as_deref() == Some(epic_id)
                && !matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
        })
}

fn worker_has_open_or_in_progress_assignment(data: &DirectorData, worker: &str) -> bool {
    data.in_progress_tasks
        .iter()
        .chain(
            data.ready_tasks
                .iter()
                .filter(|task| task.status == TaskStatus::Open),
        )
        .any(|task| task_assigned_to_worker(data, task, worker))
}

/// How epic-completion ownership was resolved (cas-9fff).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpicCompletionOwnershipSource {
    /// `Task.epic_verification_owner` matched this supervisor.
    VerificationOwner,
    /// Inferred: this session's agents worked the epic (assignees) or the
    /// session is focused on it.
    SessionAffinity,
    /// Owner is known but not live here; deliver only as an explicit
    /// last-resort fallback (never silent).
    UnreachableOwnerFallback,
    /// No ownership signal at all — legacy single-session path.
    Unresolved,
}

/// Routing decision for `EpicAllSubtasksClosed` prompts (cas-9fff).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpicCompletionRoute {
    /// Deliver to this session's supervisor.
    Deliver {
        owner: String,
        source: EpicCompletionOwnershipSource,
        owner_session: Option<String>,
    },
    /// Suppress — another supervisor owns this epic.
    Suppress { reason: &'static str },
}

/// Decide whether this factory session's supervisor should receive an
/// epic-completion notification.
///
/// Preference order (per cas-9fff design):
/// 1. `epic_verification_owner` (exact agent id or display name)
/// 2. Session affinity (subtask assignees visible as agents in this session,
///    or `focused_epic_id` matches)
/// 3. Unreachable-owner fallback only when explicitly requested by the caller
///    (`allow_unreachable_fallback`) and this session has affinity
/// 4. Epic present but no affinity → suppress (foreign concurrent session)
/// 5. Epic absent from snapshot → deliver unresolved (legacy/tests)
///
/// Concurrent supervisors: a non-owning session always gets `Suppress`.
// gate-audit[allow_unreachable_fallback]: selector Chooses a local notification fallback for unreachable routing; task/release gates remain enforced.
pub fn route_epic_completion(
    supervisor_name: &str,
    supervisor_id: Option<&str>,
    factory_session: Option<&str>,
    epic_verification_owner: Option<&str>,
    focused_on_epic: bool,
    session_has_epic_workers: bool,
    owner_live_in_this_session: bool,
    allow_unreachable_fallback: bool,
    epic_present_in_snapshot: bool,
) -> EpicCompletionRoute {
    let self_ids: Vec<&str> = std::iter::once(supervisor_name)
        .chain(supervisor_id)
        .collect();

    if let Some(owner) = epic_verification_owner
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let is_owner = self_ids.iter().any(|id| *id == owner);
        if is_owner {
            return EpicCompletionRoute::Deliver {
                owner: owner.to_string(),
                source: EpicCompletionOwnershipSource::VerificationOwner,
                owner_session: factory_session.map(str::to_string),
            };
        }
        // Owner is someone else. Only fall back if they are unreachable *and*
        // this session has affinity (worked the epic / focused it).
        if !owner_live_in_this_session
            && allow_unreachable_fallback
            && (session_has_epic_workers || focused_on_epic)
        {
            return EpicCompletionRoute::Deliver {
                owner: owner.to_string(),
                source: EpicCompletionOwnershipSource::UnreachableOwnerFallback,
                owner_session: None,
            };
        }
        return EpicCompletionRoute::Suppress {
            reason: "epic_verification_owner is a different supervisor",
        };
    }

    // No explicit owner — infer from this session's affinity.
    if session_has_epic_workers || focused_on_epic {
        return EpicCompletionRoute::Deliver {
            owner: supervisor_name.to_string(),
            source: EpicCompletionOwnershipSource::SessionAffinity,
            owner_session: factory_session.map(str::to_string),
        };
    }

    // Epic is visible but this session has no claim — concurrent foreign epic.
    if epic_present_in_snapshot {
        return EpicCompletionRoute::Suppress {
            reason: "no ownership affinity for epic in this session",
        };
    }

    // Epic not in snapshot (unit tests / degraded load): deliver with explicit
    // unresolved stamp so the recipient can still self-filter.
    EpicCompletionRoute::Deliver {
        owner: supervisor_name.to_string(),
        source: EpicCompletionOwnershipSource::Unresolved,
        owner_session: factory_session.map(str::to_string),
    }
}

/// Ownership inputs for an epic from a director snapshot.
#[derive(Debug, Clone)]
pub struct EpicCompletionContext {
    pub owner: Option<String>,
    pub session_has_epic_workers: bool,
    pub focused_on_epic: bool,
    pub supervisor_id: Option<String>,
    pub owner_live_in_this_session: bool,
    pub epic_present: bool,
}

/// Collect ownership inputs for an epic from a director snapshot.
pub fn epic_completion_context(
    data: &DirectorData,
    epic_id: &str,
    supervisor_name: &str,
    focused_epic_id: Option<&str>,
) -> EpicCompletionContext {
    let epic = data.epic_tasks.iter().find(|e| e.id == epic_id);
    let owner = epic
        .and_then(|e| e.epic_verification_owner.clone())
        .or_else(|| epic.and_then(|e| e.assignee.clone()));

    let session_agent_keys: HashSet<&str> = data
        .agents
        .iter()
        .flat_map(|a| [a.id.as_str(), a.name.as_str()])
        .chain(
            data.agent_id_to_name
                .iter()
                .flat_map(|(id, name)| [id.as_str(), name.as_str()]),
        )
        .chain(std::iter::once(supervisor_name))
        .collect();

    let session_has_epic_workers = data
        .ready_tasks
        .iter()
        .chain(data.in_progress_tasks.iter())
        .filter(|t| t.epic.as_deref() == Some(epic_id))
        .any(|t| session_agent_keys.iter().any(|key| cas_types::task_assignee_matches(t.assignee.as_deref(), key, "")));

    let owner_live_in_this_session = owner
        .as_deref()
        .is_some_and(|o| session_agent_keys.iter().any(|key| cas_types::task_assignee_matches(Some(o), key, "")));

    let supervisor_id = data
        .agents
        .iter()
        .find(|a| a.name == supervisor_name)
        .map(|a| a.id.clone())
        .or_else(|| {
            data.agent_id_to_name
                .iter()
                .find_map(|(id, name)| (name == supervisor_name).then(|| id.clone()))
        });

    EpicCompletionContext {
        owner,
        session_has_epic_workers,
        focused_on_epic: focused_epic_id == Some(epic_id),
        supervisor_id,
        owner_live_in_this_session,
        epic_present: epic.is_some(),
    }
}

/// Revalidate an event with the session's focused epic so session-affinity
/// routing for epic completion can use it (cas-9fff).
pub fn revalidate_event_for_delivery_with_focus(
    event: &DirectorEvent,
    unfiltered_data: &DirectorData,
    supervisor_name: &str,
    focused_epic_id: Option<&str>,
) -> Option<DirectorEvent> {
    revalidate_event_for_delivery_with_context(
        event,
        unfiltered_data,
        supervisor_name,
        focused_epic_id,
        None,
    )
}

/// Delivery-time revalidation with the detector's idle-transition timestamp.
/// A supervisor message that arrived after event detection must win the race,
/// even if transport already marked the queue row processed.
pub fn revalidate_event_for_delivery_with_context(
    event: &DirectorEvent,
    unfiltered_data: &DirectorData,
    supervisor_name: &str,
    focused_epic_id: Option<&str>,
    idle_since: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<DirectorEvent> {
    match event {
        DirectorEvent::EpicAllSubtasksClosed { epic_id, .. } => {
            if !epic_completion_is_current(unfiltered_data, epic_id) {
                tracing::info!(
                    target: "cas::coordination",
                    epic_id = %epic_id,
                    "suppressing stale EpicAllSubtasksClosed after authoritative state changed"
                );
                return None;
            }
            let factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
            let ctx =
                epic_completion_context(unfiltered_data, epic_id, supervisor_name, focused_epic_id);
            match route_epic_completion(
                supervisor_name,
                ctx.supervisor_id.as_deref(),
                factory_session.as_deref(),
                ctx.owner.as_deref(),
                ctx.focused_on_epic,
                ctx.session_has_epic_workers,
                ctx.owner_live_in_this_session,
                // Never auto-fallback at revalidation — wrong-session must
                // suppress; owner session (or explicit ops) owns recovery.
                false,
                ctx.epic_present,
            ) {
                EpicCompletionRoute::Deliver { .. } => Some(event.clone()),
                EpicCompletionRoute::Suppress { reason } => {
                    tracing::info!(
                        target: "cas::coordination",
                        epic_id = %epic_id,
                        supervisor = %supervisor_name,
                        reason,
                        "suppressing EpicAllSubtasksClosed for non-owning supervisor"
                    );
                    None
                }
            }
        }
        DirectorEvent::AgentRegistered {
            agent_id,
            agent_name,
        } => {
            let supervisor_already_contacted = unfiltered_data
                .agents
                .iter()
                .find(|agent| agent.name == *agent_name)
                .and_then(|agent| {
                    agent
                        .latest_supervisor_message_at
                        .map(|sent_at| sent_at >= agent.registered_at)
                })
                .unwrap_or(false);
            if supervisor_already_contacted {
                tracing::info!(
                    target: "cas::coordination",
                    worker = %agent_name,
                    "suppressing stale worker-ready nudge after supervisor contact"
                );
                return None;
            }
            if agent_name == supervisor_name
                || live_worker_session_id(unfiltered_data, agent_name).is_none()
                || worker_has_open_or_in_progress_assignment(unfiltered_data, agent_name)
            {
                None
            } else {
                Some(DirectorEvent::AgentRegistered {
                    agent_id: agent_id.clone(),
                    agent_name: agent_name.clone(),
                })
            }
        }
        DirectorEvent::WorkerIdle {
            worker,
            active_task: enqueued_active_task,
        } => {
            if worker == supervisor_name
                || live_worker_session_id(unfiltered_data, worker).is_none()
            {
                return None;
            }

            let mut active_task = unfiltered_data
                .agents
                .iter()
                .find(|agent| agent.name == *worker)
                .and_then(|agent| agent.active_lease.clone())
                .or_else(|| {
                    unfiltered_data.ready_tasks.iter()
                        .chain(unfiltered_data.in_progress_tasks.iter())
                        .find(|task| task.status == TaskStatus::Blocked
                            && task_assigned_to_worker(unfiltered_data, task, worker))
                        .map(|task| cas_factory::ActiveLeaseSummary {
                            task_id: task.id.clone(),
                            task_title: task.title.clone(),
                            task_status: task.status,
                            close_rejected_reason: None,
                        })
                });
            // GH #1731 §3: the worker's lease moved to a later assignment
            // after detection. The idle premise was about the earlier task and
            // cannot describe the new one; only a merge alert for a task that
            // is still parked stays, and it stays about that task.
            if let (Some(enqueued), Some(live)) = (enqueued_active_task.as_ref(), active_task.as_ref())
                && live.task_id != enqueued.task_id
            {
                let still_parked = is_merge_required_idle(enqueued)
                    && unfiltered_data.in_progress_tasks.iter().any(|task| {
                        task.id == enqueued.task_id && task.status == TaskStatus::AwaitingMerge
                    });
                if !still_parked {
                    return None;
                }
                active_task = Some(enqueued.clone());
            }

            let supervisor_already_contacted = idle_since
                .and_then(|idle_since| {
                    unfiltered_data
                        .agents
                        .iter()
                        .find(|agent| agent.name == *worker)
                        .and_then(|agent| agent.latest_supervisor_message_at)
                        .map(|sent_at| sent_at >= idle_since)
                })
                .unwrap_or(false);

            if enqueued_active_task.is_none()
                && worker_has_open_or_in_progress_assignment(unfiltered_data, worker)
            {
                return None;
            }
            if supervisor_already_contacted {
                tracing::info!(
                    target: "cas::coordination",
                    worker = %worker,
                    "suppressing stale WorkerIdle nudge after supervisor contact"
                );
                return None;
            }

            Some(DirectorEvent::WorkerIdle {
                worker: worker.clone(),
                active_task,
            })
        }
        DirectorEvent::WorkerStalled {
            worker,
            task_id,
            elapsed_secs,
            escalate,
        } => {
            if worker == supervisor_name
                || live_worker_session_id(unfiltered_data, worker).is_none()
            {
                return None;
            }

            let still_stalled_task = unfiltered_data
                .in_progress_tasks
                .iter()
                .chain(
                    unfiltered_data
                        .ready_tasks
                        .iter()
                        .filter(|task| task.status == TaskStatus::Open),
                )
                // cas-ef0a3: `in_progress_tasks` is a visibility bucket that
                // also contains AwaitingMerge.
                // Neither state is worker-actionable, so a stale stall event
                // must not survive a detect→park race and re-nudge the worker.
                .filter(|task| matches!(task.status, TaskStatus::Open | TaskStatus::InProgress))
                .any(|task| {
                    task.id == *task_id && task_assigned_to_worker(unfiltered_data, task, worker)
                });

            still_stalled_task.then(|| DirectorEvent::WorkerStalled {
                worker: worker.clone(),
                task_id: task_id.clone(),
                elapsed_secs: *elapsed_secs,
                escalate: *escalate,
            })
        }
        DirectorEvent::TaskBlocked {
            task_id,
            task_title,
            worker,
        } => unfiltered_data
            .ready_tasks
            .iter()
            .find(|task| task.id == *task_id)
            .filter(|task| task.status == TaskStatus::Blocked)
            .filter(|task| task_assigned_to_worker(unfiltered_data, task, worker))
            .map(|task| DirectorEvent::TaskBlocked {
                task_id: task.id.clone(),
                task_title: if task.title.is_empty() {
                    task_title.clone()
                } else {
                    task.title.clone()
                },
                worker: worker.clone(),
            }),
        // cas-2ca9: `TaskAssigned` used to fall through to the `_` catch-all
        // below with NO revalidation — unlike WorkerIdle/WorkerStalled/
        // TaskBlocked/AgentRegistered, which all re-check current task state
        // against this delivery-time `unfiltered_data` snapshot before
        // generating a prompt. `detect_changes_at` (events.rs) snapshots the
        // task as dispatchable+newly-assigned at *detection* time, but
        // `revalidate_and_prompt_for_delivery` (app/mod.rs) loads a SEPARATE,
        // later snapshot specifically to catch state that changed in the gap
        // between detection and delivery (see its doc comment). Without this
        // arm, a task that closed (or was reassigned to someone else) in that
        // gap still got the "You have been assigned a new task" prompt
        // delivered — the dedup guard in `detect_changes_at` only prevents
        // the SAME (task, assignee) pair from firing more than once; it does
        // nothing to stop a single already-emitted, now-stale event from
        // being delivered. This is the root cause of cas-2ca9 (director
        // re-dispatching already-Closed tasks): the terminal-status guard
        // added in cas-177f covers event *generation* but this delivery-time
        // gate was never extended to cover `TaskAssigned` when it was added
        // later (cas-627f).
        DirectorEvent::TaskAssigned {
            task_id,
            task_title,
            worker,
        } => unfiltered_data
            .in_progress_tasks
            .iter()
            .chain(
                unfiltered_data
                    .ready_tasks
                    .iter()
                    .filter(|task| task.status == TaskStatus::Open),
            )
            // cas-ef0a3: this bucket also carries supervisor-owned
            // AwaitingMerge tasks. Re-check the actual
            // status so a stale assignment event cannot redispatch completed
            // worker work after the merge gate parks it.
            .filter(|task| matches!(task.status, TaskStatus::Open | TaskStatus::InProgress))
            .find(|task| task.id == *task_id)
            .filter(|task| task_assigned_to_worker(unfiltered_data, task, worker))
            .map(|task| DirectorEvent::TaskAssigned {
                task_id: task.id.clone(),
                task_title: if task.title.is_empty() {
                    task_title.clone()
                } else {
                    task.title.clone()
                },
                worker: worker.clone(),
            }),
        _ => Some(event.clone()),
    }
}

/// A prompt to be injected into an agent's terminal
#[derive(Debug, Clone)]
pub struct Prompt {
    /// Immutable delivery identity for CI-completed signals. Final release
    /// must not substitute a later tip from the reused worker lane.
    pub merge_alert: Option<MergeAlertEvidence>,
    /// Green CI intent assigned by the readiness producer, independent of prose.
    pub merge_ready: bool,
    /// Target agent name (worker name or "supervisor")
    pub target: String,
    /// Typed routing for a routine worker stall nudge; always uses the durable queue.
    pub stall_nudge_task: Option<String>,
    /// Prompt text to inject
    pub text: String,
    /// cas-ed6c/cas-38e3: `Some(worker)` when this prompt is a taskless-worker
    /// alert about `worker` (`WorkerIdle` or `AgentRegistered`) — threaded down
    /// to `deliver_to_worker` so the
    /// queued inbox row can be tagged for later retraction
    /// (`TeamsManager::prune_stale_idle_alerts`) if the worker gains a real
    /// assignment before the recipient ever reads it. `None` for every
    /// other prompt kind, INCLUDING MERGE REQUIRED alerts — those use
    /// `retract_task` instead (see its doc).
    pub retract_worker: Option<String>,
    /// cas-e48f: `Some(task_id)` when this prompt is the actionable MERGE
    /// REQUIRED / `AwaitingMerge` idle alert (`merge_required_idle_prompt_text`)
    /// — threaded down to `deliver_to_worker` so the queued inbox row can be
    /// tagged for later retraction (`TeamsManager::prune_stale_merge_alerts`)
    /// if the merge lands, or the task leaves `AwaitingMerge`, before the
    /// recipient ever reads it. Deliberately NOT `retract_worker`: a merge
    /// alert's staleness is about this task's live unmerged-commit count
    /// against the CURRENT epic tip, not about the named worker's assignment
    /// state — a worker can be reassigned elsewhere while its own merge is
    /// still genuinely outstanding, and a merge can land while the worker
    /// stays idle with no new assignment at all. `None` for every other
    /// prompt kind, including the plain informational (non-merge)
    /// close-rejected idle wording, which still uses `retract_worker`.
    pub retract_task: Option<String>,
    /// Epic id carried by an `EpicAllSubtasksClosed` occurrence. The same id
    /// drives the last-mile live-state check and best-effort retraction of an
    /// unread Teams inbox row if the epic closes or a subtask reopens.
    pub retract_epic: Option<String>,
    /// Taskless worker prompts must be checked once more against a fresh
    /// store snapshot immediately before their PTY/inbox injection. Epic
    /// prompts use `retract_epic` for the same last-mile race; this field is
    /// specific to worker-assignment currency.
    pub drop_if_worker_assigned: Option<String>,
    /// cas-ae6d (GH #100): this prompt is loss-intolerant — dropping it leaves
    /// a worker parked with an assignment it was never told about, and the
    /// event detector's `task_assigned_announced` guard guarantees no second
    /// chance. The daemon routes such a prompt through the durable
    /// `prompt_queue` (readiness-gated + retrying) whenever the recipient's
    /// channel is a PTY that cannot take it right now, and re-queues it if a
    /// direct attempt fails or is deferred. `false` for informational prompts,
    /// which keep their historical one-shot delivery.
    pub durable_retry: bool,
}

impl Prompt {
    pub fn is_merge_ready(&self) -> bool {
        self.merge_ready && self.merge_alert.is_some()
    }
}


/// Last-mile predicate for a prompt that has already survived event-level
/// revalidation. The caller supplies a snapshot loaded immediately before
/// transport injection, not the earlier batch snapshot. Epic occurrence
/// identity, worker identity, and merge state are all checked here, through
/// their single shared predicates.
///
/// cas-6eab (GH #74): `retract_task` was previously the one state-bearing tag
/// with NO last-mile check. A MERGE REQUIRED alert was re-validated against
/// live git when its prompt was GENERATED (`check_merge_alert_freshness`, at
/// the top of the daemon tick) and could be retracted afterwards only if it
/// was still sitting unread in a Teams inbox (`prune_stale_merge_alerts`) —
/// so nothing covered the window in between, which is not idle time: the same
/// tick runs `handle_epic_change`, and that performs merges. An alert whose
/// premise was killed by the daemon's own merge, mid-tick, was still injected
/// quoting the pre-merge tip. A PTY-delivered factory (no Teams inbox) had no
/// retraction path at all, so for it this is the only check that ever runs.
///
/// `repo_root` is the main checkout all `factory/*` and `epic/*` branches live
/// in. Only `Stale` — positive evidence that the merge landed or the task left
/// `AwaitingMerge` — suppresses; `NotApplicable` (nothing to verify against)
/// delivers, matching the fail-open stance of every other predicate here.
pub fn prompt_is_still_deliverable(
    prompt: &Prompt,
    data: &DirectorData,
    repo_root: &Path,
) -> bool {
    if prompt.retract_task.as_deref().is_some_and(|id|
        crate::phase_outcome::merge_hold(&repo_root.join(".cas"), id).is_some()) {
        return false;
    }
    let epic_is_current = prompt
        .retract_epic
        .as_deref()
        .is_none_or(|epic_id| epic_completion_is_current(data, epic_id));
    let merge_is_still_required = prompt.retract_task.as_deref().is_none_or(|task_id| {
        !matches!(
            check_merge_alert_freshness_for_task(task_id, data, repo_root),
            MergeAlertFreshness::Stale | MergeAlertFreshness::Unavailable
        )
    });
    let harness_still_waiting = prompt
        .drop_if_worker_assigned
        .as_deref()
        .is_none_or(|worker| {
            idle_worker_liveness(&repo_root.join(".cas"), worker).is_none_or(|observation| {
                observation.state == Liveness::WaitingForInput
            })
        });
    epic_is_current
        && merge_is_still_required
        && harness_still_waiting
        && prompt
            .drop_if_worker_assigned
            .as_deref()
            .is_none_or(|worker| !worker_now_has_real_assignment(data, worker))
}

/// Same local evidence as worker_status; task/heartbeat rows cannot prove idle.
pub fn idle_worker_liveness(
    cas_root: &Path,
    worker: &str,
) -> Option<Observation> {
    let store = crate::store::open_agent_store(cas_root).ok()?;
    let agents = store.list(None).ok()?;
    let agent = agents
        .iter()
        .filter(|a| a.name == worker)
        .max_by_key(|a| a.registered_at)?;
    let threshold = crate::config::Config::load(cas_root)
        .unwrap_or_default()
        .factory()
        .stall_threshold_secs as i64;
    let threshold = cas_factory::agent_stall_threshold_secs(agent, threshold);
    Some(integration::host().worker_liveness_for_agent(cas_root, agent, chrono::Utc::now(), threshold))
}

pub fn apply_idle_liveness(
    prompt: &mut Prompt,
    worker: &str,
    observation: &Observation,
) -> bool {
    // A pending merge remains actionable even if the harness starts another
    // turn. Report that state instead of dropping the delivery notification.
    if prompt.retract_task.is_none() && observation.state != Liveness::WaitingForInput {
        return false;
    }
    if prompt.retract_task.is_some() {
        prompt.text = prompt.text.replace(
            &format!("Worker {worker} is idle while task"),
            &format!("Worker {worker} has a pending delivery while task"),
        );
    }
    prompt.text = format!("{}\n{}", observation.detail(), prompt.text);
    true
}

/// Wrap a message with response instructions
///
/// Appends instructions telling the agent how to respond using the MCP message tool.
/// The command prefix differs by harness:
/// - Claude: `mcp__cas__`
/// - Codex: `mcp__cs__`
///
/// # Arguments
/// * `message` - The original message text
/// * `respond_to` - The target agent name for responses (e.g., "supervisor", "swift-fox")
/// * `receiver_cli` - CLI harness for the agent receiving this message
///
/// # Returns
/// The message with response instructions appended at the end
pub fn with_response_instructions(
    message: &str,
    respond_to: &str,
    receiver_cli: SupervisorCli,
) -> String {
    let prefix = receiver_cli.backend().capabilities().tool_prefix;
    format!(
        "{message}\n\n---\nTo respond to this message, use: `{prefix}coordination action=message target={respond_to} summary=\"...\" message=\"...\"`"
    )
}

/// cas-978b (GH #1264): the reply line appended to a message an external
/// notifier (`cas factory message --from <label>`, the bridge's POST message)
/// queues for an agent. Naming the label as the reply target sent agents to
/// `target=watchdog`, which no registry or peer holds, so the reply was
/// refused and nothing recorded. The line now names a route that resolves:
/// the sender itself when it is a registered agent here, the external owner
/// inbox for OpenClaw, and otherwise says there is no reply route and points
/// a needed human answer at the authenticated operator channel.
pub fn external_response_hint(cas_root: &std::path::Path, from: &str) -> String {
    let from = from.trim();
    let registered = crate::store::open_agent_store(cas_root)
        .ok()
        .and_then(|agents| agents.list(None).ok())
        .is_some_and(|agents| {
            agents
                .iter()
                .any(|agent| agent.name.eq_ignore_ascii_case(from) || agent.id.eq_ignore_ascii_case(from))
        });
    let route = if registered {
        format!("To respond, use: coordination action=message target={from} summary=\"...\" message=\"...\"")
    } else if from.eq_ignore_ascii_case("openclaw") {
        "To respond, use: coordination action=message target=owner summary=\"...\" message=\"...\"".to_string()
    } else {
        format!(
            "Sender `{from}` is an external notifier, not a registered agent, so it cannot take a reply. \
             Act on this notice; if a person must answer, use: coordination action=message target=operator \
             summary=\"...\" message=\"...\""
        )
    };
    format!("{route}\n\nDO NOT USE SENDMESSAGE.")
}

/// Queue an external notifier's message (the bridge's POST /message and
/// `cas factory message`) for `target`. Sender text cannot carry a server
/// assignment binding: leading `<cas-assignment>` lookalikes are stripped with
/// the same function the MCP route uses before the reply line is added.
pub fn enqueue_external_message(
    cas_root: &std::path::Path,
    from: &str,
    target: &str,
    message: &str,
    no_wrap: bool,
) -> anyhow::Result<i64> {
    let session = std::env::var("CAS_FACTORY_SESSION").ok();
    enqueue_external_message_for_session(cas_root, from, target, message, no_wrap, session.as_deref())
}

/// The CLI resolves its destination explicitly; bridge callers retain their
/// process-local session through `enqueue_external_message` above.
pub fn enqueue_external_message_for_session(
    cas_root: &std::path::Path,
    from: &str,
    target: &str,
    message: &str,
    no_wrap: bool,
    factory_session: Option<&str>,
) -> anyhow::Result<i64> {
    let message = crate::prompt_revalidation::strip_assignment_envelopes(message);
    let payload = if no_wrap {
        message.to_string()
    } else {
        format!("{}\n\n{}", message.trim_end(), external_response_hint(cas_root, from))
    };
    let queue = crate::store::open_prompt_queue_store(cas_root)?;
    Ok(match factory_session {
        Some(session) => queue.enqueue_with_session(from, target, &payload, session)?,
        None => queue.enqueue(from, target, &payload)?,
    })
}

/// Resolve the harness of the worker a director event is about (cas-dc1b).
///
/// Worker-facing lines (assignment, stall nudge, reply footer) and the
/// worker-side commands quoted to the supervisor must carry the tool prefix
/// of the worker that will run them. The session-wide `worker_cli` is only
/// the spawn default: a mixed fleet (for example a Claude worker in a
/// Codex-default session) would otherwise be told to call `mcp__cs__*`, a
/// tool its harness does not have. `harness_for` is the per-recipient
/// resolver (`FactoryApp::harness_for`); events that name no worker keep the
/// session default.
pub fn recipient_worker_cli(
    event: &DirectorEvent,
    default_worker_cli: SupervisorCli,
    harness_for: impl Fn(&str) -> SupervisorCli,
) -> SupervisorCli {
    match event {
        DirectorEvent::TaskAssigned { worker, .. }
        | DirectorEvent::TaskCompleted { worker, .. }
        | DirectorEvent::TaskBlocked { worker, .. }
        | DirectorEvent::WorkerIdle { worker, .. }
        | DirectorEvent::WorkerStalled { worker, .. } => harness_for(worker),
        DirectorEvent::AgentRegistered { agent_name, .. } => harness_for(agent_name),
        DirectorEvent::SupervisorStalled { .. }
        | DirectorEvent::EpicStarted { .. }
        | DirectorEvent::EpicCompleted { .. }
        | DirectorEvent::EpicAllSubtasksClosed { .. }
        | DirectorEvent::QaWalkAttention { .. } => default_worker_cli,
    }
}

/// cas-5597: the built supervisor merge relay, read by the instruction parity test.
#[cfg(any(test, feature = "test-support"))]
pub mod tests;
