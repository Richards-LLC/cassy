//! Centralized task lifecycle → owning-supervisor push (cas-062d / cas-17e4 / cas-ecff).
//!
//! Single transition-to-event seam so start / blocked / ready / close-rejected /
//! awaiting-merge / closed cannot drift. Events are durable in
//! `supervisor_queue` (idempotent by **occurrence** identity) and delivered via
//! `prompt_queue` as an outbox step:
//! - prompt enqueue is **required** when an owning supervisor exists (open failure
//!   leaves durable pending, never stamps delivered)
//! - prompt rows use a unique `dedupe_key` so stamp-failure replay cannot duplicate
//! - [`drain_lifecycle_outbox`] repairs pending rows without re-running task mutations

use chrono::{DateTime, Utc};
use serde_json::json;

use cas_store::{
    AgentStore, NotificationPriority, NotifyIdempotentResult, PromptQueueStore,
    SupervisorNotification, SupervisorQueueStore,
};
use cas_types::{AgentRole, TaskStatus};
use std::path::Path;

use super::TaskLifecycleGateError;
use crate::mcp::server::CasCore;
use crate::store::{open_prompt_queue_store, open_supervisor_queue_store};

/// Named lifecycle transitions that must push to the owning supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleTransition {
    Blocked,
    CloseRejected,
    AwaitingMerge,
    Closed,
}

impl LifecycleTransition {
    pub fn as_event_type(self) -> &'static str {
        match self {
            Self::Blocked => "task_blocked",
            Self::CloseRejected => "task_close_rejected",
            // gate[N-24 notice]: Park relay, MERGE REQUIRED (task_awaiting_merge)
            Self::AwaitingMerge => "task_awaiting_merge",
            Self::Closed => "task_closed",
        }
    }

    pub fn priority(self) -> NotificationPriority {
        match self {
            Self::CloseRejected
            | Self::Blocked
            | Self::AwaitingMerge
            => NotificationPriority::High,
            Self::Closed => NotificationPriority::Normal,
        }
    }

    /// Whether this transition may wake an IDLE supervisor pane (cas-f02b /
    /// GH #101).
    ///
    /// True exactly for the transitions that park a worker behind supervisor
    /// action: the work is finished or stopped, and nothing in the factory can
    /// proceed until the supervisor merges, re-reviews, or unblocks. Delivered
    /// to a Claude supervisor in teams mode, these are inbox FILE writes —
    /// Claude Code polls its inbox only at turn boundaries, and an idle
    /// supervisor has no upcoming boundary, so the signal sits unread until
    /// something external creates a turn. That is the reported failure: fleets
    /// parked in `awaiting_merge` idling silently until a cron sweep, with
    /// every drain discovered by poll and never by push.
    ///
    /// Closed notices use the ordinary lifecycle source and a separate
    /// native-input path, not the action wake marker.
    pub fn wakes_idle_supervisor(self) -> bool {
        match self {
            Self::CloseRejected
            | Self::AwaitingMerge
            | Self::Blocked
            => true,
            Self::Closed => false,
        }
    }
}

/// Marker prefix on a `prompt_queue.source` whose row may wake an idle
/// supervisor pane (cas-f02b).
///
/// The delivery lane needs to tell "a worker sent the supervisor a message"
/// (inbox-only — see cas-dab2) from "the factory is stalled behind the
/// supervisor" (wake-eligible). Rather than have the daemon sniff prompt text,
/// the emitting side states the intent in the one field it already synthesizes.
pub const LIFECYCLE_WAKE_SOURCE_PREFIX: &str = "lifecycle-wake:";

/// Non-waking counterpart of [`LIFECYCLE_WAKE_SOURCE_PREFIX`].
pub const LIFECYCLE_SOURCE_PREFIX: &str = "lifecycle:";

/// `prompt_queue.source` for one lifecycle notification, encoding whether the
/// transition may wake an idle supervisor (cas-f02b).
///
/// Both the live emit path and the outbox drain build the source here, so a
/// replayed row carries the same wake eligibility as the original.
pub fn lifecycle_prompt_source(kind: LifecycleTransition, notification_id: i64) -> String {
    let prefix = if kind.wakes_idle_supervisor() {
        LIFECYCLE_WAKE_SOURCE_PREFIX
    } else {
        LIFECYCLE_SOURCE_PREFIX
    };
    format!("{prefix}{notification_id}")
}

/// Whether a queued prompt's `source` marks it as a supervisor wake signal.
pub fn is_lifecycle_wake_source(source: &str) -> bool {
    source.starts_with(LIFECYCLE_WAKE_SOURCE_PREFIX)
}

/// Result of a lifecycle push attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecyclePushResult {
    /// New durable event enqueued and prompt delivery completed (or no prompt path).
    Enqueued { notification_id: i64 },
    /// Durable row already present; prompt delivery was completed (or re-stamped) without
    /// inserting a second durable event.
    Recovered { notification_id: i64 },
    /// Same occurrence fully complete (durable + prompt) — no new side effects.
    AlreadyComplete { notification_id: i64 },
    /// The task resumed before a stale blocked transition could be emitted.
    Superseded,
    /// No owning supervisor found for the factory session (non-factory or empty).
    NoSupervisor,
}

/// Build occurrence-scoped transition identity for idempotency (cas-17e4).
///
/// Includes:
/// - factory_session so concurrent factories never collide/leak
/// - occurrence_id (typically post-mutation `task.updated_at`) so two legitimate
///   Open→InProgress cycles (start → block → ready → start) produce distinct events,
///   while retrying the *same* occurrence still dedupes
pub fn transition_key(
    task_id: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    factory_session: Option<&str>,
    kind: LifecycleTransition,
    occurrence_id: &str,
) -> String {
    format!(
        "{task_id}:{old_status}:{new_status}:{}:{}:{occurrence_id}",
        factory_session.unwrap_or(""),
        kind.as_event_type()
    )
}

/// Format occurrence id from a post-mutation timestamp (stable for that write).
pub fn occurrence_from_updated_at(updated_at: DateTime<Utc>) -> String {
    updated_at.to_rfc3339()
}

/// Stable prompt_queue dedupe key for one durable lifecycle notification (cas-ecff).
pub fn lifecycle_prompt_dedupe_key(notification_id: i64) -> String {
    format!("lifecycle-outbox:{notification_id}")
}

const AUTO_UNBLOCK_ASSIGNEE_STALE_SECS: i64 = 300;
const AUTO_UNBLOCK_SPAWN_RECEIPT_LIMIT: usize = 100;

/// Result of trying to wake the worker that owns an automatically unblocked
/// task. The worker prompt uses the normal, non-urgent coordination-message
/// queue path, while the idempotent key keeps one unblock occurrence from
/// producing duplicate turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoUnblockWakeResult {
    Queued {
        worker_name: String,
        prompt_id: i64,
        dedupe_key: String,
    },
    Skipped {
        reason: String,
    },
}

enum AutoUnblockWorkerTarget {
    Worker(String),
    Skipped(String),
}

fn append_auto_unblock_wake_note(
    cas_root: &Path,
    task_id: &str,
    marker: &str,
    note: &str,
) -> Result<(), String> {
    let task_store = crate::store::open_task_store(cas_root).map_err(|error| {
        format!("task store open failed while recording auto-unblock wake: {error}")
    })?;
    let mut task = task_store
        .get(task_id)
        .map_err(|error| format!("task read failed while recording auto-unblock wake: {error}"))?;
    if task.notes.contains(marker) {
        return Ok(());
    }
    task.notes = if task.notes.is_empty() {
        note.to_string()
    } else {
        format!("{}\n\n{note}", task.notes)
    };
    task.updated_at = Utc::now();
    task_store.update(&task).map(|_| ()).map_err(|error| {
        format!("task note update failed while recording auto-unblock wake: {error}")
    })
}

fn auto_unblock_worker_target(
    cas_root: &Path,
    task: &cas_types::Task,
) -> Result<AutoUnblockWorkerTarget, String> {
    let factory_session = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty());

    if let Some(assignee) = task.assignee.as_deref() {
        let agent_store = crate::store::open_agent_store(cas_root).map_err(|error| {
            format!("agent store open failed while resolving assignee: {error}")
        })?;
        let live_assignee = super::super::resolve_agent_identity(agent_store.as_ref(), assignee)
            .filter(|agent| {
                agent.role == AgentRole::Worker
                    && agent.visible_to_factory_session(factory_session.as_deref())
                    && agent.is_alive()
                    && !agent.is_heartbeat_expired(AUTO_UNBLOCK_ASSIGNEE_STALE_SECS)
            });
        if live_assignee.is_none() && let Some((_, _, label)) = crate::cloud::peer_mailbox::notice_route(cas_root, task, assignee)? {
            return Ok(AutoUnblockWorkerTarget::Worker(label));
        }
        return Ok(match live_assignee {
            Some(agent) => AutoUnblockWorkerTarget::Worker(agent.name),
            None => AutoUnblockWorkerTarget::Skipped(format!(
                "assignee '{assignee}' has no registered worker with a fresh heartbeat"
            )),
        });
    }

    let Some(factory_session) = factory_session.as_deref() else {
        return Ok(AutoUnblockWorkerTarget::Skipped(
            "no live assignee or matching pre-assignment receipt".to_string(),
        ));
    };
    let spawn_queue = crate::store::open_spawn_queue_store(cas_root).map_err(|error| {
        format!("spawn queue open failed while resolving pre-assignment: {error}")
    })?;
    let worker_name = spawn_queue
        .recent_spawn_lifecycle(factory_session, AUTO_UNBLOCK_SPAWN_RECEIPT_LIMIT)
        .map_err(|error| {
            format!("spawn receipt lookup failed while resolving pre-assignment: {error}")
        })?
        .into_iter()
        .filter(|receipt| receipt.task_id.as_deref() == Some(task.id.as_str()))
        .filter(|receipt| !receipt.state.is_terminal())
        .find_map(|receipt| {
            receipt
                .worker_name
                .filter(|name| !name.trim().is_empty())
                .or_else(|| {
                    (receipt.requested_names.len() == 1).then(|| receipt.requested_names[0].clone())
                })
        });
    Ok(match worker_name {
        Some(worker_name) => AutoUnblockWorkerTarget::Worker(worker_name),
        None => AutoUnblockWorkerTarget::Skipped(
            "no live assignee or matching pre-assignment receipt".to_string(),
        ),
    })
}

/// Queue the synthetic worker wake emitted by the blocked→open transition.
///
/// This deliberately uses the same prompt queue consumed by
/// `coordination action=message`, with `urgent = false`; the daemon therefore
/// applies its ordinary idle-gate PTY nudge. The dedupe key is scoped to the
/// task, worker, blocker, and post-update occurrence, so a replay cannot add a
/// second prompt while a later unblock cycle can still wake the same worker.
// gate[N-27 notice]: Auto-unblock worker wake
pub(crate) fn queue_auto_unblock_worker_wake(
    cas_root: &Path,
    task: &cas_types::Task,
    blocker_id: &str,
    occurrence_id: &str,
) -> Result<AutoUnblockWakeResult, String> {
    let target = auto_unblock_worker_target(cas_root, task)?;
    let base_key = format!(
        "task-unblocked:{}:{}:{}",
        task.id, blocker_id, occurrence_id
    );
    let (worker_name, prompt_id, dedupe_key) = match target {
        AutoUnblockWorkerTarget::Skipped(reason) => {
            let marker = format!("auto-unblock-wake-skip:{base_key}");
            let timestamp = Utc::now().format("%Y-%m-%d %H:%M");
            let note =
                format!("[{timestamp}] Auto-unblock wake skipped: {reason}. (marker={marker})");
            append_auto_unblock_wake_note(cas_root, &task.id, &marker, &note)?;
            return Ok(AutoUnblockWakeResult::Skipped { reason });
        }
        AutoUnblockWorkerTarget::Worker(worker_name) => {
            let dedupe_key = format!("{base_key}:worker:{worker_name}");
            let prompt = format!(
                "Task {} is now unblocked (blocker {} closed): run task start id={}",
                task.id, blocker_id, task.id
            );
            let summary = format!("Task unblocked: {}", task.id);
            let prompt_id = enqueue_worker_notice(cas_root, task, &worker_name, |_| (dedupe_key.clone(), prompt, summary))?;
            (worker_name, prompt_id, dedupe_key)
        }
    };

    let marker = format!("auto-unblock-wake:{dedupe_key}");
    let timestamp = Utc::now().format("%Y-%m-%d %H:%M");
    let note = format!(
        "[{timestamp}] Auto-unblock wake queued for worker '{worker_name}' (prompt_id={prompt_id}): Task {} is now unblocked (blocker {blocker_id} closed): run task start id={} (dedupe_key={dedupe_key}; marker={marker}).",
        task.id, task.id
    );
    append_auto_unblock_wake_note(cas_root, &task.id, &marker, &note)?;
    Ok(AutoUnblockWakeResult::Queued {
        worker_name,
        prompt_id,
        dedupe_key,
    })
}

/// The exact verdict is durable before this is called. Any remaining ordinary
/// close belongs to its supervisor, never to a worker forbidden to re-close.
// gate[N-20 notice]: Approved verdict close recovery
pub(crate) fn queue_approved_verification_close_recovery(
    cas_root: &Path,
    task: &cas_types::Task,
    dispatch: &cas_types::VerificationDispatch,
) -> Result<ApprovedCloseRecovery, String> {
    let dispatch_id = &dispatch.id;
    if dispatch.task_id != task.id {
        return Err("close recovery dispatch belongs to another task".into());
    }
    let held = super::merge_close::no_delivery_close_hold(&task.notes, dispatch_id);
    let eligible = match task.status {
        TaskStatus::InProgress | TaskStatus::AwaitingMerge => true,
        TaskStatus::Blocked => {
            held.is_some()
                || super::super::block_hold::blocked_only_by_verification_wait(cas_root, &task.id, dispatch_id)
        }
        _ => false,
    };
    if !eligible {
        return Ok(ApprovedCloseRecovery::NotQueued(match task.status {
            TaskStatus::Blocked => format!(
                "task {} is blocked by a hold other than the verification wait for {dispatch_id}; the supervisor must resolve that hold before ordinary close",
                task.id
            ),
            status => format!("task {} is {status}", task.id),
        }));
    }
    let agents = crate::store::open_agent_store(cas_root).map_err(|error| error.to_string())?;
    let rows = agents.list(None).map_err(|error| error.to_string())?;
    let recipient = crate::supervisor_notices::resolve(&rows, Some(&dispatch.owner_agent_id), None);
    let prefix = rows.iter().find(|agent| agent.id == recipient.id)
        .and_then(crate::harness_policy::agent_tool_prefix).unwrap_or("");
    let head = dispatch.repository.as_ref()
        .map(|proof| format!(" Bound head: {}.", proof.head_commit))
        .unwrap_or_default();
    let lead = if held.is_some() { "Approved, close stranded: " } else { "" };
    let hold = held.map(|gate| format!(" Automatic close held: {gate}")).unwrap_or_default();
    let detail = format!(
        "{lead}Verification approved for task {} (exact dispatch {dispatch_id}).{head}{hold} Supervisor recovery: inspect the live task and run {prefix}task action=close id={} through the ordinary gates, without supervisor_override. Resolve any independent hold first. {recovery}",
        task.id, task.id,
        recovery = super::close_ops::gate_text::SUPERVISOR_CLOSE_RECOVERY,
    );
    crate::supervisor_notices::enqueue(
        cas_root, &recipient, "verification_close_recovery", &detail, dispatch_id,
    ).map_err(|error| error.to_string())?;
    Ok(ApprovedCloseRecovery::Queued)
}

pub(crate) fn route_held_no_delivery_close(
    root: &Path,
    task_id: &str,
) -> anyhow::Result<bool> {
    use cas_types::{VerificationDispatchState, VerificationStatus, VerificationType};

    let tasks = crate::store::open_task_store_local(root)?;
    let task = match tasks.get(task_id) {
        Ok(task) => task,
        Err(cas_store::StoreError::TaskNotFound(_)) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(intent) = task.deliverables.no_delivery_close_intent.as_ref().filter(|intent|
        task.status == TaskStatus::InProgress && task.assignee == intent.assignee
        && super::merge_close::no_delivery_close_hold(&task.notes, &intent.dispatch_id).is_some())
    else { return Ok(false); };
    let Some(dispatch) = cas_store::get_latest_verification_dispatch(root, task_id)?.filter(|dispatch|
        dispatch.id == intent.dispatch_id && dispatch.state == VerificationDispatchState::Resolved)
    else { return Ok(false); };
    let approved = cas_store::get_verification_for_dispatch(root, &dispatch.id)?
        .is_some_and(|verdict| verdict.task_id == task_id
            && verdict.status == VerificationStatus::Approved
            && verdict.verification_type == VerificationType::Task);
    if !approved { return Ok(false); }
    Ok(matches!(queue_approved_verification_close_recovery(root, &task, &dispatch)
        .map_err(anyhow::Error::msg)?, ApprovedCloseRecovery::Queued))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ApprovedCloseRecovery {
    Queued,
    NotQueued(String),
}

/// Completion of a saved no-delivery or no-code close is quiet and dispatch-idempotent.
pub(crate) fn queue_no_delivery_close_notice(
    cas_root: &Path, task: &cas_types::Task, dispatch_id: &str,
) -> Result<Option<i64>, String> {
    queue_assignee_notice(cas_root, task, |worker_name| (
        format!("cassy-no-delivery-closed:{}:{dispatch_id}:worker:{worker_name}", task.id),
        format!("{}Task {} is closed: verdict for dispatch {dispatch_id} approved your recorded close. No re-close is needed.", cas_store::QUIET_MESSAGE_MARKER, task.id),
        format!("Close completed: {}", task.id),
    ))
}

/// cas-eda0: tell the assigned worker, once per task, that Cassy closed its
/// merged delivery, in its next-turn digest without waking it.
pub(crate) fn queue_cassy_merge_close_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    merge_commit: &str,
) -> Result<Option<i64>, String> {
    queue_assignee_notice(cas_root, task, |worker_name| {
        let admission = task.deliverables.effective_merge_ci_admission();
        let ci = if admission == cas_types::MergeCiAdmission::Green {
            "green CI".to_string()
        } else {
            format!("CI {}", admission.label())
        };
        (
            format!("cassy-merge-closed:{}:worker:{worker_name}", task.id),
            format!(
                "{}Task {} is closed: Cassy merged it at {merge_commit} with {ci} and closed it {}. No re-close is needed.",
                cas_store::QUIET_MESSAGE_MARKER,
                task.id,
                if task.deliverables.parked_close_reason.is_some() {
                    "with your parked close reason"
                } else {
                    "on its approved verdict"
                }
            ),
            format!("Merged and closed by Cassy: {}", task.id),
        )
    })
}

/// cas-e9d6: tell the worker once that a supervisor merge parked its lane
/// tip and released its lease. This is next-turn context, not a worker action.
pub(crate) fn queue_merged_lane_parked_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    tip: &str,
    merge_commit: &str,
) -> Result<Option<i64>, String> {
    queue_assignee_notice(cas_root, task, |worker_name| {
        (
            format!("cassy-merged-lane-parked:{}:{merge_commit}:worker:{worker_name}", task.id),
            format!(
                "{}Task {} was merged at {merge_commit} from your delivery tip {tip} (checked against cached origin refs), so Cassy parked it for its verdict and released your lease. Don't re-close it: an approved verdict closes it, and a rejection reopens it to you with findings.",
                cas_store::QUIET_MESSAGE_MARKER,
                task.id
            ),
            format!("Merged and parked by Cassy: {}", task.id),
        )
    })
}

/// cas-1909: how a finding that returns a task reaches the task's owner.
enum OwnerRoute {
    /// Registered with a fresh heartbeat: the prompt wakes it.
    Live(String),
    /// A late heartbeat, but its process is proven running: the prompt wakes it
    /// in its registered factory session, and its pane is never recycled.
    Running(cas_types::Agent),
    /// Dead or retired but still bound to the task: the prompt follows a
    /// same-name relaunch of its recorded recipe.
    Relaunch(cas_types::Agent, cas_mux::WorkerSpec),
    /// No owner to wake or relaunch; the supervisor decides.
    Unreachable,
}

fn owner_route(cas_root: &Path, task: &cas_types::Task) -> Result<OwnerRoute, String> {
    if let AutoUnblockWorkerTarget::Worker(name) = auto_unblock_worker_target(cas_root, task)? {
        return Ok(OwnerRoute::Live(name));
    }
    let Some(assignee) = task.assignee.as_deref() else {
        return Ok(OwnerRoute::Unreachable);
    };
    let agents = crate::store::open_agent_store(cas_root)
        .map_err(|error| format!("agent store open failed while resolving the task owner: {error}"))?;
    let named = agents
        .list(None)
        .map_err(|error| format!("agent list failed while resolving the task owner: {error}"))?
        .into_iter()
        .filter(|agent| agent.role == AgentRole::Worker && (agent.name == assignee || agent.id == assignee))
        .collect::<Vec<_>>();
    // A late heartbeat or a same-name successor is not a dead owner: a running
    // harness keeps its unsaved work, so it is woken, never relaunched.
    let is_live = |agent: &cas_types::Agent| crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent).is_live();
    if named.iter().any(is_live) {
        return Ok(named
            .iter()
            .filter(|agent| is_live(*agent) && agent.factory_session.is_some())
            .max_by_key(|agent| agent.registered_at)
            .map_or(OwnerRoute::Unreachable, |agent| OwnerRoute::Running(agent.clone())));
    }
    let Some(owner) = named
        .into_iter()
        .filter(|agent| agent.factory_session.is_some())
        .max_by_key(|agent| agent.registered_at)
    else {
        return Ok(OwnerRoute::Unreachable);
    };
    Ok(match crate::mcp::tools::service::factory_ops::resolve_worker_relaunch_spec(&owner) {
        Ok(spec) => OwnerRoute::Relaunch(owner, spec),
        Err(_) => OwnerRoute::Unreachable,
    })
}

/// Queue the dead owner's same-name relaunch once; the daemon refuses it when a
/// live pane already holds the name. A pending relaunch keeps prompts for the
/// name from being withdrawn as sent to a retired worker.
fn queue_owner_relaunch(
    cas_root: &Path,
    owner: &cas_types::Agent,
    spec: &cas_mux::WorkerSpec,
) -> Result<(), String> {
    let session = owner.factory_session.as_deref();
    let spawns = crate::store::open_spawn_queue_store(cas_root)
        .map_err(|error| format!("spawn queue open failed: {error}"))?;
    if spawns.has_pending_spawn(&owner.name, session).map_err(|error| error.to_string())? {
        return Ok(());
    }
    let mut recipe = serde_json::to_value(spec).map_err(|error| error.to_string())?;
    recipe["dead_worker_recovery"] = serde_json::Value::Bool(true);
    spawns
        .enqueue_recycle(&owner.name, Some(&recipe.to_string()), session)
        .map_err(|error| format!("owner relaunch enqueue failed: {error}"))?;
    let _ = cas_factory::notify_daemon(cas_root);
    Ok(())
}

/// cas-1909: relaunch a dead or retired owner of a task Cassy just returned.
/// `false` means the owner is live or absent, so the caller's prompt already
/// reaches it or the supervisor must decide.
pub(crate) fn relaunch_dead_task_owner(cas_root: &Path, task: &cas_types::Task) -> Result<bool, String> {
    let OwnerRoute::Relaunch(owner, spec) = owner_route(cas_root, task)? else {
        return Ok(false);
    };
    queue_owner_relaunch(cas_root, &owner, &spec)?;
    Ok(true)
}

/// Whether a task Cassy returns can reach its owner: live, running or relaunchable.
pub(crate) fn returned_task_owner_reachable(cas_root: &Path, task: &cas_types::Task) -> Result<bool, String> {
    Ok(task.assignee.is_some() && !matches!(owner_route(cas_root, task)?, OwnerRoute::Unreachable))
}

/// cas-1909: wake the owner of a returned task with the finding; a dead or
/// retired owner is relaunched first so the prompt is delivered to its
/// successor. `None` when nobody can be woken or relaunched.
fn queue_returned_task_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    content: impl FnOnce(&str) -> (String, String, String),
) -> Result<Option<i64>, String> {
    match owner_route(cas_root, task)? {
        OwnerRoute::Live(worker_name) => enqueue_worker_notice(cas_root, task, &worker_name, content).map(Some),
        OwnerRoute::Running(owner) => {
            enqueue_worker_notice_in(cas_root, task, &owner.name, owner.factory_session.as_deref(), content).map(Some)
        }
        OwnerRoute::Relaunch(owner, spec) => {
            queue_owner_relaunch(cas_root, &owner, &spec)?;
            enqueue_worker_notice_in(cas_root, task, &owner.name, owner.factory_session.as_deref(), content).map(Some)
        }
        OwnerRoute::Unreachable => Ok(None),
    }
}

/// The dispatch is the repair receipt and queue identity, including after restart.
pub(crate) fn queue_premerge_repair_notice(
    cas_root: &Path, task: &cas_types::Task, dispatch_id: &str, findings: &str,
) -> Result<Option<i64>, String> {
    queue_returned_task_notice(cas_root, task, |worker_name| (
        format!("cassy-premerge-repair:{dispatch_id}:worker:{worker_name}"),
        format!("Task {} is Open again after a review rejection ({dispatch_id}). Findings: {findings}\nStart task {} again, apply the findings on your delivery branch, commit, push and close. A new source commit and independent approval are required. This is the single automatic repair round; another rejection holds for the supervisor.", task.id, task.id),
        format!("Review repair returned to worker: {}", task.id),
    ))
}

/// cas-46ea: tell the assigned worker, once per verdict, that a rejected
/// verdict returned its merged delivery, with the findings to fix.
pub(crate) fn queue_rejected_merge_reopen_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    verification_id: &str,
    findings: &str,
) -> Result<Option<i64>, String> {
    queue_returned_task_notice(cas_root, task, |worker_name| {
        (
            format!("cassy-merge-rejected:{verification_id}:worker:{worker_name}"),
            format!(
                "Task {} is Open again: the verifier rejected the merged delivery ({verification_id}). Findings: {findings}\nStart task {} again, land corrective commits on top of the merge, then close as usual.",
                task.id, task.id
            ),
            format!("Verifier rejected merged delivery: {}", task.id),
        )
    })
}

/// Return one conflict-repair instruction per attempted delivery and target.
pub(crate) fn queue_merge_conflict_reopen_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    source_tip: &str,
    target_tip: &str,
    findings: &str,
) -> Result<Option<i64>, String> {
    queue_assignee_notice(cas_root, task, |worker_name| {
        (
            format!("cassy-merge-conflicted:{}:{source_tip}:{target_tip}:worker:{worker_name}", task.id),
            format!(
                "Task {} is Open again after a content conflict. {findings}\nStart task {} again, resolve on your delivery branch, then push and close as usual. Cassy has already returned the task to you; no supervisor request_changes is needed.",
                task.id, task.id
            ),
            format!("Merge conflict returned to worker: {}", task.id),
        )
    })
}

/// One corrective notice per merged delivery refused by a source-upkeep gate.
pub(crate) fn queue_source_fix_reopen_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    source_tip: &str,
    merge_commit: &str,
    gate: &str,
) -> Result<Option<i64>, String> {
    queue_assignee_notice(cas_root, task, |worker_name| {
        (
            format!("cassy-source-fix:{}:{source_tip}:{merge_commit}:worker:{worker_name}", task.id),
            format!(
                "Task {} is Open again after a post-merge close gate. {gate}\nStart task {} again, fix the source on your delivery branch, push and close as usual. Cassy has already returned the task to you; no supervisor request_changes is needed.",
                task.id, task.id
            ),
            format!("Post-merge source fix returned to worker: {}", task.id),
        )
    })
}

/// cas-cff4: wake the assignee once per supervisor `request_changes`, with the
/// decision and branch handling. `Err` names why no worker was told, so the
/// supervisor's output never implies a handoff that did not happen.
pub(crate) fn queue_request_changes_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    decision: &str,
    branch_handling: &str,
) -> Result<i64, String> {
    if task.assignee.is_none() {
        return Err("the task has no assignee".to_string());
    }
    let worker_name = match auto_unblock_worker_target(cas_root, task)? {
        AutoUnblockWorkerTarget::Worker(worker_name) => worker_name,
        AutoUnblockWorkerTarget::Skipped(reason) => return Err(reason),
    };
    enqueue_worker_notice(cas_root, task, &worker_name, |worker_name| {
        (
            format!(
                "supervisor-request-changes:{}:{}:worker:{worker_name}",
                task.id,
                task.updated_at.to_rfc3339()
            ),
            format!(
                "Task {} is Open again: the supervisor requested changes.\nDecision: {decision}\nBranch handling: {branch_handling}\nStart task {} again, add corrective commits, then push and close as usual.",
                task.id, task.id
            ),
            format!("Changes requested: {}", task.id),
        )
    })
}

/// cas-46ea: one supervisor receipt when Cassy's verdict close overrode a
/// worker hold that was not waiting on the verification.
pub(crate) fn queue_cassy_close_over_hold_receipt(
    cas_root: &Path,
    task: &cas_types::Task,
    hold_reason: &str,
) -> Result<i64, String> {
    let queue = crate::store::open_prompt_queue_store(cas_root)
        .map_err(|error| format!("supervisor receipt queue open failed: {error}"))?;
    let factory_session = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty());
    let result = queue
        .enqueue_idempotent(
            "cassy",
            "supervisor",
            &format!(
                "Cassy closed merged task {} on its approved verdict over a worker hold: {hold_reason}",
                task.id
            ),
            factory_session.as_deref(),
            Some(&format!("Closed over worker hold: {}", task.id)),
            Some(cas_store::NotificationPriority::Normal),
            &format!("cassy-close-over-hold:{}", task.id),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map_err(|error| format!("supervisor receipt enqueue failed: {error}"))?;
    Ok(match result {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    })
}

/// Enqueue one idempotent prompt for the task's live assigned worker.
/// `content` maps the worker name to (dedupe key, prompt, summary).
fn queue_assignee_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    content: impl FnOnce(&str) -> (String, String, String),
) -> Result<Option<i64>, String> {
    let AutoUnblockWorkerTarget::Worker(worker_name) = auto_unblock_worker_target(cas_root, task)? else {
        return Ok(None);
    };
    enqueue_worker_notice(cas_root, task, &worker_name, content).map(Some)
}

/// Enqueue one idempotent prompt for an already-resolved live worker.
// gate[N-26 notice]: Worker lifecycle notices
fn enqueue_worker_notice(
    cas_root: &Path,
    task: &cas_types::Task,
    worker_name: &str,
    content: impl FnOnce(&str) -> (String, String, String),
) -> Result<i64, String> {
    let factory_session = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty());
    enqueue_worker_notice_in(cas_root, task, worker_name, factory_session.as_deref(), content)
}

/// [`enqueue_worker_notice`] in an explicit factory session, for a worker whose
/// registration names the session instead of this process's environment.
fn enqueue_worker_notice_in(
    cas_root: &Path,
    task: &cas_types::Task,
    worker_name: &str,
    factory_session: Option<&str>,
    content: impl FnOnce(&str) -> (String, String, String),
) -> Result<i64, String> {
    let queue = crate::store::open_prompt_queue_store(cas_root)
        .map_err(|error| format!("worker notice queue open failed: {error}"))?;
    let (key, prompt, summary) = content(worker_name);
    if worker_name.contains('@') {
        return crate::cloud::peer_mailbox::worker_notice(cas_root, task, worker_name, &key, &prompt, &summary)?
            .ok_or_else(|| "Remote worker owner/generation is no longer current; notice remains undelivered".into());
    }
    let result = queue.enqueue_idempotent(
        "supervisor",
        worker_name,
        &prompt,
        factory_session,
        Some(&summary),
        Some(cas_store::NotificationPriority::Normal),
        &key,
        Some(&cas_store::QueueOrigin::Daemon),
    ).map_err(|error| format!("worker notice enqueue failed: {error}"))?;
    let prompt_id = match result {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(cas_root);
    Ok(prompt_id)
}

/// Truthful repair guidance after task mutation succeeded but lifecycle push failed.
///
/// Never claims that re-running the task operation is safe — status may already
/// make that operation illegal/no-op. Names the **callable** outbox drain path.
pub fn lifecycle_push_failure_message(
    task_id: &str,
    current_status: TaskStatus,
    kind: LifecycleTransition,
    transition_key: &str,
    error: &str,
) -> String {
    format!(
        "Task {task_id} is already {current_status}; supervisor lifecycle push \
         for {} failed: {error}. \
         Task state was NOT rolled back. \
         Repair needs no call from you: the durable event for \
         transition_key={transition_key} stays pending, and the factory daemon's \
         lifecycle outbox drain (drain_lifecycle_outbox) re-delivers it exactly once. \
         If the supervisor must know now, tell it with \
         `{coord} action=message target=supervisor summary=\"lifecycle push failed for {task_id}\" \
         message=\"...\"`. \
         Do NOT re-run the original task operation solely to recover the event; \
         that operation may now be illegal or a no-op for status={current_status}.",
        kind.as_event_type(),
        coord = format!(
            "{}coordination",
            crate::mcp::tools::core::guidance::caller_prefix()
        ),
    )
}

/// Result of draining pending lifecycle outbox rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleOutboxDrainReport {
    pub attempted: usize,
    pub recovered: usize,
    pub already_complete: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// Owning supervisor identity for lifecycle push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningSupervisor {
    /// Agent id used as `supervisor_queue.supervisor_id` (matches worker_died /
    /// queue_poll conventions — supervisors poll by agent id).
    pub agent_id: String,
    /// Display/pane name (for payloads and diagnostics).
    pub name: String,
}

/// Resolve the owning supervisor for a factory session.
///
/// Session isolation: only agents with `role == Supervisor` and matching
/// `factory_session` (via [`Agent::visible_to_factory_session`]) are considered.
/// Requires Active/Idle and a fresh heartbeat, then prefers registration recency.
pub fn resolve_owning_supervisor(
    agent_store: &dyn AgentStore,
    factory_session: Option<&str>,
) -> Option<OwningSupervisor> {
    let agents = agent_store.list(None).ok()?;
    best_supervisor(
        agents
            .into_iter()
            .filter(|a| a.role == AgentRole::Supervisor)
            .filter(|a| a.visible_to_factory_session(factory_session))
            .collect(),
    )
}

/// The supervisor row a relay should address among `candidates`.
fn best_supervisor(mut candidates: Vec<cas_types::Agent>) -> Option<OwningSupervisor> {
    candidates.retain(crate::supervisor_notices::is_live);
    if candidates.is_empty() {
        return None;
    }
    // Prefer Active/Idle over stale; then the SUCCESSOR identity; then stable
    // name order.
    //
    // cas-7787 (GH #160): the recency tiebreak is load-bearing, not cosmetic.
    // A supervisor whose Claude session restarts mid-factory-session
    // re-registers under the same pane name with a NEW agent id (in the
    // reported session, `smooth-octopus-84` ended up with four rows —
    // d3556091 from before the restart, then 3f2b69fa and ad32fcde registered
    // 157ms apart at 18:45:07). The old ordering broke that tie on `name` then
    // `id`, i.e. lexicographically on a UUID — an arbitrary coin flip that can
    // hand every subsequent relay to the identity the operator has already
    // walked away from. Ordering by registration recency makes the successor
    // session win deterministically, so a relay emitted after a restart is
    // addressed to the supervisor that actually exists.
    candidates.sort_by(|a, b| {
        use cas_types::AgentStatus;
        let rank = |s: &AgentStatus| match s {
            AgentStatus::Active => 0,
            AgentStatus::Idle => 1,
            _ => 2,
        };
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| b.registered_at.cmp(&a.registered_at))
            .then_with(|| b.last_heartbeat.cmp(&a.last_heartbeat))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let sup = &candidates[0];
    Some(OwningSupervisor {
        agent_id: sup.id.clone(),
        name: if sup.name.is_empty() {
            sup.id.clone()
        } else {
            sup.name.clone()
        },
    })
}

/// The supervisor a worker of `factory_session` reports to (GH #1171).
///
/// [`resolve_owning_supervisor`] needs a supervisor row stamped with the same
/// factory session. A live supervisor's row can lack that stamp: it registered
/// from a process without `CAS_FACTORY_SESSION`, or its session id moved on a
/// restart while a worker row kept the old one. A worker's `target=supervisor`
/// then failed, and its verification dispatch fell back to the worker itself,
/// while the supervisor was live and messaging it from the same clone.
///
/// The fallbacks keep resolution scoped to the worker's session, in order:
/// 1. the session's own metadata (`~/.cas/sessions/<session>.json`) names its
///    supervisor;
/// 2. the only live supervisor on the clone that carries no factory session.
///
/// A supervisor stamped with another session is never chosen.
pub fn resolve_worker_supervisor(
    agent_store: &dyn AgentStore,
    factory_session: Option<&str>,
) -> Option<OwningSupervisor> {
    resolve_worker_supervisor_from_agents(&agent_store.list(None).ok()?, factory_session).ok()
}

/// Resolve and diagnose one registry snapshot. Status alone is not liveness;
/// stale owners and competing pane names cannot authorize a different factory.
pub(crate) fn resolve_worker_supervisor_from_agents(
    agents: &[cas_types::Agent],
    factory_session: Option<&str>,
) -> Result<OwningSupervisor, &'static str> {
    let supervisors: Vec<_> = agents.iter()
        .filter(|a| a.role == AgentRole::Supervisor)
        .collect();
    // Direct snapshot callers (including MCP messages) need the same legacy
    // None lookup as resolve_owning_supervisor, not just the store wrapper.
    let Some(session) = factory_session else {
        return best_supervisor(supervisors.into_iter().cloned().collect())
            .ok_or("owner_unavailable");
    };
    let session = Some(session.trim()).filter(|s| !s.is_empty())
        .ok_or("no_factory_session")?;
    let select = |candidates: Vec<cas_types::Agent>| -> Result<OwningSupervisor, &'static str> {
        let live: Vec<_> = candidates.into_iter().filter(crate::supervisor_notices::is_live).collect();
        let names: std::collections::HashSet<_> = live.iter()
            .map(|a| if a.name.is_empty() { &a.id } else { &a.name }).collect();
        if names.len() > 1 { return Err("ambiguous_owner"); }
        best_supervisor(live).ok_or("owner_unavailable")
    };
    let scoped: Vec<_> = supervisors.iter()
        .filter(|a| a.factory_session.as_deref() == Some(session))
        .map(|a| (*a).clone()).collect();
    if !scoped.is_empty() {
        return select(scoped);
    }
    if let Some(name) = session_metadata_supervisor_name(session)
    {
        let named: Vec<_> = supervisors.iter().filter(|a| a.name == name
            && a.factory_session.as_deref().is_none_or(|s| s.trim().is_empty() || s == session))
            .map(|a| (*a).clone()).collect();
        if !named.is_empty() { return select(named); }
    }
    let sessionless_live: Vec<cas_types::Agent> = supervisors
        .into_iter()
        .filter(|a| {
            a.factory_session
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        })
        .filter(|a| crate::supervisor_notices::is_live(a))
        .cloned()
        .collect();
    if !sessionless_live.is_empty() {
        return select(sessionless_live);
    }
    Err("no_session_owner")
}

/// Owner notices may cross local supervisor sessions; worker operations may not.
pub(crate) fn resolve_notice_recipient(
    agent_store: &dyn AgentStore,
    session: Option<&str>,
) -> crate::supervisor_notices::Recipient {
    if let Some(owner) = resolve_owning_supervisor(agent_store, session)
        && let Ok(agent) = agent_store.get(&owner.agent_id)
    {
        return crate::supervisor_notices::Recipient::agent(&agent);
    }
    let agents = agent_store.list(None).unwrap_or_default();
    let name = session.and_then(session_metadata_supervisor_name);
    crate::supervisor_notices::resolve(&agents, name.as_deref(), session)
}

fn lifecycle_notice_owner(
    agents: &dyn AgentStore,
    session: Option<&str>,
) -> Option<(OwningSupervisor, crate::supervisor_notices::Recipient)> {
    lifecycle_owner_or_successor(agents, session, None)
}

fn lifecycle_owner_or_successor(
    agents: &dyn AgentStore,
    session: Option<&str>,
    saved_name: Option<&str>,
) -> Option<(OwningSupervisor, crate::supervisor_notices::Recipient)> {
    let owner = resolve_worker_supervisor(agents, session).or_else(|| {
        let registered = agents.list(None).ok()?;
        let name = saved_name
            .map(str::to_string)
            .or_else(|| session.and_then(session_metadata_supervisor_name))
            .or_else(|| {
                registered
                    .iter()
                    .filter(|a| {
                        a.role == AgentRole::Supervisor && a.factory_session.as_deref() == session
                    })
                    .max_by_key(|a| a.registered_at)
                    .map(|a| a.name.clone())
            })?;
        best_supervisor(registered.into_iter().filter(|a| a.name == name).collect())
    })?;
    let recipient = crate::supervisor_notices::Recipient::agent(&agents.get(&owner.agent_id).ok()?);
    Some((owner, recipient))
}

/// The supervisor name a factory session's metadata file records, if any.
fn session_metadata_supervisor_name(session: &str) -> Option<String> {
    // The session id comes from the agent registry; never let it name a path
    // outside the sessions directory.
    if session.contains('/') || session.contains('\\') || session.contains("..") {
        return None;
    }
    let text = std::fs::read_to_string(crate::ui::factory::metadata_path(session)).ok()?;
    let metadata: serde_json::Value = serde_json::from_str(&text).ok()?;
    metadata
        .get("supervisor")?
        .get("name")?
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Resolve the factory session represented by a lifecycle actor.
///
/// Factory workers sometimes reach the MCP server through a shared clone
/// without `CAS_FACTORY_SESSION` in the child environment. The actor is still
/// persisted in the agent registry, so prefer its registered session (and the
/// current `CAS_AGENT_NAME`/`CAS_AGENT_ID` identities) over ambient process
/// state. The environment session remains a compatibility fallback for legacy
/// callers and direct unit-test emitters.
pub(crate) fn resolve_lifecycle_factory_session(
    agent_store: &dyn AgentStore,
    actor: &str,
) -> Option<String> {
    let agents = agent_store.list(None).unwrap_or_default();
    let mut identities = Vec::with_capacity(3);
    if !actor.trim().is_empty() && !actor.eq_ignore_ascii_case("unknown") {
        identities.push(actor.trim().to_string());
    }
    for variable in ["CAS_AGENT_NAME", "CAS_AGENT_ID"] {
        if let Ok(identity) = std::env::var(variable)
            && !identity.trim().is_empty()
            && !identities
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(identity.trim()))
        {
            identities.push(identity.trim().to_string());
        }
    }

    for identity in identities {
        if let Some(agent) = agents
            .iter()
            .find(|agent| agent.id.eq_ignore_ascii_case(&identity) || agent.name.eq_ignore_ascii_case(&identity))
            && let Some(session) = agent
                .factory_session
                .as_deref()
                .filter(|session| !session.trim().is_empty())
        {
            return Some(session.to_string());
        }
    }

    std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty())
}

fn build_prompt_body(
    kind: LifecycleTransition,
    task_id: &str,
    task_title: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    actor: &str,
    reason: Option<&str>,
    notification_id: i64,
    factory_session: Option<&str>,
    occurrence_id: &str,
    branch_tip: Option<&str>,
) -> String {
    let branch_tip_attribute = if matches!(
        kind,
        LifecycleTransition::AwaitingMerge | LifecycleTransition::CloseRejected
    ) {
        branch_tip
            .filter(|tip| !tip.trim().is_empty())
            .map(|tip| {
                format!(
                    " branch_tip=\"{}\"",
                    crate::prompt_revalidation::xml_attribute_value(tip)
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    format!(
        "<task-lifecycle transition=\"{}\" task_id=\"{}\" old=\"{}\" new=\"{}\" actor=\"{}\" \
         notification_id=\"{}\" occurrence=\"{}\"{branch_tip_attribute}>\n\
         Task {} — {}\n\
         {}{}\
         </task-lifecycle>",
        kind.as_event_type(),
        task_id,
        old_status,
        new_status,
        actor,
        notification_id,
        occurrence_id,
        task_id,
        task_title,
        reason.map(|r| format!("Reason: {r}\n")).unwrap_or_default(),
        factory_session
            .map(|s| format!("Session: {s}\n"))
            .unwrap_or_default(),
    )
}

/// Emit one lifecycle transition to the owning supervisor (outbox workflow).
///
/// 1. **Durable:** `supervisor_queue.notify_idempotent` keyed by occurrence identity
/// 2. **Prompt:** if not yet marked `prompt_delivered`, enqueue to prompt_queue then stamp
///
/// Replaying the same occurrence after a prompt failure retries prompt delivery and
/// stamps delivery exactly once. Distinct occurrences (different `occurrence_id`) always
/// create distinct durable rows.
///
/// Task mutation must already have succeeded. Callers must surface errors with
/// [`lifecycle_push_failure_message`] — never claim the original task op retry is safe.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn emit_task_lifecycle_transition(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: Option<&dyn PromptQueueStore>,
    agent_store: &dyn AgentStore,
    task_id: &str,
    task_title: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    actor: &str,
    reason: Option<&str>,
    kind: LifecycleTransition,
    occurrence_id: &str,
) -> Result<LifecyclePushResult, String> {
    emit_task_lifecycle_transition_with_branch_tip(
        supervisor_queue,
        prompt_queue,
        agent_store,
        task_id,
        task_title,
        old_status,
        new_status,
        actor,
        reason,
        kind,
        occurrence_id,
        None,
    )
}

/// Emit a lifecycle relay with the merge boundary it describes. Parked
/// transitions need this extra identity because `AwaitingMerge` is reusable
/// after a supervisor requests changes.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub fn emit_task_lifecycle_transition_with_branch_tip(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: Option<&dyn PromptQueueStore>,
    agent_store: &dyn AgentStore,
    task_id: &str,
    task_title: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    actor: &str,
    reason: Option<&str>,
    kind: LifecycleTransition,
    occurrence_id: &str,
    branch_tip: Option<&str>,
) -> Result<LifecyclePushResult, String> {
    emit_task_lifecycle_transition_in_project(
        supervisor_queue, prompt_queue, agent_store, task_id, task_title,
        old_status, new_status, actor, reason, kind, occurrence_id, branch_tip, None, false,
    )
}

#[allow(clippy::too_many_arguments)]
// gate[N-25 notice]: Supervisor lifecycle pushes (closed, ready, started, blocked)
fn emit_task_lifecycle_transition_in_project(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: Option<&dyn PromptQueueStore>,
    agent_store: &dyn AgentStore,
    task_id: &str,
    task_title: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    actor: &str,
    reason: Option<&str>,
    kind: LifecycleTransition,
    occurrence_id: &str,
    branch_tip: Option<&str>,
    cas_dir: Option<&Path>,
    escalation: bool,
) -> Result<LifecyclePushResult, String> {
    let factory_session = resolve_lifecycle_factory_session(agent_store, actor);
    if let Some(root) = cas_dir
        && let Some(task) = crate::store::open_task_store_local(root).ok().and_then(|tasks| tasks.get(task_id).ok())
        && let Some(worker) = crate::cloud::peer_mailbox::train_parks::host_worker(root,&task)
        && (worker.id == actor || worker.name == actor)
    {
        use crate::cloud::peer_mailbox::{self,PeerScope,PeerSend};
        // Ready is sealed and sent only after the park has released its lease.
        if kind == LifecycleTransition::AwaitingMerge { return Ok(LifecyclePushResult::NoSupervisor); }
        if task.status != new_status { return Ok(LifecyclePushResult::Superseded); }
        let (recipient,label) = peer_mailbox::owned_route(root,&worker,"supervisor")?
            .ok_or("Worker host has no current train owner route")?;
        let key = transition_key(task_id,old_status,new_status,factory_session.as_deref(),kind,occurrence_id);
        let prompt = build_prompt_body(kind,task_id,task_title,old_status,new_status,actor,reason,0,
            factory_session.as_deref(),occurrence_id,branch_tip);
        let message = PeerSend {
            project_id:crate::cloud::resolve_canonical_id(root).ok_or("Project has no canonical identity")?,
            sender_agent_id:worker.id, recipient_agent_id:recipient,
            body:peer_mailbox::attach_message_intent(&prompt,Some(if kind.wakes_idle_supervisor() { "blocker" } else { "quiet" }),false)?,
            summary:Some(format!("{}: {task_id}",kind.as_event_type())), in_reply_to:None,
            dedupe_key:key, scope:PeerScope::Project, recipient_project_id:None,
        };
        return peer_mailbox::enqueue_notice(root,message,&label)
            .map(|notification_id| LifecyclePushResult::Enqueued { notification_id });
    }
    let Some((supervisor, recipient)) =
        lifecycle_notice_owner(agent_store, factory_session.as_deref())
    else {
        return Ok(LifecyclePushResult::NoSupervisor);
    };

    let verification_wait = !escalation && kind == LifecycleTransition::Blocked && cas_dir.is_some_and(|root| {
        owned_verification_wait(root, task_id, &recipient.id).is_some()
    });
    let answered_blocker = !escalation && kind == LifecycleTransition::Blocked && cas_dir.is_some_and(|root| {
        super::super::block_hold::answered_blocker_wait(root, task_id, &recipient.id).is_some()
    });

    let key = if kind == LifecycleTransition::Blocked && let Some(root) = cas_dir {
        let task = crate::store::open_task_store_local(root).map_err(|e| e.to_string())?
            .get(task_id).map_err(|e| e.to_string())?;
        // Resume clears the hold. Recomputing its episode from an old status
        // event would create a second notice about an already-delivered blocker.
        if task.status != TaskStatus::Blocked {
            return Ok(LifecyclePushResult::Superseded);
        }
        let (_, episode) = super::super::block_hold::alert_episode(root, &task)?;
        format!("{task_id}:blocked-episode:{}:{}:{episode}:{}", factory_session.as_deref().unwrap_or(""), recipient.id,
            if escalation { "deadline" } else { "initial" })
    } else {
        transition_key(task_id, old_status, new_status, factory_session.as_deref(), kind, occurrence_id)
    };
    // Quiet refreshes only read completed episodes; they must not take a
    // SQLite writer transaction every two seconds for an unchanged wait.
    if kind == LifecycleTransition::Blocked && cas_dir.is_some()
        && let Some(row) = supervisor_queue.get_by_transition_key(&key).map_err(|e| e.to_string())?
        && row.prompt_delivered_at.is_some()
    {
        return Ok(LifecyclePushResult::AlreadyComplete { notification_id: row.id });
    }
    let now = Utc::now();
    let payload = json!({
        "task_id": task_id,
        "title": task_title,
        "old_status": old_status.to_string(),
        "new_status": new_status.to_string(),
        "actor": actor,
        "reason": reason,
        "transition": kind.as_event_type(),
        "factory_session": factory_session,
        "supervisor_id": supervisor.agent_id,
        "supervisor_name": supervisor.name,
        "recipient_target": recipient.name,
        "recipient_factory_session": recipient.session,
        "occurrence_id": occurrence_id,
        "branch_tip": branch_tip,
        "verification_wait": verification_wait,
        "answered_blocker": answered_blocker,
        "transition_key": key,
        "timestamp": now.to_rfc3339(),
    })
    .to_string();

    // Durable path keys by agent id so queue_poll / worker_died conventions match.
    let result = supervisor_queue
        .notify_idempotent(
            &supervisor.agent_id,
            "task_lifecycle",
            &payload,
            kind.priority(),
            &key,
        )
        .map_err(|e| format!("supervisor_queue write failed: {e}"))?;

    let (notification_id, already_existed, prompt_already_delivered) = match result {
        NotifyIdempotentResult::Created(id) => (id, false, false),
        NotifyIdempotentResult::AlreadyExists {
            id,
            prompt_delivered,
        } => (id, true, prompt_delivered),
    };

    // Fully complete occurrence — no side effects.
    if prompt_already_delivered {
        return Ok(LifecyclePushResult::AlreadyComplete { notification_id });
    }

    // Episode retries can arrive with newer activity timestamps. Recover the
    // original payload rather than changing the envelope under its durable key.
    if already_existed && kind == LifecycleTransition::Blocked && cas_dir.is_some() {
        let notification = supervisor_queue.get(notification_id).map_err(|e| e.to_string())?
            .ok_or_else(|| format!("missing lifecycle outbox row {notification_id}"))?;
        let pq = prompt_queue.ok_or_else(|| "prompt_queue unavailable; lifecycle outbox remains pending".to_string())?;
        return deliver_lifecycle_outbox_row_with_agents(supervisor_queue, pq, &notification, Some(agent_store));
    }

    // The owning supervisor already knows about lifecycle mutations they performed.
    // Keep the durable row for audit/history, but complete its outbox state without
    // injecting a prompt that would wake the same supervisor for its own action.
    // `supervisor` is resolved within the current factory session above, so a
    // sibling factory's supervisor does not qualify for suppression.
    let actor_is_owning_supervisor = actor == supervisor.agent_id || actor == supervisor.name;
    if actor_is_owning_supervisor {
        supervisor_queue
            .mark_prompt_delivered(notification_id)
            .map_err(|e| {
                format!(
                    "failed to stamp self-actor lifecycle notification as delivered \
                     (notification_id={notification_id}, transition_key={key}): {e}"
                )
            })?;
        return if already_existed {
            Ok(LifecyclePushResult::Recovered { notification_id })
        } else {
            Ok(LifecyclePushResult::Enqueued { notification_id })
        };
    }

    // cas-ecff: with an owning supervisor, prompt delivery store is required.
    // Missing/failed open must leave durable pending (no stamp) and surface repair.
    let Some(pq) = prompt_queue else {
        record_outbox_hold(supervisor_queue, notification_id, "prompt_queue unavailable");
        return Err(format!(
            "prompt_queue unavailable after durable enqueue \
             (notification_id={notification_id}, transition_key={key}); \
             durable event left pending (prompt_delivered_at unmarked). \
             No caller action: the factory daemon's outbox drain \
             (drain_lifecycle_outbox) re-delivers it once prompt_queue is available"
        ));
    };

    deliver_prompt_for_notification(
        supervisor_queue,
        pq,
        notification_id,
        &key,
        kind,
        task_id,
        task_title,
        old_status,
        new_status,
        actor,
        reason,
        factory_session.as_deref(),
        occurrence_id,
        branch_tip,
        &recipient.name,
        recipient.session.as_deref(),
        verification_wait,
    )
    .map_err(|error| error.to_string())?;

    if already_existed {
        Ok(LifecyclePushResult::Recovered { notification_id })
    } else {
        Ok(LifecyclePushResult::Enqueued { notification_id })
    }
}

/// Recent unresolved dispatches use the daemon's expiry relay. Older active
/// waits retain the generic deadline alert instead of disappearing as history.
pub(crate) const EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS: i64 = 24;

/// Exact verification waits have their own action path: the dispatch relay
/// owns expiry (including close-persisted timeouts), and an approved verdict
/// hands remaining close recovery to its supervisor.
/// Other verdicts, owners and independent holds retain the blocker alert.
fn owned_verification_wait(
    root: &Path,
    task_id: &str,
    recipient: &str,
) -> Option<cas_types::VerificationDispatch> {
    let dispatch = cas_store::get_latest_verification_dispatch(root, task_id).ok().flatten()?;
    if dispatch.owner_agent_id != recipient
        || !super::super::block_hold::blocked_only_by_verification_wait(root, task_id, &dispatch.id)
    {
        return None;
    }
    let owned = match dispatch.state {
        cas_types::VerificationDispatchState::Pending
        | cas_types::VerificationDispatchState::Claimed
        | cas_types::VerificationDispatchState::TimedOut => true,
        cas_types::VerificationDispatchState::Resolved => {
            cas_store::get_verification_for_dispatch(root, &dispatch.id)
                .ok()
                .flatten()
                .is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::Approved)
        }
        _ => false,
    };
    owned.then_some(dispatch)
}

/// Reconcile the director's blocked/liveness signals with the lifecycle
/// outbox, never a direct prompt. The outbox is the durable episode memory:
/// one initial receipt and at most one escalation for other blockers. Exact
/// verification waits use their dispatch/supervisor recovery path instead. Runs on
/// the daemon's store lane; `now` is injectable.
// gate[W-41 watchdog]: Blocked-task alert reconcile
pub(crate) fn reconcile_blocked_task_alert(
    root: &Path,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let tasks = crate::store::open_task_store_local(root).map_err(|e| e.to_string())?;
    let task = tasks.get(task_id).map_err(|e| e.to_string())?;
    if task.status != TaskStatus::Blocked {
        return Ok(());
    }
    let Some(actor) = task.assignee.as_deref() else {
        return Ok(());
    };
    let agents = crate::store::open_agent_store(root).map_err(|e| e.to_string())?;
    let session = resolve_lifecycle_factory_session(agents.as_ref(), actor);
    let Some((_, recipient)) = lifecycle_notice_owner(agents.as_ref(), session.as_deref()) else {
        return Ok(());
    };
    let sq = open_supervisor_queue_store(root).map_err(|e| e.to_string())?;
    let pq = open_prompt_queue_store(root).map_err(|e| e.to_string())?;
    let (start, _) = super::super::block_hold::alert_episode(root, &task)?;
    let emit = |escalation: bool, reason: Option<&str>| {
        emit_task_lifecycle_transition_in_project(
            sq.as_ref(),
            Some(pq.as_ref()),
            agents.as_ref(),
            &task.id,
            &task.title,
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            actor,
            reason,
            LifecycleTransition::Blocked,
            &start.min(task.updated_at).to_rfc3339(),
            None,
            Some(root),
            escalation,
        )
    };
    emit(false, None)?;
    if let Some(dispatch) = owned_verification_wait(root, task_id, &recipient.id) {
        // Keep the initial receipt quiet. Unresolved and timed-out dispatches
        // share the expiry relay; approval gives the supervisor five minutes to
        // complete recovery before this episode's single deadline alert takes over.
        if dispatch.state == cas_types::VerificationDispatchState::Resolved
            && now >= dispatch.resolved_at.unwrap_or(dispatch.requested_at)
                + chrono::Duration::minutes(5)
        {
            // GH #2383: a held automatic close names the gate it recorded.
            let held = super::merge_close::no_delivery_close_hold(&task.notes, &dispatch.id)
                .map(|gate| format!("Verification was approved, but Cassy's automatic no-delivery close is held by: {gate} Resolve that gate, then finish its close."));
            let reason = if let Some(held) = held.as_deref() {
                held
            } else if task.deliverables.no_delivery_close_intent.as_ref()
                .is_some_and(|intent| intent.dispatch_id == dispatch.id)
            {
                "Verification was approved, but automatic no-delivery close is still held after five minutes; inspect the live assignment and holds, then finish its close."
            } else {
                "Verification was approved, but supervisor close recovery is still pending after five minutes; inspect the live task and finish its ordinary close. Do not ask the worker to retry."
            };
            emit(true, Some(reason))?;
        }
        if matches!(dispatch.state,
            cas_types::VerificationDispatchState::Pending
                | cas_types::VerificationDispatchState::Claimed
                | cas_types::VerificationDispatchState::TimedOut)
            && now >= dispatch.deadline_at
                + chrono::Duration::hours(EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS)
        {
            emit(true, Some(
                "Verification is overdue beyond the expiry relay window; inspect the live task, re-dispatch verification and finish its close.",
            ))?;
        }
        return Ok(());
    }
    if let Some(dependencies) = super::super::block_hold::recorded_dependency_wait(tasks.as_ref(), task_id, start) {
        if dependencies.iter().all(|dependency| matches!(dependency.status, TaskStatus::Closed | TaskStatus::Cancelled)) {
            let resolved = dependencies.iter().map(|dependency| format!("{} {}", dependency.id, dependency.status))
                .collect::<Vec<_>>().join(", ");
            emit(true, Some(&format!("Dependencies resolved: {resolved}; restart the blocked task when its hold is cleared.")))?;
        }
        return Ok(());
    }
    if super::super::block_hold::answered_blocker_wait(root, task_id, &recipient.id).is_some()
        || worker_owns_task_reminder(root, agents.as_ref(), actor, task_id, now)
    {
        return Ok(());
    }
    let mut deadline = start + chrono::Duration::minutes(5);
    if let Some(dispatch) =
        cas_store::get_latest_verification_dispatch(root, task_id).map_err(|e| e.to_string())?
        && super::super::block_hold::blocked_only_by_verification_wait(root, task_id, &dispatch.id)
    {
        deadline = if matches!(
            dispatch.state,
            cas_types::VerificationDispatchState::Pending
                | cas_types::VerificationDispatchState::Claimed
        ) {
            deadline.min(dispatch.deadline_at)
        } else {
            now
        };
    }
    if now >= deadline {
        emit(
            true,
            Some(
                "Blocker deadline reached or verification ended; inspect the live task and resolve its next step.",
            ),
        )?;
    }
    Ok(())
}

/// cas-d511: a blocked worker that holds its own live reminder for this task
/// has named its next wake, so the deadline escalation would only repeat the
/// initial receipt. Unreadable stores keep the escalation.
fn worker_owns_task_reminder(
    root: &Path,
    agents: &dyn cas_store::AgentStore,
    worker: &str,
    task_id: &str,
    now: DateTime<Utc>,
) -> bool {
    use cas_store::{ReminderStore, ReminderTriggerType};
    let Some(worker) = crate::mcp::tools::core::task::resolve_agent_identity(agents, worker) else {
        return false;
    };
    let Ok(reminders) = cas_store::SqliteReminderStore::open(root) else { return false };
    reminders.list_pending(&worker.id).is_ok_and(|pending| pending.iter().any(|reminder| {
        let ttl_start = match reminder.trigger_type {
            ReminderTriggerType::Time => reminder.trigger_at.unwrap_or(reminder.created_at),
            ReminderTriggerType::Event => reminder.created_at,
        };
        reminder.task_id.as_deref() == Some(task_id)
            && reminder.target_id == worker.id
            && (reminder.ttl_secs == 0
                || now.signed_duration_since(ttl_start).num_seconds() <= reminder.ttl_secs)
    }))
}

/// Source marker for the verification-dispatch handoff (cas-8725).
///
/// Deliberately NOT a `lifecycle-wake:` source: this row is not a task
/// lifecycle transition, and borrowing that prefix would make the lifecycle
/// wake's own corroboration rule mean two different things. The wake gate
/// classifies this row from its envelope and its Daemon origin stamp; the
/// source is for operators reading the queue.
pub const VERIFICATION_DISPATCH_SOURCE_PREFIX: &str = "verification-dispatch:";

/// Hand a just-created verification dispatch to the supervisor (cas-8725).
///
/// The close path already knows the dispatch id, its bound owner and its
/// deadline at the moment it refuses the close — so CAS emits the handoff
/// itself instead of printing instructions and hoping the worker relays them.
/// That relay is what measurably failed: the worker's hand-typed dispatch-id
/// message was free text, so it never woke the supervisor, and the close it
/// blocked stayed blocked until someone polled.
///
/// Stamped [`cas_store::QueueOrigin::Daemon`] because CAS composed every byte
/// of it. Idempotent on the dispatch id: a retried close for the same dispatch
/// re-uses the row rather than queueing a second copy.
// gate[N-14 notice]: VERIFICATION REQUIRED dispatch handoff
pub fn emit_verification_dispatch_handoff(
    cas_root: &Path,
    prompt_queue: &dyn PromptQueueStore,
    dispatch_id: &str,
    task_id: &str,
    owner_agent_id: &str,
    deadline: DateTime<Utc>,
    worker: &str,
    close_reason: Option<&str>,
    bound_head: Option<&str>,
    approved_verdict_id: Option<&str>,
) -> Result<(), String> {
    let reason_manifest = close_reason.filter(|reason| reason.len() > 400).and_then(|reason| {
        match crate::review_body::relay_evidence_manifest(cas_root, task_id, reason) {
            Ok(reference) => Some(reference),
            Err(error) => {
                tracing::warn!(%error, task_id, "dispatch manifest unavailable; retaining full reason");
                None
            },
        }
    });
    let body = crate::prompt_revalidation::verification_dispatch_envelope(
        dispatch_id,
        task_id,
        owner_agent_id,
        &deadline.to_rfc3339(),
        worker,
        reason_manifest.as_deref().or(close_reason),
        bound_head,
        approved_verdict_id,
    );
    let body = format!("{body}{}", crate::finding_triage::focus_brief(cas_root));
    let factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
    let source = format!("{VERIFICATION_DISPATCH_SOURCE_PREFIX}{dispatch_id}");
    let summary = format!("Verification required: {task_id} (dispatch {dispatch_id})");
    prompt_queue
        .enqueue_idempotent(
            &source,
            "supervisor",
            &body,
            factory_session.as_deref(),
            Some(&summary),
            Some(NotificationPriority::High),
            &source,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map(|_| ())
        .map_err(|error| format!("verification-dispatch handoff enqueue failed: {error}"))
}

/// Hand an existing candidate dispatch to its owning supervisor.
pub(crate) fn emit_candidate_verification_handoff(
    cas_root: &Path,
    queue: &dyn PromptQueueStore,
    dispatch: &cas_types::VerificationDispatch,
    worker: &str,
    reason: &str,
    retry: &str,
) -> Result<(), String> {
    let agents = crate::store::open_agent_store(cas_root).map_err(|error| error.to_string())?;
    let rows = agents.list(None).map_err(|error| error.to_string())?;
    let recipient = crate::supervisor_notices::resolve(&rows, Some(&dispatch.owner_agent_id), None);
    let body = crate::prompt_revalidation::candidate_verification_dispatch_envelope(dispatch, worker, reason, retry);
    let body = format!("{body}{}", crate::finding_triage::focus_brief(cas_root));
    if recipient.id == "operator" {
        return crate::supervisor_notices::enqueue(cas_root, &recipient, "candidate_verification_required", &body, &dispatch.id)
            .map_err(|error| error.to_string());
    }
    let source = format!("{VERIFICATION_DISPATCH_SOURCE_PREFIX}{}", dispatch.id);
    queue.enqueue_idempotent(
        &source, &recipient.name, &body, recipient.session.as_deref(),
        Some(&format!("Candidate verification required: {}", dispatch.task_id)),
        Some(NotificationPriority::High), &source, Some(&cas_store::QueueOrigin::Daemon),
    ).map_err(|error| error.to_string())?;
    crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(cas_root);
    Ok(())
}

/// Source prefix for independent-QA dispatch handoffs (cas-619f).
pub const QA_DISPATCH_SOURCE_PREFIX: &str = "qa-dispatch:";

/// cas-33fb: the stage a notice waits in while its durable row is not yet a
/// prompt, as it appears beside the recorded cause on the admitted prompt.
const OUTBOX_HOLD_STAGE: &str = "outbox_before_prompt_admission";

/// Keep why a pending outbox row could not be admitted, as one bounded line.
fn record_outbox_hold(supervisor_queue: &dyn SupervisorQueueStore, notification_id: i64, cause: &str) {
    let line = cause.split_whitespace().collect::<Vec<_>>().join(" ");
    let bounded: String = line.chars().take(200).collect();
    if let Err(error) = supervisor_queue.record_hold_cause(notification_id, &bounded) {
        tracing::warn!(notification_id, %error, "outbox hold cause not recorded");
    }
}

/// Idempotent prompt handoff + stamp for one durable notification (cas-ecff).
///
/// Uses `lifecycle-outbox:{notification_id}` as prompt_queue dedupe_key so a
/// successful enqueue followed by stamp failure cannot produce a second prompt
/// row on replay.
#[allow(clippy::too_many_arguments)]
fn deliver_prompt_for_notification(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    notification_id: i64,
    transition_key: &str,
    kind: LifecycleTransition,
    task_id: &str,
    task_title: &str,
    old_status: TaskStatus,
    new_status: TaskStatus,
    actor: &str,
    reason: Option<&str>,
    factory_session: Option<&str>,
    occurrence_id: &str,
    branch_tip: Option<&str>,
    recipient_target: &str,
    recipient_session: Option<&str>,
    quiet_blocked_wait: bool,
) -> Result<(), TaskLifecycleGateError> {
    let reject = |message: String| TaskLifecycleGateError::PromptDelivery { message };
    let mut body = build_prompt_body(
        kind,
        task_id,
        task_title,
        old_status,
        new_status,
        actor,
        reason,
        notification_id,
        factory_session,
        occurrence_id,
        branch_tip,
    );
    let mut summary = format!("{}: {} ({})", kind.as_event_type(), task_id, occurrence_id);
    if let Some(cause) = supervisor_queue.hold_cause(notification_id).ok().flatten() {
        summary.push_str(&format!(" [waiting_stage={OUTBOX_HOLD_STAGE} cause={cause}]"));
    }
    let source = if quiet_blocked_wait {
        body = format!("{}\n{body}", crate::supervisor_message_wakes::QUIET);
        format!("{LIFECYCLE_SOURCE_PREFIX}{notification_id}")
    } else {
        lifecycle_prompt_source(kind, notification_id)
    };
    let dedupe = lifecycle_prompt_dedupe_key(notification_id);

    prompt_queue
        .enqueue_idempotent(
            &source,
            recipient_target,
            &body,
            recipient_session,
            Some(&summary),
            Some(kind.priority()),
            &dedupe,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map_err(|e| {
            let message = format!(
                "prompt_queue write failed after durable enqueue: {e} \
                 (notification_id={notification_id}, transition_key={transition_key})"
            );
            record_outbox_hold(supervisor_queue, notification_id, &message);
            reject(message)
        })?;

    supervisor_queue
        .mark_prompt_delivered(notification_id)
        .map_err(|e| {
            reject(format!(
                "failed to stamp prompt_delivered_at for notification_id={notification_id} \
                 (prompt may already be enqueued under dedupe_key={dedupe}; \
                 drain_lifecycle_outbox is safe): {e}"
            ))
        })?;
    Ok(())
}

/// Required payload fields for truthful outbox recovery (cas-3a47).
///
/// Missing/malformed fields **fail closed** — never fabricate a transition or status.
fn require_payload_str<'a>(
    payload: &'a serde_json::Value,
    field: &str,
    notification_id: i64,
) -> Result<&'a str, String> {
    payload
        .get(field)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "incomplete lifecycle payload id={notification_id}: missing or empty required field `{field}` \
                 (row left pending; will not fabricate defaults)"
            )
        })
}

fn parse_lifecycle_kind(
    transition: &str,
    notification_id: i64,
) -> Result<LifecycleTransition, String> {
    match transition {
        "task_blocked" => Ok(LifecycleTransition::Blocked),
        "task_close_rejected" => Ok(LifecycleTransition::CloseRejected),
        "task_awaiting_merge" => Ok(LifecycleTransition::AwaitingMerge),
        "task_closed" => Ok(LifecycleTransition::Closed),
        other => Err(format!(
            "incomplete lifecycle payload id={notification_id}: unknown transition `{other}` \
             (row left pending; will not fabricate a transition)"
        )),
    }
}

fn parse_required_status(
    payload: &serde_json::Value,
    field: &str,
    notification_id: i64,
) -> Result<TaskStatus, String> {
    let s = require_payload_str(payload, field, notification_id)?;
    s.parse().map_err(|_| {
        format!(
            "incomplete lifecycle payload id={notification_id}: invalid {field}=`{s}` \
             (row left pending; will not fabricate Open/InProgress)"
        )
    })
}

/// Deliver prompt for a persisted durable outbox row (drain / restart recovery).
///
/// Fail-closed on corrupt/incomplete payloads (cas-3a47): leaves
/// `prompt_delivered_at` unmarked so a later fix can re-drain.
#[cfg(test)]
pub fn deliver_lifecycle_outbox_row(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    notification: &SupervisorNotification,
) -> Result<LifecyclePushResult, String> {
    deliver_lifecycle_outbox_row_with_agents(supervisor_queue, prompt_queue, notification, None)
}

fn deliver_lifecycle_outbox_row_with_agents(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    notification: &SupervisorNotification,
    agents: Option<&dyn AgentStore>,
) -> Result<LifecyclePushResult, String> {
    if notification.event_type != "task_lifecycle" {
        return Err(format!(
            "not a task_lifecycle row: event_type={}",
            notification.event_type
        ));
    }
    if notification.prompt_delivered_at.is_some() {
        return Ok(LifecyclePushResult::AlreadyComplete {
            notification_id: notification.id,
        });
    }

    let payload: serde_json::Value = serde_json::from_str(&notification.payload).map_err(|e| {
        format!(
            "corrupt lifecycle payload id={}: {e} (row left pending)",
            notification.id
        )
    })?;
    // cas-3e412: started/ready relays were retired; settle legacy pending rows
    // without prompting the supervisor.
    if matches!(
        payload.get("transition").and_then(|v| v.as_str()),
        Some("task_started" | "task_ready")
    ) {
        supervisor_queue
            .mark_prompt_delivered(notification.id)
            .map_err(|e| format!("settle retired lifecycle row id={}: {e}", notification.id))?;
        return Ok(LifecyclePushResult::AlreadyComplete {
            notification_id: notification.id,
        });
    }

    let task_id = require_payload_str(&payload, "task_id", notification.id)?;
    // title/actor may be empty string for legacy rows, but keys must be present as strings.
    let task_title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            format!(
                "incomplete lifecycle payload id={}: missing field `title` (row left pending)",
                notification.id
            )
        })?;
    let actor = require_payload_str(&payload, "actor", notification.id)?;
    let occurrence_id = require_payload_str(&payload, "occurrence_id", notification.id)?;
    let key = payload
        .get("transition_key")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or(notification
            .transition_key
            .as_deref()
            .filter(|s| !s.is_empty()))
        .ok_or_else(|| {
            format!(
                "incomplete lifecycle payload id={}: missing transition_key \
                 (row left pending)",
                notification.id
            )
        })?;
    let factory_session = payload.get("factory_session").and_then(|v| {
        // null is ok (non-factory); wrong type is not
        match v {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s.as_str()),
            _ => None,
        }
    });
    let reason = payload.get("reason").and_then(|v| v.as_str());
    let transition = require_payload_str(&payload, "transition", notification.id)?;
    let kind = parse_lifecycle_kind(transition, notification.id)?;
    let old_status = parse_required_status(&payload, "old_status", notification.id)?;
    let new_status = parse_required_status(&payload, "new_status", notification.id)?;
    let branch_tip = match payload.get("branch_tip") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(tip)) if !tip.is_empty() => Some(tip.as_str()),
        Some(_) => {
            return Err(format!(
                "incomplete lifecycle payload id={}: invalid `branch_tip` (row left pending)",
                notification.id
            ));
        }
    };

    // A pending durable row may outlive its saved destination. Resolve again
    // immediately before admitting the prompt, including legacy outbox rows.
    let recipient = match agents {
        Some(agents) => Some(
            lifecycle_owner_or_successor(
                agents,
                factory_session,
                payload.get("supervisor_name").and_then(|v| v.as_str()),
            )
            .map(|(_, recipient)| recipient)
            .ok_or_else(|| {
                format!(
                    "lifecycle owner unavailable id={} (row left pending)",
                    notification.id
                )
            })?,
        ),
        None => None,
    };
    deliver_prompt_for_notification(
        supervisor_queue,
        prompt_queue,
        notification.id,
        key,
        kind,
        task_id,
        task_title,
        old_status,
        new_status,
        actor,
        reason,
        factory_session,
        occurrence_id,
        branch_tip,
        recipient
            .as_ref()
            .map(|r| r.name.as_str())
            .unwrap_or_else(|| {
                payload
                    .get("recipient_target")
                    .and_then(|v| v.as_str())
                    .unwrap_or("supervisor")
            }),
        match recipient.as_ref() {
            Some(recipient) => recipient.session.as_deref(),
            None => match payload.get("recipient_factory_session") {
                Some(value) => value.as_str(),
                None => factory_session,
            },
        },
        payload.get("verification_wait").and_then(|value| value.as_bool()).unwrap_or(false)
            && kind == LifecycleTransition::Blocked
            && recipient.as_ref().is_none_or(|current| {
                payload.get("supervisor_id").and_then(|value| value.as_str()) == Some(current.id.as_str())
            }),
    )
    .map_err(|error| error.to_string())?;

    Ok(LifecyclePushResult::Recovered {
        notification_id: notification.id,
    })
}

/// Drain all pending lifecycle outbox rows (callable repair + daemon auto-drain).
///
/// Does **not** re-run task mutations. Safe after process restart.
#[cfg(test)]
pub fn drain_lifecycle_outbox(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    limit: usize,
) -> Result<LifecycleOutboxDrainReport, String> {
    drain_lifecycle_outbox_inner(supervisor_queue, prompt_queue, None, limit)
}

/// Production recovery rechecks liveness before enqueueing pending notices.
pub fn drain_lifecycle_outbox_with_agents(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    agents: &dyn AgentStore,
    limit: usize,
) -> Result<LifecycleOutboxDrainReport, String> {
    drain_lifecycle_outbox_inner(supervisor_queue, prompt_queue, Some(agents), limit)
}

fn drain_lifecycle_outbox_inner(
    supervisor_queue: &dyn SupervisorQueueStore,
    prompt_queue: &dyn PromptQueueStore,
    agents: Option<&dyn AgentStore>,
    limit: usize,
) -> Result<LifecycleOutboxDrainReport, String> {
    let pending = supervisor_queue
        .list_pending_lifecycle_outbox(limit)
        .map_err(|e| format!("list pending lifecycle outbox: {e}"))?;

    let mut report = LifecycleOutboxDrainReport {
        attempted: pending.len(),
        ..Default::default()
    };

    for n in pending {
        match deliver_lifecycle_outbox_row_with_agents(supervisor_queue, prompt_queue, &n, agents) {
            Ok(LifecyclePushResult::Recovered { .. })
            | Ok(LifecyclePushResult::Enqueued { .. }) => {
                report.recovered += 1;
            }
            Ok(LifecyclePushResult::AlreadyComplete { .. }) => {
                report.already_complete += 1;
            }
            Ok(result @ (LifecyclePushResult::NoSupervisor | LifecyclePushResult::Superseded)) => {
                report.failed += 1;
                report
                    .errors
                    .push(format!("id={}: unexpected {result:?} during drain", n.id));
            }
            Err(e) => {
                record_outbox_hold(supervisor_queue, n.id, &e);
                report.failed += 1;
                report.errors.push(format!("id={}: {e}", n.id));
            }
        }
    }
    Ok(report)
}

impl CasCore {
    /// Push a lifecycle transition after a successful task mutation
    /// (cas-062d / cas-17e4 / cas-ecff).
    ///
    /// `occurrence_id` must identify this mutation (typically
    /// [`occurrence_from_updated_at`] of the post-write `updated_at`).
    ///
    /// When an owning supervisor exists, prompt_queue **must** open successfully;
    /// open failure surfaces after durable insert without stamping delivered.
    /// Returns `Err` when durable write or prompt outbox step fails — callers must
    /// surface via [`lifecycle_push_failure_message`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_task_lifecycle(
        &self,
        task_id: &str,
        task_title: &str,
        old_status: TaskStatus,
        new_status: TaskStatus,
        actor: &str,
        reason: Option<&str>,
        kind: LifecycleTransition,
        occurrence_id: &str,
    ) -> Result<LifecyclePushResult, String> {
        self.push_task_lifecycle_with_branch_tip(
            task_id,
            task_title,
            old_status,
            new_status,
            actor,
            reason,
            kind,
            occurrence_id,
            None,
        )
    }

    /// Push a lifecycle transition with the merge boundary represented by the
    /// relay. The branch tip is optional for legacy/non-merge transitions.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_task_lifecycle_with_branch_tip(
        &self,
        task_id: &str,
        task_title: &str,
        old_status: TaskStatus,
        new_status: TaskStatus,
        actor: &str,
        reason: Option<&str>,
        kind: LifecycleTransition,
        occurrence_id: &str,
        branch_tip: Option<&str>,
    ) -> Result<LifecyclePushResult, String> {
        let agent_store = self
            .open_agent_store()
            .map_err(|e| format!("agent store: {e}"))?;
        let sq = open_supervisor_queue_store(&self.cas_root)
            .map_err(|e| format!("supervisor_queue open: {e}"))?;
        // Open is fallible: pass None so emit leaves durable pending when a
        // supervisor exists. Never map open-fail to "skip prompt and stamp success".
        let pq_open = open_prompt_queue_store(&self.cas_root);
        let open_err = pq_open.as_ref().err().map(|e| e.to_string());
        let pq_store = pq_open.ok();
        let pq = pq_store
            .as_ref()
            .map(|a| a.as_ref() as &dyn PromptQueueStore);
        match emit_task_lifecycle_transition_in_project(
            sq.as_ref(),
            pq,
            agent_store.as_ref(),
            task_id,
            task_title,
            old_status,
            new_status,
            actor,
            reason,
            kind,
            occurrence_id,
            branch_tip,
            Some(&self.cas_root),
            false,
        ) {
            Err(e) if e.contains("prompt_queue unavailable") => {
                if let Some(open_err) = open_err {
                    Err(format!("{e}; open error: {open_err}"))
                } else {
                    Err(e)
                }
            }
            other => other,
        }
    }

    /// Callable repair: drain pending lifecycle outbox to exactly-once prompt delivery.
    ///
    /// Safe after process restart. Factory daemon also invokes this automatically.
    pub fn drain_lifecycle_outbox(&self) -> Result<LifecycleOutboxDrainReport, String> {
        let sq = open_supervisor_queue_store(&self.cas_root)
            .map_err(|e| format!("supervisor_queue open: {e}"))?;
        let pq = open_prompt_queue_store(&self.cas_root)
            .map_err(|e| format!("prompt_queue open: {e}"))?;
        let agents = self
            .open_agent_store()
            .map_err(|e| format!("agent registry open: {e}"))?;
        drain_lifecycle_outbox_with_agents(sq.as_ref(), pq.as_ref(), agents.as_ref(), 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestEnvGuard;
    use cas_store::{
        PromptQueueStore, SpawnQueueStore, SqliteAgentStore, SqlitePromptQueueStore,
        SqliteSpawnQueueStore, SqliteSupervisorQueueStore, SupervisorQueueStore, TaskStore,
    };
    use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};
    use tempfile::TempDir;

    // cas-acb4: `CAS_FACTORY_SESSION` mutations here go through `TestEnvGuard`,
    // which owns the same process-wide lock the old local `env_lock()` helper
    // took AND restores every variable on drop, including during unwind. Do not
    // reintroduce a bare lock + manual save/restore pair: a panic between the
    // set and the restore leaked the session into every later test in this
    // binary, and the tests that then failed were in unrelated modules.

    #[test]
    fn transition_key_includes_session_and_occurrence() {
        let a = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("sess-a"),
            LifecycleTransition::Closed,
            "occ-1",
        );
        let b = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("sess-b"),
            LifecycleTransition::Closed,
            "occ-1",
        );
        let c = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("sess-a"),
            LifecycleTransition::Closed,
            "occ-2",
        );
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.contains("sess-a"));
        assert!(a.contains("occ-1"));
    }

    #[test]
    fn transition_key_stable_for_same_occurrence() {
        let a = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("s"),
            LifecycleTransition::Closed,
            "t1",
        );
        let b = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("s"),
            LifecycleTransition::Closed,
            "t1",
        );
        assert_eq!(a, b);
    }

    #[test]
    fn two_start_cycles_get_distinct_keys() {
        let start1 = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("s"),
            LifecycleTransition::Closed,
            "t-start-1",
        );
        let start2 = transition_key(
            "cas-1",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            Some("s"),
            LifecycleTransition::Closed,
            "t-start-2",
        );
        assert_ne!(start1, start2);
    }

    #[test]
    fn event_types_are_stable_strings() {
        assert_eq!(LifecycleTransition::Blocked.as_event_type(), "task_blocked");
        assert_eq!(
            LifecycleTransition::CloseRejected.as_event_type(),
            "task_close_rejected"
        );
        assert_eq!(
            LifecycleTransition::AwaitingMerge.as_event_type(),
            "task_awaiting_merge"
        );
        assert_eq!(LifecycleTransition::Closed.as_event_type(), "task_closed");
    }

    /// cas-f02b (GH #101): the transitions that park a worker behind supervisor
    /// action are exactly the ones marked as action wakes by the producer.
    #[test]
    fn only_parked_transitions_use_the_action_wake_marker() {
        assert!(LifecycleTransition::AwaitingMerge.wakes_idle_supervisor());
        assert!(LifecycleTransition::CloseRejected.wakes_idle_supervisor());
        assert!(LifecycleTransition::Blocked.wakes_idle_supervisor());
        assert!(!LifecycleTransition::Closed.wakes_idle_supervisor());
    }

    /// cas-f02b: wake eligibility travels on the row's `source`, so the daemon
    /// never has to sniff prompt text — and a row replayed by the outbox drain
    /// carries the same eligibility as the original.
    #[test]
    fn lifecycle_prompt_source_encodes_wake_eligibility() {
        let wake = lifecycle_prompt_source(LifecycleTransition::AwaitingMerge, 7);
        assert_eq!(wake, "lifecycle-wake:7");
        assert!(is_lifecycle_wake_source(&wake));

        let fyi = lifecycle_prompt_source(LifecycleTransition::Closed, 7);
        assert_eq!(fyi, "lifecycle:7");
        assert!(!is_lifecycle_wake_source(&fyi));
        // The non-waking form must not be a prefix-match false positive.
        assert!(!is_lifecycle_wake_source("lifecycle:70"));
    }

    #[test]
    fn auto_unblock_wakes_fresh_idle_assignee_once_and_records_note() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-wake")]);
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        let mut worker = agent_in_session(
            "worker-auto-id",
            "quiet-worker",
            AgentRole::Worker,
            "sess-auto-wake",
        );
        worker.status = AgentStatus::Idle;
        agents.register(&worker).unwrap();

        let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-auto-wake".into(), "Wake me after blocker close".into());
        task.status = TaskStatus::Blocked;
        task.assignee = Some("quiet-worker".into());
        task_store.add(&task).unwrap();

        let result = queue_auto_unblock_worker_wake(
            temp.path(),
            &task,
            "cas-blocker",
            "unblock-occurrence-1",
        )
        .unwrap();
        assert!(matches!(result, AutoUnblockWakeResult::Queued { .. }));

        // A repeated attempt represents a replay of the same unblock event;
        // the idempotent queue row is the only prompt.
        queue_auto_unblock_worker_wake(temp.path(), &task, "cas-blocker", "unblock-occurrence-1")
            .unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, "supervisor");
        assert_eq!(rows[0].target, "quiet-worker");
        assert!(!rows[0].urgent);
        assert_eq!(
            rows[0].prompt,
            "Task cas-auto-wake is now unblocked (blocker cas-blocker closed): run task start id=cas-auto-wake"
        );
        assert!(
            task_store
                .get("cas-auto-wake")
                .unwrap()
                .notes
                .contains("Auto-unblock wake queued for worker 'quiet-worker'")
        );
    }

    #[test]
    fn merged_worker_notices_wait_for_next_turn_without_a_wake() {
        use cas_store::HookDrain;
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-merge-notices")]);
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents.register(&agent_in_session(
            "merge-worker-id", "merge-worker", AgentRole::Worker, "sess-merge-notices",
        )).unwrap();
        let mut task = Task::new("cas-merge-notice".into(), "merged delivery".into());
        task.assignee = Some("merge-worker".into());
        let parked = queue_merged_lane_parked_notice(temp.path(), &task, "delivery-tip", "merge-tip")
            .unwrap().unwrap();
        let closed = queue_cassy_merge_close_notice(temp.path(), &task, "merge-tip").unwrap().unwrap();
        assert_eq!(queue_cassy_merge_close_notice(temp.path(), &task, "merge-tip").unwrap(), Some(closed));
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert!(queue.peek_for_targets(&["merge-worker"], Some("sess-merge-notices"), 10).unwrap().is_empty(),
            "merged/parked facts must never reach worker wake transport");
        assert!(queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
            HookDrain::Unseen, 10, 10000).unwrap().rows.is_empty());
        let digest = queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
            HookDrain::NoticeDigest, 10, 0).unwrap().rows;
        assert!(digest.is_empty());
        let named = queue.poll_named_for_recipient("merge-worker", Some("sess-merge-notices"), &[parked, closed]).unwrap();
        assert_eq!(named.iter().map(|row| row.id).collect::<Vec<_>>(), vec![parked, closed]);
        let parked_notice = named.iter().find(|row| row.id == parked).unwrap();
        // pin: the worker reading this notice must distinguish cached-ref provenance from a live push receipt.
        assert!(parked_notice.prompt.contains("cached origin refs") && !parked_notice.prompt.contains("your pushed tip"),
            "the notice must name the cached publication evidence: {}", parked_notice.prompt);
        for row in &named {
            assert!(row.prompt.contains(&task.id) && row.prompt.contains("merge-tip"),
                "the next turn must retain task and merge evidence");
        }
        assert!(queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
            HookDrain::NoticeDigest, 10, 0).unwrap().rows.is_empty(), "digest is shown once");
        let rejected = queue_rejected_merge_reopen_notice(temp.path(), &task, "verdict", "fix the regression")
            .unwrap().unwrap();
        assert_eq!(queue.peek_for_targets(&["merge-worker"], Some("sess-merge-notices"), 10).unwrap()
            .iter().map(|row| row.id).collect::<Vec<_>>(), vec![rejected], "findings still wake the worker");
    }

    #[tokio::test]
    async fn approved_no_delivery_alert_explains_held_auto_close_cas_26d0() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-held"), ("CAS_AGENT_ROLE", "supervisor")]);
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let agents = crate::store::open_agent_store(root).unwrap();
        for (id, role) in [("sup", AgentRole::Supervisor), ("worker", AgentRole::Worker)] {
            agents.register(&agent_in_session(id, id, role, "sess-held")).unwrap();
        }
        let tasks = crate::store::open_task_store_local(root).unwrap();
        let mut task = Task::new("cas-held-842d".into(), "Held no-delivery close".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("worker".into());
        tasks.add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch(root, &task.id, "worker", "sup",
            Utc::now() + chrono::Duration::minutes(10)).unwrap();
        task.status = TaskStatus::Blocked;
        task.pending_verification = true;
        task.notes = format!("[{}] 🚫 BLOCKER {}", Utc::now().format("%Y-%m-%d %H:%M"),
            crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id));
        task.deliverables.no_delivery_close_intent = Some(cas_types::NoDeliveryCloseIntent {
            dispatch_id:dispatch.id.clone(), reason:"No source change".into(), assignee:Some("previous-worker".into()), no_code_proof: None,
        });
        tasks.update(&task).unwrap();
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing("sup".into());
        let response = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(
            serde_json::from_value(json!({"task_id":task.id, "dispatch_id":dispatch.id,
                "status":"approved", "summary":"No delivery reviewed"})).unwrap())).await.unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Blocked);
        let current = cas_store::get_verification_dispatch(root, &dispatch.id).unwrap();
        reconcile_blocked_task_alert(root, &task.id, current.resolved_at.unwrap() + chrono::Duration::minutes(5)).unwrap();
        let rows = crate::store::open_prompt_queue_store(root).unwrap().peek_all(50).unwrap();
        let alerts = rows.iter().filter(|row| row.source.starts_with(LIFECYCLE_WAKE_SOURCE_PREFIX)).collect::<Vec<_>>();
        assert_eq!(alerts.len(), 1, "{rows:?}");
        // pin: no-delivery approval finishes close automatically; a hold requires supervisor repair, never a worker retry.
        assert!(alerts[0].prompt.contains("no-delivery") && !alerts[0].prompt.contains("worker has not retried close"),
            "held auto-close must name the action its supervisor owns: {}", alerts[0].prompt);
        // GH #2383: the alert relays the exact gate the held close recorded.
        let notes = tasks.get(&task.id).unwrap().notes;
        let gate = super::super::merge_close::no_delivery_close_hold(&notes, &dispatch.id).expect("held close records its gate");
        assert!(alerts[0].prompt.contains(gate), "{}", alerts[0].prompt);
    }

    #[test]
    fn approved_verification_recovery_keeps_owner_and_independent_holds_cas_abb0() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "foreign-session")]);
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        let mut owner = agent_in_session("owner-id", "owner", AgentRole::Supervisor, "owner-session");
        owner.metadata.insert("supervisor_cli".into(), "codex".into());
        let foreign = agent_in_session("foreign-id", "foreign", AgentRole::Supervisor, "foreign-session");
        agents.register(&owner).unwrap();
        agents.register(&foreign).unwrap();
        let tasks = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
        tasks.init().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let mut expected = 0;
        for (name, status, verification_wait, eligible) in [
            ("working", TaskStatus::InProgress, false, true),
            ("parked", TaskStatus::AwaitingMerge, false, true),
            ("waiting", TaskStatus::Blocked, true, true),
            ("held", TaskStatus::Blocked, false, false),
            ("closed", TaskStatus::Closed, false, false),
            ("open", TaskStatus::Open, false, false),
        ] {
            let mut task = Task::new(format!("cas-recovery-{name}"), "Approved no-code task".into());
            task.status = status;
            task.assignee = Some("retired-worker".into());
            let dispatch = cas_store::create_verification_dispatch(
                temp.path(), &task.id, "retired-worker", &owner.id,
                chrono::Utc::now() + chrono::Duration::minutes(10),
            ).unwrap();
            if status == TaskStatus::Blocked {
                let blocker = if verification_wait {
                    crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id)
                } else {
                    "Waiting on the operator's scope decision".into()
                };
                task.notes = format!("[{}] 🚫 BLOCKER {blocker}", dispatch.requested_at.format("%Y-%m-%d %H:%M"));
            }
            tasks.add(&task).unwrap();
            let first = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
            let retry = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
            assert_eq!(first, retry, "{name}: recovery replay must be idempotent");
            assert_eq!(matches!(first, ApprovedCloseRecovery::Queued), eligible, "{name}");
            expected += usize::from(eligible);
            let rows = queue.peek_all(20).unwrap();
            assert_eq!(rows.len(), expected, "{name}");
            assert!(rows.iter().all(|row| row.target == owner.name
                && row.factory_session.as_deref() == Some("owner-session")), "{rows:?}");
            // pin: recovery commands must use the actual recipient's registered harness alias.
            assert!(rows.iter().all(|row| row.prompt.contains("mcp__cs__task action=close")), "{rows:?}");
            assert_eq!(tasks.get(&task.id).unwrap().status, status, "routing cannot lift holds");
        }
    }

    #[test]
    fn auto_unblock_without_assignee_does_not_queue_a_message() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-none")]);
        let temp = TempDir::new().unwrap();
        let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-auto-none".into(), "No worker yet".into());
        task.status = TaskStatus::Blocked;
        task_store.add(&task).unwrap();

        let result = queue_auto_unblock_worker_wake(
            temp.path(),
            &task,
            "cas-blocker",
            "unblock-occurrence-none",
        )
        .unwrap();
        assert!(matches!(result, AutoUnblockWakeResult::Skipped { .. }));
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert_eq!(queue.pending_count().unwrap(), 0);
        assert!(task_store.get("cas-auto-none").unwrap().notes.contains(
            "Auto-unblock wake skipped: no live assignee or matching pre-assignment receipt"
        ));
    }

    #[test]
    fn auto_unblock_stale_assignee_does_not_queue_a_message_and_records_note() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-stale")]);
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        let mut worker = agent_in_session(
            "worker-stale-id",
            "stale-worker",
            AgentRole::Worker,
            "sess-auto-stale",
        );
        worker.status = AgentStatus::Idle;
        worker.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(301);
        agents.register(&worker).unwrap();

        let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-auto-stale".into(), "Stale worker".into());
        task.status = TaskStatus::Blocked;
        task.assignee = Some("stale-worker".into());
        task_store.add(&task).unwrap();

        let result = queue_auto_unblock_worker_wake(
            temp.path(),
            &task,
            "cas-blocker",
            "unblock-occurrence-stale",
        )
        .unwrap();
        assert!(matches!(result, AutoUnblockWakeResult::Skipped { .. }));
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert_eq!(queue.pending_count().unwrap(), 0);
        let notes = task_store.get("cas-auto-stale").unwrap().notes;
        assert!(
            notes.contains("stale-worker")
                && notes.contains("no registered worker with a fresh heartbeat")
        );
    }

    #[test]
    fn auto_unblock_uses_named_spawn_receipt_when_task_is_unassigned() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-preassign")]);
        let temp = TempDir::new().unwrap();
        let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-auto-preassign".into(), "Spawn receipt target".into());
        task.status = TaskStatus::Blocked;
        task_store.add(&task).unwrap();

        let spawn_queue = SqliteSpawnQueueStore::open(temp.path()).unwrap();
        spawn_queue.init().unwrap();
        spawn_queue
            .enqueue_spawn(
                1,
                &["spawned-worker".into()],
                false,
                None,
                Some("sess-auto-preassign"),
                Some("cas-auto-preassign"),
            )
            .unwrap();

        let result = queue_auto_unblock_worker_wake(
            temp.path(),
            &task,
            "cas-blocker",
            "unblock-occurrence-preassign",
        )
        .unwrap();
        assert!(matches!(result, AutoUnblockWakeResult::Queued { .. }));
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].target, "spawned-worker");
    }

    /// cas-f02b end to end: parking a task as AwaitingMerge enqueues a
    /// supervisor-targeted prompt row that the dispatch layer will recognise
    /// as a wake — the push the factory prompt promises, instead of a file
    /// write nobody is polling.
    #[test]
    fn awaiting_merge_push_enqueues_a_wake_eligible_supervisor_row() {
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-wake")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-wake",
                "cosmic-bear-43",
                AgentRole::Supervisor,
                "sess-wake",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();
        let occurrence = chrono::Utc::now().to_rfc3339();

        let result = emit_task_lifecycle_transition_with_branch_tip(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-f02b",
            "MERGE REQUIRED close rejections never reach the supervisor",
            TaskStatus::InProgress,
            TaskStatus::AwaitingMerge,
            "swift-fox",
            Some("MERGE REQUIRED"),
            LifecycleTransition::AwaitingMerge,
            &occurrence,
            Some("old-tip"),
        )
        .expect("awaiting_merge push succeeds");
        assert!(matches!(result, LifecyclePushResult::Enqueued { .. }));

        let rows = pq.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1, "exactly one supervisor push");
        assert_eq!(rows[0].target, "cosmic-bear-43");
        assert!(
            is_lifecycle_wake_source(&rows[0].source),
            "the dispatch layer must be able to tell this apart from ordinary \
             supervisor-addressed traffic: source={}",
            rows[0].source
        );
        assert_eq!(rows[0].priority, NotificationPriority::High);
        assert!(
            rows[0].prompt.contains("task_awaiting_merge") && rows[0].prompt.contains("cas-f02b"),
            "body must self-identify as a lifecycle signal (it is injected into \
             the supervisor pane, so it can never read as operator input): {}",
            rows[0].prompt
        );
        assert!(rows[0].prompt.contains("branch_tip=\"old-tip\""));
        assert_eq!(
            crate::prompt_revalidation::parse_lifecycle_envelope(&rows[0].prompt)
                .and_then(|envelope| envelope.branch_tip),
            Some("old-tip".to_string())
        );
    }

    #[test]
    fn failure_message_never_claims_task_op_retry_is_safe() {
        let msg = lifecycle_push_failure_message(
            "cas-x",
            TaskStatus::InProgress,
            LifecycleTransition::Closed,
            "key",
            "prompt failed",
        );
        assert!(msg.contains("already in_progress"));
        assert!(msg.contains("Do NOT re-run"));
        assert!(!msg.to_lowercase().contains("retry is safe"));
        assert!(msg.contains("transition_key=key"));
        assert!(
            msg.contains("drain_lifecycle_outbox") && !msg.contains("Repair: call"),
            "must name the automatic repair path, not a Rust function to call: {msg}"
        );
        assert!(
            msg.contains("action=message target=supervisor summary="),
            "the only caller action offered is a callable message: {msg}"
        );
    }

    #[test]
    fn missing_prompt_queue_leaves_durable_unmarked() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-no-pq")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-np",
                "sup-np",
                AgentRole::Supervisor,
                "sess-no-pq",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();

        let err = emit_task_lifecycle_transition(
            &sq,
            None, // prompt store open failed / unavailable
            &agents,
            "cas-np",
            "NP",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "w",
            None,
            LifecycleTransition::Closed,
            "occ-np",
        )
        .expect_err("must fail when prompt_queue missing with supervisor");

        assert!(err.contains("drain_lifecycle_outbox"), "{err}");

        let key = "cas-np:in_progress:closed:sess-no-pq:task_closed:occ-np";
        let row = sq.get_by_transition_key(key).unwrap().expect("durable row");
        assert!(
            row.prompt_delivered_at.is_none(),
            "must NOT stamp success when prompt path missing"
        );
        let cause = sq.hold_cause(row.id).unwrap().expect("hold cause recorded");

        // Drain with real prompt store repairs exactly once.
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();
        let report = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
        assert_eq!(report.recovered, 1);
        assert_eq!(report.failed, 0);
        let summary = pq.peek_all(10).unwrap()[0].summary.clone().unwrap();
        assert!(summary.contains(OUTBOX_HOLD_STAGE) && summary.contains(&cause), "{summary}");
        assert!(
            sq.get_by_transition_key(key)
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_some()
        );
        assert_eq!(pq.pending_count().unwrap(), 1);

        // Second drain: no duplicate prompt.
        let report2 = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
        assert_eq!(report2.attempted, 0);
        assert_eq!(pq.pending_count().unwrap(), 1);

        let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fixture_enqueue_refused BEFORE INSERT ON prompt_queue
             BEGIN SELECT RAISE(ABORT, 'fixture enqueue refused'); END;",
        )
        .unwrap();
        emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-np",
            "NP",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "w",
            None,
            LifecycleTransition::Closed,
            "occ-np-2",
        )
        .expect_err("a refused enqueue leaves the notice pending");
        let held_key = "cas-np:in_progress:closed:sess-no-pq:task_closed:occ-np-2";
        let held = sq.get_by_transition_key(held_key).unwrap().expect("durable row");
        assert!(held.prompt_delivered_at.is_none());
        let held_cause = sq.hold_cause(held.id).unwrap().expect("refused enqueue recorded");
        assert_ne!(held_cause, cause, "the refused enqueue is its own cause");

        db.execute_batch("DROP TRIGGER fixture_enqueue_refused").unwrap();
        let report3 = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
        assert_eq!((report3.recovered, report3.failed), (1, 0));
        let summaries: Vec<String> = pq
            .peek_all(10)
            .unwrap()
            .into_iter()
            .filter_map(|row| row.summary)
            .collect();
        assert!(
            summaries
                .iter()
                .any(|s| s.contains(OUTBOX_HOLD_STAGE) && s.contains(&held_cause)),
            "{summaries:?}"
        );
    }

    /// Stamp fails after enqueue: replay must not create a second prompt row.
    #[test]
    fn stamp_failure_replay_does_not_duplicate_prompt() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-stamp")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-st",
                "sup-st",
                AgentRole::Supervisor,
                "sess-stamp",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        // Durable insert only (simulate after enqueue-before-stamp crash by
        // enqueue_idempotent then leaving stamp unset).
        let key = "cas-st:in_progress:closed:sess-stamp:task_closed:occ-st";
        let id = match sq
            .notify_idempotent(
                "sup-st",
                "task_lifecycle",
                r#"{"task_id":"cas-st","title":"ST","old_status":"in_progress","new_status":"closed","actor":"w","transition":"task_closed","factory_session":"sess-stamp","occurrence_id":"occ-st","transition_key":"cas-st:in_progress:closed:sess-stamp:task_closed:occ-st"}"#,
                NotificationPriority::Normal,
                key,
            )
            .unwrap()
        {
            NotifyIdempotentResult::Created(id) => id,
            other => panic!("expected Created: {other:?}"),
        };

        // First enqueue succeeds; stamp intentionally skipped (partial failure).
        pq.enqueue_idempotent(
            &format!("lifecycle:{id}"),
            "supervisor",
            "body",
            Some("sess-stamp"),
            Some("sum"),
            None,
            &lifecycle_prompt_dedupe_key(id),
            None,
        )
        .unwrap();
        assert_eq!(pq.pending_count().unwrap(), 1);
        assert!(
            sq.get_by_transition_key(key)
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );

        // Drain/replay: must stamp without second prompt row.
        let report = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
        assert_eq!(report.recovered, 1, "errors={:?}", report.errors);
        assert_eq!(pq.pending_count().unwrap(), 1, "exactly-once prompt");
        assert!(
            sq.get_by_transition_key(key)
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_some()
        );

        // emit same occurrence: AlreadyComplete, still one prompt.
        let r = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-st",
            "ST",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "w",
            None,
            LifecycleTransition::Closed,
            "occ-st",
        )
        .unwrap();
        assert!(matches!(r, LifecyclePushResult::AlreadyComplete { .. }));
        assert_eq!(pq.pending_count().unwrap(), 1);
    }

    /// cas-3a47 AC4: malformed payload stays pending; never fabricates Started/Open→InProgress.
    #[test]
    fn corrupt_payload_stays_pending_with_specific_error() {
        let temp = TempDir::new().unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        let id_bad = match sq
            .notify_idempotent(
                "sup",
                "task_lifecycle",
                "not-json",
                NotificationPriority::Normal,
                "key-corrupt",
            )
            .unwrap()
        {
            NotifyIdempotentResult::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let row = sq
            .list_pending_lifecycle_outbox(10)
            .unwrap()
            .into_iter()
            .find(|n| n.id == id_bad)
            .unwrap();
        let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

        assert!(
            sq.get_by_transition_key("key-corrupt")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );
        assert_eq!(pq.pending_count().unwrap(), 0);

        let id_inc = match sq
            .notify_idempotent(
                "sup",
                "task_lifecycle",
                r#"{"task_id":"cas-x"}"#,
                NotificationPriority::Normal,
                "key-incomplete",
            )
            .unwrap()
        {
            NotifyIdempotentResult::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let row = sq
            .list_pending_lifecycle_outbox(10)
            .unwrap()
            .into_iter()
            .find(|n| n.id == id_inc)
            .unwrap();
        let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

        assert!(
            sq.get_by_transition_key("key-incomplete")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );
        assert_eq!(
            pq.pending_count().unwrap(),
            0,
            "no fabricated prompt delivery"
        );

        let id_unk = match sq
            .notify_idempotent(
                "sup",
                "task_lifecycle",
                r#"{"task_id":"cas-x","title":"t","actor":"a","occurrence_id":"o","transition":"task_magic","old_status":"open","new_status":"closed","transition_key":"key-unk"}"#,
                NotificationPriority::Normal,
                "key-unk",
            )
            .unwrap()
        {
            NotifyIdempotentResult::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let row = sq
            .list_pending_lifecycle_outbox(10)
            .unwrap()
            .into_iter()
            .find(|n| n.id == id_unk)
            .unwrap();
        let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

        assert!(
            sq.get_by_transition_key("key-unk")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );
    }

    /// cas-3a47: valid drains; malformed stays pending; concurrent drain no dup.
    #[test]
    fn drain_mixed_valid_and_corrupt_rows_exactly_once() {
        let temp = TempDir::new().unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        let good_payload = r#"{
            "task_id":"cas-good",
            "title":"Good",
            "old_status":"open",
            "new_status":"blocked",
            "actor":"w",
            "transition":"task_blocked",
            "factory_session":"s",
            "occurrence_id":"occ-g",
            "transition_key":"key-good"
        }"#;
        sq.notify_idempotent(
            "sup",
            "task_lifecycle",
            good_payload,
            NotificationPriority::Normal,
            "key-good",
        )
        .unwrap();
        sq.notify_idempotent(
            "sup",
            "task_lifecycle",
            r#"{"task_id":"cas-bad"}"#,
            NotificationPriority::Normal,
            "key-bad",
        )
        .unwrap();
        // cas-3e412: a legacy started relay left pending settles without a prompt.
        sq.notify_idempotent(
            "sup",
            "task_lifecycle",
            r#"{"task_id":"cas-old","title":"Old","old_status":"open","new_status":"in_progress","actor":"w","transition":"task_started","occurrence_id":"occ-old","transition_key":"key-old"}"#,
            NotificationPriority::Normal,
            "key-old",
        )
        .unwrap();

        let report = drain_lifecycle_outbox(&sq, &pq, 20).unwrap();
        assert_eq!(report.recovered, 1, "errors={:?}", report.errors);
        assert_eq!(report.failed, 1, "corrupt must fail closed");
        assert_eq!(report.already_complete, 1, "legacy started row settles");
        assert_eq!(pq.pending_count().unwrap(), 1);
        assert!(sq.get_by_transition_key("key-old").unwrap().unwrap().prompt_delivered_at.is_some());
        assert!(
            sq.get_by_transition_key("key-good")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_some()
        );
        assert!(
            sq.get_by_transition_key("key-bad")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );

        let report2 = drain_lifecycle_outbox(&sq, &pq, 20).unwrap();
        assert_eq!(report2.recovered, 0);
        assert_eq!(report2.failed, 1);
        assert_eq!(pq.pending_count().unwrap(), 1);

        sq.notify_idempotent(
            "sup",
            "task_lifecycle",
            r#"{
            "task_id":"cas-c2",
            "title":"C2",
            "old_status":"in_progress",
            "new_status":"closed",
            "actor":"w",
            "transition":"task_closed",
            "occurrence_id":"occ-c2",
            "transition_key":"key-c2"
        }"#,
            NotificationPriority::High,
            "key-c2",
        )
        .unwrap();

        let path = temp.path().to_path_buf();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let sq = SqliteSupervisorQueueStore::open(&path).unwrap();
                    sq.init().unwrap();
                    let pq = SqlitePromptQueueStore::open(&path).unwrap();
                    pq.init().unwrap();
                    drain_lifecycle_outbox(&sq, &pq, 20).unwrap()
                })
            })
            .collect();
        for h in handles {
            let _ = h.join().unwrap();
        }
        assert_eq!(
            pq.pending_count().unwrap(),
            2,
            "concurrent drain must not duplicate"
        );
        assert!(
            sq.get_by_transition_key("key-c2")
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_some()
        );
    }

    fn agent_in_session(id: &str, name: &str, role: AgentRole, session: &str) -> Agent {
        let mut a = Agent::new(id.to_string(), name.to_string());
        a.role = role;
        a.status = AgentStatus::Active;
        a.factory_session = Some(session.to_string());
        a
    }

    /// cas-7787 (GH #160), acceptance criterion 2: a supervisor whose harness
    /// session id changes mid-factory-session must still receive
    /// `awaiting_merge` relays — they have to land at the SUCCESSOR session.
    ///
    /// Reproduces the identity shape from the reported incident: the pane
    /// `smooth-octopus-84` restarts and re-registers under the same name with
    /// a new agent id, leaving two live rows in one factory session. Ids are
    /// chosen so the pre-restart identity sorts FIRST lexicographically —
    /// which is exactly how the old `name`-then-`id` tiebreak used to pick a
    /// winner, and would have addressed every later relay to the session the
    /// operator had already left.
    #[test]
    fn relays_follow_the_supervisor_across_a_mid_session_restart() {
        let mut env = TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();

        let mut before_restart = agent_in_session(
            "a-pre-restart-session",
            "smooth-octopus-84",
            AgentRole::Supervisor,
            "cas-src-fast-pelican-83",
        );
        before_restart.registered_at = chrono::Utc::now() - chrono::Duration::minutes(30);
        agents.register(&before_restart).unwrap();

        // The restart registered TWO rows 157ms apart under the same pane
        // name (3f2b69fa then ad32fcde in the real store). Reproduce that
        // duplicate exactly — a registry cleaned of the dups would not be the
        // failure shape, and tolerating them is half of what makes this pass.
        let restart_at = chrono::Utc::now() - chrono::Duration::seconds(1);
        let mut restart_first = agent_in_session(
            "m-restart-row-one",
            "smooth-octopus-84",
            AgentRole::Supervisor,
            "cas-src-fast-pelican-83",
        );
        restart_first.registered_at = restart_at;
        agents.register(&restart_first).unwrap();

        let mut after_restart = agent_in_session(
            "z-post-restart-session",
            "smooth-octopus-84",
            AgentRole::Supervisor,
            "cas-src-fast-pelican-83",
        );
        after_restart.registered_at = restart_at + chrono::Duration::milliseconds(157);
        agents.register(&after_restart).unwrap();

        // Three live rows share the name, exactly as the incident store did.
        assert_eq!(
            agents
                .list(None)
                .unwrap()
                .iter()
                .filter(|a| a.name == "smooth-octopus-84")
                .count(),
            3,
            "the duplicate same-name rows must be present — that IS the failure shape"
        );

        let resolved = resolve_owning_supervisor(&agents, Some("cas-src-fast-pelican-83")).unwrap();
        assert_eq!(
            resolved.agent_id, "z-post-restart-session",
            "an awaiting_merge relay emitted after the restart must be addressed to the \
             successor session — not to the identity the supervisor left behind, and not \
             to whichever duplicate row happens to sort first"
        );
        assert_eq!(resolved.name, "smooth-octopus-84");

        // End-to-end: emitting a real awaiting_merge transition must put the
        // durable row and its prompt on the SUCCESSOR, not merely avoid
        // suppressing it.
        let temp_q = TempDir::new().unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp_q.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp_q.path()).unwrap();
        pq.init().unwrap();

        env.set("CAS_FACTORY_SESSION", "cas-src-fast-pelican-83");
        let result = emit_task_lifecycle_transition(
            &sq,
            Some(&pq),
            &agents,
            "cas-fe23",
            "a parked lane",
            TaskStatus::InProgress,
            TaskStatus::AwaitingMerge,
            "happy-spider-96",
            Some("ready to merge"),
            LifecycleTransition::AwaitingMerge,
            "2026-08-07T18:51:51+00:00",
        )
        .unwrap();

        let notification_id = match result {
            LifecyclePushResult::Enqueued { notification_id } => notification_id,
            other => panic!("expected a fresh enqueue, got {other:?}"),
        };
        let successor_queue = sq.list_pending("z-post-restart-session").unwrap();
        assert!(
            successor_queue.iter().any(|row| row.id == notification_id),
            "the durable relay must be addressed to the supervisor that exists after the \
             restart, got {successor_queue:?}"
        );
        assert!(
            sq.list_pending("a-pre-restart-session").unwrap().is_empty(),
            "nothing may be queued at the identity the supervisor abandoned"
        );
        let stored = sq
            .get_by_transition_key(&transition_key(
                "cas-fe23",
                TaskStatus::InProgress,
                TaskStatus::AwaitingMerge,
                Some("cas-src-fast-pelican-83"),
                LifecycleTransition::AwaitingMerge,
                "2026-08-07T18:51:51+00:00",
            ))
            .unwrap()
            .expect("durable row exists for this occurrence");
        assert!(
            stored.prompt_delivered_at.is_some(),
            "the prompt half must have been handed to the queue, not left pending"
        );
        assert_eq!(
            pq.pending_count().unwrap(),
            1,
            "exactly one wake-eligible prompt row must be queued for the supervisor pane"
        );
    }

    /// The recency tiebreak must never outrank liveness: a freshly registered
    /// but dead identity must not steal relays from a live supervisor.
    #[test]
    fn a_newer_but_shutdown_supervisor_row_does_not_capture_relays() {
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();

        // Keep names ordered opposite to registration recency so this still
        // proves the liveness rank rather than the legacy name tiebreak. The
        // store now retires active same-name supervisors on registration.
        let mut live = agent_in_session("live-id", "z-sup", AgentRole::Supervisor, "sess");
        live.registered_at = chrono::Utc::now() - chrono::Duration::minutes(10);
        live.status = AgentStatus::Active;
        agents.register(&live).unwrap();

        let mut newer_dead =
            agent_in_session("newer-dead-id", "a-sup", AgentRole::Supervisor, "sess");
        newer_dead.registered_at = chrono::Utc::now();
        newer_dead.status = AgentStatus::Shutdown;
        agents.register(&newer_dead).unwrap();

        let resolved = resolve_owning_supervisor(&agents, Some("sess")).unwrap();
        assert_eq!(
            resolved.agent_id, "live-id",
            "liveness still outranks recency — a shut-down successor must not swallow relays"
        );
    }

    #[test]
    fn resolve_owning_supervisor_session_isolation() {
        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-a-id",
                "sup-a",
                AgentRole::Supervisor,
                "sess-a",
            ))
            .unwrap();
        agents
            .register(&agent_in_session(
                "sup-b-id",
                "sup-b",
                AgentRole::Supervisor,
                "sess-b",
            ))
            .unwrap();
        agents
            .register(&agent_in_session(
                "worker-a",
                "worker-a",
                AgentRole::Worker,
                "sess-a",
            ))
            .unwrap();

        let a = resolve_owning_supervisor(&agents, Some("sess-a")).unwrap();
        assert_eq!(a.agent_id, "sup-a-id");
        assert_eq!(a.name, "sup-a");

        let b = resolve_owning_supervisor(&agents, Some("sess-b")).unwrap();
        assert_eq!(b.agent_id, "sup-b-id");

        assert!(resolve_owning_supervisor(&agents, Some("sess-empty")).is_none());
    }

    #[test]
    fn emit_enqueues_once_and_suppresses_same_occurrence() {
        // SAFETY: process-wide Cassy env lock held for this test body.
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-emit")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-emit",
                "sup-emit-name",
                AgentRole::Supervisor,
                "sess-emit",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        let r1 = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-t1",
            "Title",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "worker-1",
            None,
            LifecycleTransition::Closed,
            "occ-1",
        )
        .unwrap();
        let r2 = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-t1",
            "Title",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "worker-1",
            None,
            LifecycleTransition::Closed,
            "occ-1",
        )
        .unwrap();

        match (r1, r2) {
            (
                LifecyclePushResult::Enqueued {
                    notification_id: id1,
                },
                LifecyclePushResult::AlreadyComplete {
                    notification_id: id2,
                },
            ) => assert_eq!(id1, id2),
            other => panic!("expected Enqueued then AlreadyComplete, got {other:?}"),
        }
        assert_eq!(sq.pending_count("sup-emit").unwrap(), 1);
        let pending = sq.peek("sup-emit", 10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_type, "task_lifecycle");
        assert!(pending[0].payload.contains("task_closed"));
        assert_eq!(
            pending[0].transition_key.as_deref(),
            Some("cas-t1:in_progress:closed:sess-emit:task_closed:occ-1")
        );
        assert!(pending[0].prompt_delivered_at.is_some());
        assert_eq!(pq.pending_count().unwrap(), 1);

        // SAFETY: restore env under the process-wide Cassy env lock.
    }

    #[test]
    fn emit_supervisor_actor_keeps_durable_event_without_prompt_self_echo() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-self")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-self-id",
                "sup-self-name",
                AgentRole::Supervisor,
                "sess-self",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        let result = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-self",
            "Self close",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "sup-self-name",
            Some("done"),
            LifecycleTransition::Closed,
            "occ-self",
        )
        .unwrap();

        assert!(matches!(result, LifecyclePushResult::Enqueued { .. }));
        assert_eq!(sq.pending_count("sup-self-id").unwrap(), 1);
        let row = sq
            .get_by_transition_key("cas-self:in_progress:closed:sess-self:task_closed:occ-self")
            .unwrap()
            .expect("durable lifecycle event");
        assert!(
            row.prompt_delivered_at.is_some(),
            "self-actor row must be complete so outbox drain cannot wake the supervisor later"
        );
        assert_eq!(
            pq.pending_count().unwrap(),
            0,
            "supervisor must not receive a prompt for its own transition"
        );
    }

    #[test]
    fn emit_worker_actor_still_prompts_owning_supervisor() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-worker")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-worker-id",
                "sup-worker-name",
                AgentRole::Supervisor,
                "sess-worker",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-worker",
            "Worker close",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "worker-name",
            Some("done"),
            LifecycleTransition::Closed,
            "occ-worker",
        )
        .unwrap();

        assert_eq!(
            pq.pending_count().unwrap(),
            1,
            "worker transition must still wake the owning supervisor"
        );
    }

    #[test]
    fn emit_two_block_cycles_create_two_events() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-cycle")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-c",
                "sup-c",
                AgentRole::Supervisor,
                "sess-cycle",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        // Two block cycles share old/new/kind but not the occurrence.
        for occurrence in ["t1", "t2"] {
            emit_task_lifecycle_transition(
                &sq,
                Some(&pq as &dyn PromptQueueStore),
                &agents,
                "cas-c",
                "C",
                TaskStatus::InProgress,
                TaskStatus::Blocked,
                "w",
                None,
                LifecycleTransition::Blocked,
                occurrence,
            )
            .unwrap();
        }

        assert_eq!(sq.pending_count("sup-c").unwrap(), 2, "two legitimate blocks must both emit");
        assert_eq!(pq.pending_count().unwrap(), 2);
    }

    #[test]
    fn emit_does_not_cross_factory_sessions() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-a")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-a",
                "sup-a",
                AgentRole::Supervisor,
                "sess-a",
            ))
            .unwrap();
        agents
            .register(&agent_in_session(
                "sup-b",
                "sup-b",
                AgentRole::Supervisor,
                "sess-b",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-x",
            "X",
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            "worker",
            Some("waiting"),
            LifecycleTransition::Blocked,
            "occ-x",
        )
        .unwrap();

        assert_eq!(sq.pending_count("sup-a").unwrap(), 1);
        assert_eq!(sq.pending_count("sup-b").unwrap(), 0);
    }

    /// GH #734: lifecycle emission may run in a worker process that does not
    /// inherit CAS_FACTORY_SESSION. The registered actor still identifies the
    /// owning session, so the newest live supervisor in a sibling session must
    /// not receive the relay.
    #[test]
    fn lifecycle_relay_uses_registered_worker_session_without_ambient_session() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_FACTORY_SESSION", None),
            ("CAS_AGENT_NAME", None),
            ("CAS_SUPERVISOR_NAME", Some("sup-b")),
        ]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "worker-a-id",
                "worker-a",
                AgentRole::Worker,
                "sess-a",
            ))
            .unwrap();
        agents
            .register(&agent_in_session(
                "sup-a-id",
                "sup-a",
                AgentRole::Supervisor,
                "sess-a",
            ))
            .unwrap();
        agents
            .register(&agent_in_session(
                "sup-b-id",
                "sup-b",
                AgentRole::Supervisor,
                "sess-b",
            ))
            .unwrap();

        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        emit_task_lifecycle_transition(
            &sq,
            Some(&pq),
            &agents,
            "cas-gh734",
            "shared clone lifecycle",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "worker-a",
            None,
            LifecycleTransition::Closed,
            "occ-gh734",
        )
        .unwrap();

        assert_eq!(sq.pending_count("sup-a-id").unwrap(), 1);
        assert_eq!(sq.pending_count("sup-b-id").unwrap(), 0);
        let row = sq.peek("sup-a-id", 10).unwrap().pop().expect("relay row");
        let payload: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
        assert_eq!(payload["factory_session"], "sess-a");
        let prompt = pq.peek_all(10).unwrap().pop().expect("prompt row");
        assert_eq!(prompt.factory_session.as_deref(), Some("sess-a"));
    }

    /// Simulate partial failure: durable insert without prompt stamp, then recover.
    #[test]
    fn durable_without_prompt_recovers_exactly_once_on_replay() {
        // cas-acb4: one guard owns the shared env lock AND restores on
        // unwind. The previous save/restore pair leaked the variable to
        // every later test in this binary whenever an assertion panicked
        // between the two halves.
        let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-outbox")]);

        let temp = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents
            .register(&agent_in_session(
                "sup-o",
                "sup-o",
                AgentRole::Supervisor,
                "sess-outbox",
            ))
            .unwrap();
        let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        sq.init().unwrap();
        let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
        pq.init().unwrap();

        let key = "cas-o:in_progress:closed:sess-outbox:task_closed:occ-outbox";
        // Inject partial failure: durable row exists, prompt not stamped.
        let created = sq
            .notify_idempotent(
                "sup-o",
                "task_lifecycle",
                r#"{"task_id":"cas-o"}"#,
                NotificationPriority::Normal,
                key,
            )
            .unwrap();
        let id = match created {
            NotifyIdempotentResult::Created(id) => id,
            other => panic!("expected Created, got {other:?}"),
        };
        assert!(
            sq.get_by_transition_key(key)
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_none()
        );

        // Replay via emit: must deliver prompt + stamp, not insert second durable row.
        let r2 = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-o",
            "O",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "w",
            None,
            LifecycleTransition::Closed,
            "occ-outbox",
        )
        .expect("replay must succeed");
        assert!(
            matches!(r2, LifecyclePushResult::Recovered { notification_id } if notification_id == id),
            "got {r2:?}"
        );
        assert_eq!(sq.pending_count("sup-o").unwrap(), 1);
        assert!(
            sq.get_by_transition_key(key)
                .unwrap()
                .unwrap()
                .prompt_delivered_at
                .is_some()
        );
        assert_eq!(pq.pending_count().unwrap(), 1);

        // Third call: fully complete — no additional prompt row.
        let r3 = emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-o",
            "O",
            TaskStatus::InProgress,
            TaskStatus::Closed,
            "w",
            None,
            LifecycleTransition::Closed,
            "occ-outbox",
        )
        .unwrap();
        assert!(matches!(r3, LifecyclePushResult::AlreadyComplete { .. }));
        assert_eq!(
            pq.pending_count().unwrap(),
            1,
            "exactly-once prompt delivery"
        );
    }
}
