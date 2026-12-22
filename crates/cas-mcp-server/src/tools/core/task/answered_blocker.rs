//! Task holds and the blockers a supervisor has already answered.

use cas_store::TaskStore;
use cas_types::{Task, TaskAnsweredBlocker as AnsweredBlocker, TaskBlockedHold};

/// A dependency recorded during this hold owns its next wake. Older edges
/// alone cannot turn a new manual hold into a dependency wait. Unknown targets
/// retain the ordinary blocker alert rather than claiming completion.
pub(crate) fn recorded_dependency_wait(
    tasks: &dyn TaskStore, task_id: &str, start: chrono::DateTime<chrono::Utc>,
) -> Option<Vec<Task>> {
    let edges: Vec<_> = tasks.get_dependencies(task_id).ok()?.into_iter()
        .filter(|edge| edge.is_blocking()).collect();
    if !edges.iter().any(|edge| edge.created_at >= start) { return None; }
    edges.iter().map(|edge| tasks.get(&edge.to_id)).collect::<Result<Vec<_>, _>>().ok()
}

/// Positive, durable evidence only. New questions/holds, dependencies, changed
/// owners and non-blocked task states retain their normal wake policy.
pub(crate) fn answered_blocker_wait(
    cas_dir: &std::path::Path, task_id: &str, recipient: &str,
) -> Option<()> {
    let tasks = crate::store::open_task_store_local(cas_dir).ok()?;
    let task = tasks.get(task_id).ok()?;
    if task.status != cas_types::TaskStatus::Blocked || !tasks.get_blockers(task_id).ok()?.is_empty()
        || !cas_store::ExternalTaskDependencyStore::open(cas_dir).ok()?
            .list_blocking_for_task(task_id).ok()?.is_empty()
    { return None; }
    let state = tasks.get_execution_state(task_id).ok()??;
    let hold = read(tasks.as_ref(), task_id).ok()??;
    // A linked answer cannot swallow the dependency-completed wake after the
    // reconciler observes that the recorded wait has cleared.
    if recorded_dependency_wait(tasks.as_ref(), task_id, hold.when).is_some() { return None; }
    let receipt: AnsweredBlocker = serde_json::from_value(state.get("answered_blocker")?.clone()).ok()?;
    let agents = crate::store::open_agent_store(cas_dir).ok()?;
    let supervisor = agents.get(&receipt.supervisor).ok()?;
    let worker = agents.get(&receipt.worker).ok()?;
    if supervisor.role != cas_types::AgentRole::Supervisor || worker.role != cas_types::AgentRole::Worker
        || ![supervisor.name.as_str(), supervisor.id.as_str(), "supervisor"].contains(&recipient)
        || supervisor.factory_session != worker.factory_session
        || !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
        || hold.reason != receipt.reason
        || state.get("blocker_ask").and_then(serde_json::Value::as_str) != receipt.ask.as_deref()
    { return None; }
    Some(())
}

pub fn worker_has_answered_blocker(
    cas_dir: &std::path::Path, worker: &str, recipient: &str,
) -> bool {
    let Some(agents) = crate::store::open_agent_store(cas_dir).ok() else { return false; };
    let Some(worker) = super::resolve_agent_identity(agents.as_ref(), worker) else { return false; };
    let Some(tasks) = crate::store::open_task_store_local(cas_dir).ok() else { return false; };
    let Some(assigned) = tasks.ids_by_assignees_and_statuses(&[&worker.name, &worker.id], &[
        cas_types::TaskStatus::Open, cas_types::TaskStatus::InProgress, cas_types::TaskStatus::Blocked,
        cas_types::TaskStatus::AwaitingMerge,
    ]).ok() else { return false; };
    !assigned.is_empty() && assigned.iter().all(|task| answered_blocker_wait(cas_dir, task, recipient).is_some())
}

/// Re-check queued alerts as well as newly emitted events. An answered row
/// remains readable; only its wake is withdrawn.
pub fn answered_blocker_alert(cas_dir: &std::path::Path, row: &cas_store::QueuedPrompt) -> bool {
    if row.origin != Some(cas_store::QueueOrigin::Daemon) { return false; }
    if let Some(envelope) = crate::prompt_revalidation::parse_lifecycle_envelope(&row.prompt) {
        return envelope.new_status == cas_types::TaskStatus::Blocked
            && answered_blocker_wait(cas_dir, &envelope.task_id, &row.target).is_some();
    }
    if cas_types::parse_worker_attention_envelope(&row.prompt).is_some()
        && let Some(tag) = row.prompt.split('>').next()
        && tag.contains("kind=\"worker_idle\"")
        && let Some((_, worker)) = tag.split_once("worker=\"")
        && let Some(worker) = worker.split('"').next()
    {
        return worker_has_answered_blocker(cas_dir, worker, &row.target);
    }
    false
}

/// Read the hold that controls whether dependency auto-unblock may reopen a task.
pub fn read(
    task_store: &dyn TaskStore,
    task_id: &str,
) -> Result<Option<TaskBlockedHold>, String> {
    let Some(state) = task_store
        .get_execution_state(task_id)
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let Some(hold) = state.get("blocked_hold") else {
        return Ok(None);
    };
    serde_json::from_value(hold.clone())
        .map(Some)
        .map_err(|error| format!("invalid structured blocked hold: {error}"))
}
