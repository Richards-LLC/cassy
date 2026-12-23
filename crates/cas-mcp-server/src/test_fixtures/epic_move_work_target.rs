//! Fixtures shared by `mcp_tests::epic_move_work_target` and `cas-cli/src/mcp_app_tests/epic_move_work_target.rs`.

use crate::CasCore;
use crate::tools::types::TaskUpdateRequest;
use rmcp::handler::server::wrapper::Parameters;
use cas_types::{Task, TaskType, WorkTarget};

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

pub fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub async fn move_into(core: &CasCore, task_id: &str, epic_id: &str) {
    let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task_id,
        "epic": epic_id,
    }))
    .unwrap();
    core.cas_task_update(Parameters(req))
        .await
        .unwrap_or_else(|error| panic!("move {task_id} into {epic_id}: {}", error.message));
}

pub fn branch_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> String {
    store
        .get(id)
        .unwrap()
        .deliverables
        .work_target
        .expect("task keeps a WorkTarget")
        .target_branch
}
