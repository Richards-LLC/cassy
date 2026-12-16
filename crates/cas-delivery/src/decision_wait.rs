//! cas-979c: ready tasks that wait on a decision, not on a worker.
//!
//! The idle-factory wake asks the supervisor to staff ready work. A task whose
//! notes leave an unresolved blocker or hold decision
//! ([`notes_await_decision`](cas_workflow::backlog_hygiene::TaskWorkflowHooks::notes_await_decision)),
//! or whose container is parked (blocked or labelled backlog), is not work a
//! worker can start, so it is gated like the other tasks staffing refuses.
//! Structured fields only: a title never decides.

use std::collections::HashMap;
use std::path::Path;

use cas_factory::DirectorData;
use cas_types::{Task, TaskStatus, TaskType};

use crate::account_registry::RootAccountHost;

/// `container` is the task's parent epic, when it has one. The crown holder's
/// idle-peer notice shares this test (cas-2f10).
pub fn awaits_decision(task: &Task, container: Option<&Task>) -> bool {
    RootAccountHost.notes_await_decision(&task.notes)
        || container.is_some_and(|epic| {
            epic.status == TaskStatus::Blocked || epic.labels.iter().any(|label| label == "backlog")
        })
}

/// Add the ready tasks that await a decision to `data.start_gated_task_ids`.
pub fn gate_awaiting_decision(cas_root: &Path, data: &mut DirectorData) {
    // Only the idle-factory wake reads this, and it needs the supervisor alone.
    if data.agents.len() > 1 {
        return;
    }
    let Ok(store) = crate::store::open_task_store_cached(cas_root) else { return };
    let mut containers: HashMap<String, Option<Task>> = HashMap::new();
    let mut waiting = Vec::new();
    for ready in &data.ready_tasks {
        if ready.status != TaskStatus::Open
            || ready.task_type == TaskType::Gate
            || ready.assignee.is_some()
            || data.start_gated_task_ids.contains(&ready.id)
        {
            continue;
        }
        let Ok(task) = store.get(&ready.id) else { continue };
        let container = match &ready.epic {
            Some(epic) => containers.entry(epic.clone()).or_insert_with(|| store.get(epic).ok()).as_ref(),
            None => None,
        };
        if awaits_decision(&task, container) {
            waiting.push(ready.id.clone());
        }
    }
    data.start_gated_task_ids.extend(waiting);
}
