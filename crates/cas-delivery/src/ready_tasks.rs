//! Authoritative task-readiness owner (S2).
//!
//! Layers the delivery-state and pinned-lane readiness rules over
//! [`cas_store::TaskStore::list_ready`] so MCP `ready`/`available`,
//! idle-factory wakes, autostaff and the director's dispatchable-work view all
//! answer "is this task ready to start?" from one place.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use cas_repo_facts::project_scope::ProjectScope;
use cas_store::TaskStore;
use cas_types::{Task, TaskLease, TaskType};

pub static STAFFING_GATES: cas_workflow::start_advice::StaffingGates = cas_workflow::start_advice::StaffingGates {
    list_ready_tasks,
    delivery_wait,
    ensure_staffing_allowed: crate::epic_design_review::ensure_staffing_allowed,
};

fn delivery_wait(root: &Path, store: &dyn TaskStore, task: &Task) -> Option<String> {
    if crate::factory_delivery_wake::ready_delivery_contained(root, store, task) {
        return Some("delivery already merged".into());
    }
    crate::pending_delivery::pending_branch(root, store, task)
        .map(|branch| format!("delivery pending on {branch}"))
}

/// Ready tasks partitioned into `(staffable, pinned_lane_blocked)`.
///
/// Starts from `store.list_ready()` (which enforces `requires-start`,
/// unresolved external deps, `fixy-draft` and project hold) and removes tasks
/// whose delivery is already contained in its target branch or still parked on
/// a pending branch, then partitions out tasks pinned to an unstaffable lane.
pub fn list_ready_tasks(
    cas_root: &Path,
    store: &dyn TaskStore,
) -> cas_store::Result<(Vec<Task>, Vec<(Task, String)>)> {
    let mut tasks = store.list_ready()?;
    tasks.retain(|task| delivery_wait(cas_root, store, task).is_none());
    let mut unstaffable = crate::pinned_lane::unstaffable(cas_root, store, &tasks);
    let (staffable, pinned): (Vec<_>, Vec<_>) = tasks
        .into_iter()
        .partition(|task| !unstaffable.contains_key(&task.id));
    let pinned = pinned
        .into_iter()
        .filter_map(|task| {
            let why = unstaffable.remove(&task.id)?;
            Some((task, why))
        })
        .collect();
    Ok((staffable, pinned))
}

/// Unassigned, unleased work a worker of this project could start now
/// (cas-2f10): [`list_ready_tasks`]'s staffable tasks that [`ProjectScope`]
/// shows, less epics, gates and work awaiting a decision, as the idle-factory
/// wake gates it.
pub fn has_staffable_ready_work(cas_root: &Path) -> bool {
    let Ok(store) = crate::store::open_task_store(cas_root) else {
        return false;
    };
    let active_leases: Vec<TaskLease> = crate::store::open_agent_store(cas_root)
        .ok()
        .and_then(|agents| agents.list_active_leases().ok())
        .unwrap_or_default();
    let leases_by_task: HashMap<&str, &TaskLease> = active_leases
        .iter()
        .map(|lease| (lease.task_id.as_str(), lease))
        .collect();
    let now = chrono::Utc::now();
    let scope = ProjectScope::current(cas_root);
    list_ready_tasks(cas_root, store.as_ref()).is_ok_and(|(tasks, _)| {
        tasks.iter().any(|task| {
            cas_types::task_is_claimable_by(
                task,
                leases_by_task.get(task.id.as_str()).copied(),
                None,
                None,
                now,
            ) && !matches!(task.task_type, TaskType::Epic | TaskType::Gate)
                && scope.shows(task)
                && !crate::decision_wait::awaits_decision(
                    task,
                    store.get_parent_epic(&task.id).ok().flatten().as_ref(),
                )
        })
    })
}

/// Mark every task in `data.ready_tasks` that [`list_ready_tasks`] does not
/// consider staffable as start-gated in `data.start_gated_task_ids`.
///
/// Subsumes `pinned_lane::gate_unstaffable` and keeps the director's
/// dispatchable-task count aligned with `task action=ready` on `requires-start`,
/// `fixy-draft`, unresolved external deps, project hold, landed deliveries,
/// pending deliveries, and pinned lanes.
pub fn gate_non_ready_tasks_with_store(
    cas_root: &Path,
    store: &dyn TaskStore,
    data: &mut cas_factory::DirectorData,
) {
    if data.ready_tasks.is_empty() {
        return;
    }
    let Ok((staffable, _)) = list_ready_tasks(cas_root, store) else {
        return;
    };
    let staffable_ids: HashSet<&str> = staffable.iter().map(|task| task.id.as_str()).collect();
    for task in &data.ready_tasks {
        if !staffable_ids.contains(task.id.as_str()) {
            data.start_gated_task_ids.insert(task.id.clone());
        }
    }
}

/// [`gate_non_ready_tasks_with_store`] opening the cached task store for `cas_root`.
pub fn gate_non_ready_tasks(cas_root: &Path, data: &mut cas_factory::DirectorData) {
    if data.ready_tasks.is_empty() {
        return;
    }
    let Ok(store) = crate::store::open_task_store_cached(cas_root) else {
        return;
    };
    gate_non_ready_tasks_with_store(cas_root, store.as_ref(), data);
}
