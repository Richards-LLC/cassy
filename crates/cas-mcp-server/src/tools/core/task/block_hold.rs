//! Structured provenance for non-dependency task holds.

use cas_types::{Task, TaskAnsweredBlocker as AnsweredBlocker, TaskBlockedHold};

pub(crate) use cas_factory_ops::answered_blocker::{answered_blocker_wait, recorded_dependency_wait};
pub use cas_factory_ops::answered_blocker::{answered_blocker_alert, read, worker_has_answered_blocker};
pub(crate) use crate::tools::notices::holds::blocked_only_by_verification_wait;
pub use crate::tools::notices::holds::{current_hold_reason, reason_is_operator_owned, verification_wait_note};

/// Bind the active worker question without copying its prose into resume state.
pub fn record_blocker_ask(
    cas_dir: &std::path::Path, worker: &cas_types::Agent, task_id: &str, ask: &str,
) -> Result<(), String> {
    let tasks = crate::store::open_task_store_local(cas_dir).map_err(|e| e.to_string())?;
    let task = tasks.get(task_id).map_err(|e| e.to_string())?;
    if worker.role != cas_types::AgentRole::Worker
        || !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
    { return Ok(()); }
    use sha2::{Digest, Sha256};
    let fingerprint = format!("{:x}", Sha256::digest(ask.as_bytes()));
    let state = tasks.get_execution_state(task_id).map_err(|e| e.to_string())?.unwrap_or_default();
    let previous = state.get("blocker_ask").and_then(serde_json::Value::as_str);
    let mut patch = serde_json::json!({"blocker_ask": fingerprint});
    if task.status == cas_types::TaskStatus::Blocked
        && previous != Some(fingerprint.as_str())
        && (previous.is_some() || state.get("answered_blocker").is_some())
        && let Some(mut hold) = read(tasks.as_ref(), task_id)?
    {
        // A changed question starts its own five-minute deadline; repeating
        // the same question keeps the durable episode and its answer intact.
        hold.when = chrono::Utc::now();
        patch["blocked_hold"] = serde_json::to_value(hold).map_err(|e| e.to_string())?;
    }
    tasks.patch_execution_state(task_id, &patch)
        .map(|_| ()).map_err(|e| e.to_string())
}

/// Called only after a real registered supervisor's direct message commits.
/// An unbound message cannot guess among multiple blocked tasks.
pub fn record_supervisor_answer(
    cas_dir: &std::path::Path, supervisor: &cas_types::Agent, worker: &cas_types::Agent,
    task_id: Option<&str>, message_id: i64,
) -> Result<(), String> {
    record_supervisor_answer_evidence(cas_dir, supervisor, worker, task_id, message_id, None)
}

/// Bind an authenticated decision note to this task's current blocker only.
pub(crate) fn record_supervisor_decision(
    cas_dir: &std::path::Path, supervisor: &cas_types::Agent, task_id: &str, event_id: i64,
) -> Result<(), String> {
    let tasks = crate::store::open_task_store_local(cas_dir).map_err(|e| e.to_string())?;
    let task = tasks.get(task_id).map_err(|e| e.to_string())?;
    let Some(assignee) = task.assignee.as_deref() else { return Ok(()); };
    let agents = crate::store::open_agent_store(cas_dir).map_err(|e| e.to_string())?;
    let Some(worker) = super::resolve_agent_identity(agents.as_ref(), assignee) else { return Ok(()); };
    record_supervisor_answer_evidence(cas_dir, supervisor, &worker, Some(task_id), 0, Some(event_id))
}

fn record_supervisor_answer_evidence(
    cas_dir: &std::path::Path, supervisor: &cas_types::Agent, worker: &cas_types::Agent,
    task_id: Option<&str>, message_id: i64, decision_event_id: Option<i64>,
) -> Result<(), String> {
    if supervisor.role != cas_types::AgentRole::Supervisor || worker.role != cas_types::AgentRole::Worker
        || supervisor.factory_session != worker.factory_session
    { return Ok(()); }
    let tasks = crate::store::open_task_store_local(cas_dir).map_err(|e| e.to_string())?;
    let blocked = tasks.list(Some(cas_types::TaskStatus::Blocked)).map_err(|e| e.to_string())?;
    let candidates: Vec<_> = blocked.iter().filter(|task| {
        task_id.is_none_or(|id| task.id == id)
            && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
    }).collect();
    let [task] = candidates.as_slice() else { return Ok(()); };
    let Some(hold) = read(tasks.as_ref(), &task.id)? else { return Ok(()); };
    let state = tasks.get_execution_state(&task.id).map_err(|e| e.to_string())?.unwrap_or_default();
    let receipt = AnsweredBlocker {
        worker: worker.id.clone(), supervisor: supervisor.id.clone(), reason: hold.reason,
        ask: state.get("blocker_ask").and_then(serde_json::Value::as_str).map(str::to_owned), message_id,
        decision_event_id,
    };
    tasks.patch_execution_state(&task.id, &serde_json::json!({"answered_blocker": receipt}))
        .map(|_| ()).map_err(|e| e.to_string())
}

/// Positive evidence that this recipient already owns the only recorded wait.
/// Unknown state, independent holds and dependency blockers retain the alert.
pub(crate) fn owned_verification_wait(
    cas_dir: &std::path::Path,
    task_id: &str,
    recipient: &str,
) -> Option<String> {
    owned_verification_wait_at(cas_dir, task_id, recipient, chrono::Utc::now())
}

pub(crate) fn owned_verification_wait_at(
    cas_dir: &std::path::Path,
    task_id: &str,
    recipient: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    use cas_types::{AgentRole, VerificationDispatchState};
    let dispatch = cas_store::get_latest_verification_dispatch(cas_dir, task_id).ok()??;
    if !matches!(
        dispatch.state,
        VerificationDispatchState::Pending | VerificationDispatchState::Claimed
    ) || dispatch.deadline_at <= now
    {
        return None;
    }
    let agents = crate::store::open_agent_store(cas_dir).ok()?;
    let recipient = agents.get(recipient).ok().or_else(|| {
        agents
            .list(None)
            .ok()?
            .into_iter()
            .filter(|agent| agent.name == recipient && crate::supervisor_notices::is_live(agent))
            .max_by_key(|agent| agent.registered_at)
    })?;
    if recipient.role != AgentRole::Supervisor || recipient.id != dispatch.owner_agent_id {
        return None;
    }
    blocked_only_by_verification_wait(cas_dir, task_id, &dispatch.id).then_some(dispatch.id)
}

/// A blocker episode survives activity writes, supervisor turns and daemon
/// restarts. A new hold, status transition, assignee or verification cycle is a
/// new episode. Legacy tasks without a hold use their durable status event.
pub(crate) fn alert_episode(
    cas_dir: &std::path::Path,
    task: &Task,
) -> Result<(chrono::DateTime<chrono::Utc>, String), String> {
    let tasks = crate::store::open_task_store_local(cas_dir).map_err(|e| e.to_string())?;
    let hold = read(tasks.as_ref(), &task.id)?;
    let dispatch = cas_store::get_latest_verification_dispatch(cas_dir, &task.id)
        .map_err(|e| e.to_string())?
        .filter(|dispatch| blocked_only_by_verification_wait(cas_dir, &task.id, &dispatch.id));
    let start = if let Some(hold) = hold {
        hold.when
    } else if let Some(dispatch) = &dispatch {
        dispatch.requested_at
    } else {
        let events = crate::store::open_event_store(cas_dir).map_err(|e| e.to_string())?;
        events.list_for_entity(cas_types::EventEntityType::Task, &task.id, 256)
            .map_err(|e| e.to_string())?.into_iter()
            .find(|event| event.event_type == cas_types::EventType::TaskBlocked)
            .map(|event| event.created_at).unwrap_or(task.created_at)
    };
    let key = serde_json::json!([
        task.assignee,
        start.to_rfc3339(),
        dispatch.map(|dispatch| dispatch.id)
    ])
    .to_string();
    Ok((start, key))
}

/// Preserve a human-readable reason while keeping actor and time in state.
pub(crate) fn explicit(reason: Option<&str>, who: &str) -> TaskBlockedHold {
    TaskBlockedHold {
        reason: reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .unwrap_or("Task explicitly set to status=blocked.")
            .to_string(),
        who: if who.trim().is_empty() {
            "unknown".to_string()
        } else {
            who.to_string()
        },
        when: chrono::Utc::now(),
    }
}

/// Auto-unblock notes are audit only; they never determine hold state.
pub(crate) fn record_auto_unblock_skipped(task: &mut Task, reason: &str) {
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let note = format!(
        "[{timestamp}] ⏸ Auto-unblock skipped: dependency blockers cleared; task remains blocked because {reason}."
    );
    if task.notes.is_empty() {
        task.notes = note;
    } else {
        task.notes.push_str("\n\n");
        task.notes.push_str(&note);
    }
    task.updated_at = chrono::Utc::now();
}

#[cfg(test)]
mod tests {
    use cas_store::TaskStore;
    use cas_types::{Agent, AgentRole, TaskStatus};

    /// cas-16e1: only the exact wait sentence, read across the whole note,
    /// keeps a verification wait quiet; a blocker that mentions the dispatch
    /// while asking for something else keeps alerts armed.
    #[test]
    fn only_the_whole_wait_note_is_a_quiet_verification_wait_cas_16e1() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(repo.path()).unwrap();
        crate::store::open_task_store_local(&cas_dir).unwrap()
            .add(&cas_types::Task::new("cas-9efb-test".into(), "verification wait".into())).unwrap();
        let lead = Agent::new_with_role("lead-id".into(), "lead".into(), AgentRole::Supervisor);
        crate::store::open_agent_store(&cas_dir).unwrap().register(&lead).unwrap();
        let dispatch = cas_store::create_verification_dispatch(
            &cas_dir, "cas-9efb-test", "merge-w", "lead-id",
            chrono::Utc::now() + chrono::Duration::minutes(10),
        ).unwrap();
        let store = crate::store::open_task_store_local(&cas_dir).unwrap();
        let wait = super::verification_wait_note(&dispatch.id);
        for (note, quiet) in [
            (wait.clone(), true),
            (format!("{wait}\nAlso restore the staging database credentials."), false),
            (format!("Verification of {} is stuck; I need the staging credentials.", dispatch.id), false),
        ] {
            let mut task = store.get("cas-9efb-test").unwrap();
            task.status = TaskStatus::Blocked;
            // cas-7fc3: notes count from the dispatch's request minute on.
            task.notes = format!(
                "[{}] 🚫 BLOCKER {note}",
                dispatch.requested_at.format("%Y-%m-%d %H:%M")
            );
            store.update(&task).unwrap();
            assert_eq!(
                super::owned_verification_wait(&cas_dir, "cas-9efb-test", "lead-id").is_some(), quiet,
                "{note}"
            );
        }
    }
}
