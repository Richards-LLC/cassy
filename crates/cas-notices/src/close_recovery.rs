//! Tell the supervisor that an approved delivery still needs its close.

use cas_types::TaskStatus;
use std::path::Path;

#[cfg(test)]
mod tests;

pub const SUPERVISOR_CLOSE_RECOVERY: &str = "Cassy closes eligible merged deliveries on the verdict; the supervisor owns any remaining close recovery, including no-code deliveries, and the worker never re-closes.";

/// The exact verdict is durable before this is called. Any remaining ordinary
/// close belongs to its supervisor, never to a worker forbidden to re-close.
// gate[N-20 notice]: Approved verdict close recovery
pub fn queue_approved_verification_close_recovery(
    cas_root: &Path,
    task: &cas_types::Task,
    dispatch: &cas_types::VerificationDispatch,
) -> Result<ApprovedCloseRecovery, String> {
    let dispatch_id = &dispatch.id;
    if dispatch.task_id != task.id {
        return Err("close recovery dispatch belongs to another task".into());
    }
    let held = super::holds::no_delivery_close_hold(&task.notes, dispatch_id);
    let eligible = match task.status {
        TaskStatus::InProgress | TaskStatus::AwaitingMerge => true,
        TaskStatus::Blocked => {
            held.is_some()
                || super::holds::blocked_only_by_verification_wait(cas_root, &task.id, dispatch_id)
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
        recovery = SUPERVISOR_CLOSE_RECOVERY,
    );
    crate::supervisor_notices::enqueue(
        cas_root, &recipient, "verification_close_recovery", &detail, dispatch_id,
    ).map_err(|error| error.to_string())?;
    Ok(ApprovedCloseRecovery::Queued)
}

pub fn route_held_no_delivery_close(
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
        && super::holds::no_delivery_close_hold(&task.notes, &intent.dispatch_id).is_some())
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
pub enum ApprovedCloseRecovery {
    Queued,
    NotQueued(String),
}
