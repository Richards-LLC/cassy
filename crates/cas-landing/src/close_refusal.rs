//! The close refusal recorded for a task, while the inputs it was refused on stand.

use anyhow::Result;
use cas_store::TaskStore;
use cas_types::TaskCloseRefusal as Refusal;
use cas_types::{Task, TaskStatus};
use serde_json::Value;
use sha2::{Digest, Sha256};

// Notes and timestamps are diagnostic traffic, not a resolution of the gate.
pub fn input_digest(task: &Task) -> String {
    let input = serde_json::json!({
        "id": task.id, "status": task.status, "assignee": task.assignee,
        "branch": task.branch, "criteria": task.acceptance_criteria,
        "execution_note": task.execution_note, "risk": task.risk,
        "proof_targets": task.proof_targets,
        "target": task.deliverables.work_target,
        "start": task.deliverables.factory_branch_start,
        "anchor": task.deliverables.factory_branch_anchor,
        "outcome": task.deliverables.phase_outcome,
    });
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&input).expect("serializable close inputs"))
    )
}

pub fn key(refusal: &Refusal) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(refusal).expect("serializable close refusal"))
    )
}

pub fn current(store: &dyn TaskStore, task: &Task) -> Result<Option<Refusal>> {
    let Some(state) = store.get_execution_state(&task.id)? else {
        return Ok(None);
    };
    let refusal = from_state(task, Some(&state))?;
    if refusal.is_none() && state.get("close_refusal").is_some() {
        store.patch_execution_state(&task.id, &serde_json::json!({"close_refusal": null}))?;
    }
    Ok(refusal)
}

/// Read the current refusal without mutating the execution state.
pub fn from_state(task: &Task, state: Option<&Value>) -> Result<Option<Refusal>> {
    let Some(value) = state.and_then(|state| state.get("close_refusal")) else {
        return Ok(None);
    };
    let refusal: Refusal = serde_json::from_value(value.clone())?;
    if !task.is_terminal()
        && task.status != TaskStatus::AwaitingMerge
        && refusal.input_digest == input_digest(task)
    {
        return Ok(Some(refusal));
    }
    Ok(None)
}

pub const BATCH_CLOSE_RULE: &str = "In qa.mode=batch, QA receipts retry ordinary close using existing merge approvals. A QA receipt cannot replace a missing code approval; the worker does nothing.";
