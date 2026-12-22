//! Fixtures shared by `mcp_tests::epic_move_work_target` and `cas-cli/src/mcp_app_tests/epic_move_work_target.rs`.

use cas_types::{DependencyType, Task, TaskType, WorkTarget};

pub const REPO: &str = "project:cas-c85e";

pub fn target(branch: &str) -> WorkTarget {
    WorkTarget {
        repo_selector: REPO.into(),
        target_branch: branch.into(),
    }
}

pub fn epic(id: &str, lane: &str) -> Task {
    let mut epic = Task::new(id.into(), format!("epic {lane}"));
    epic.task_type = TaskType::Epic;
    epic.branch = Some(lane.into());
    epic.deliverables.work_target = Some(target("main"));
    epic
}

pub fn parent_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> Vec<String> {
    store
        .get_dependencies(id)
        .unwrap()
        .into_iter()
        .filter(|dep| dep.dep_type == DependencyType::ParentChild)
        .map(|dep| dep.to_id)
        .collect()
}
