//! `status_transition` tests that need nothing from the `cas` application.

use crate::CasCore;
use crate::tools::core::task::lifecycle::close_ops::{
    epic_branch_status::EpicCloseGateOutcome, run_epic_close_merge_gate,
};
use crate::tools::types::{TaskCloseRequest, TaskReopenRequest, TaskUpdateRequest};
use cas_types::{Agent, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn task_update_rejects_terminal_status_changes_and_reopen_clears_factory_branch_anchor() {
    use futures::FutureExt;

    let _ambient = crate::test_env_guard::AmbientEnvRestore::set("CAS_AGENT_ROLE", "worker");
    for unwind in [false, true] {
        let result = std::panic::AssertUnwindSafe(task_update_reopen_fixture(unwind))
            .catch_unwind()
            .await;
        assert_eq!(result.is_err(), unwind);
        let _lock = crate::test_env_guard::test_env_lock();
        assert_eq!(
            std::env::var("CAS_AGENT_ROLE").as_deref(),
            Ok("worker"),
            "the actual update/reopen fixture must restore its caller's role (unwind={unwind})"
        );
    }
}

async fn task_update_reopen_fixture(unwind: bool) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas@example.com"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.join("base.rs"), "// base\n").unwrap();
    git(repo, &["add", "base.rs"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    git(repo, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(repo.join("first.rs"), "// first close cycle\n").unwrap();
    git(repo, &["add", "first.rs"]);
    git(repo, &["commit", "-q", "-m", "first close cycle"]);
    let already_merged_anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "factory/worker"]);

    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    assert_eq!(crate::store::find_cas_root_from(repo).unwrap(), cas_dir);
    let core = CasCore::with_daemon(cas_dir, None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agent_store = core.open_agent_store().unwrap();
    agent_store.init().unwrap();
    agent_store
        .register(&Agent::new("supervisor-agent".into(), "supervisor".into()))
        .unwrap();
    core.set_agent_id_for_testing("supervisor-agent".into());

    let mut task = Task::new("cas-anchor".into(), "Anchored closed task".into());
    task.status = TaskStatus::Closed;
    task.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Delivered);
    task.assignee = Some("worker".into());
    task.deliverables.factory_branch_anchor = Some(already_merged_anchor);
    task.deliverables.parked_branch = Some("factory/worker".into());
    store.add(&task).unwrap();

    for status in ["in_progress", "blocked"] {
        let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id,
            "status": status
        }))
        .unwrap();
        let error = core
            .cas_task_update(Parameters(req))
            .await
            .expect_err("generic update must not silently reopen a terminal task");

        assert_eq!(store.get("cas-anchor").unwrap().status, TaskStatus::Closed);
    }

    // The attributed supervisor-only reopen path remains the sanctioned
    // way to start a fresh close cycle.
    env.set("CAS_AGENT_ROLE", "supervisor");
    core.cas_task_reopen(Parameters(TaskReopenRequest {
        id: "cas-anchor".into(),
        reason: Some("delivery needs a fresh review cycle".into()),
    }))
    .await
    .unwrap();
    if unwind {
        panic!("exercise fixture restoration after the real reopen");
    }

    let updated = store.get("cas-anchor").unwrap();
    assert_eq!(updated.status, TaskStatus::Open);
    assert!(
        updated
            .notes
            .contains("actor=supervisor (supervisor-agent)")
    );
    assert!(
        updated
            .notes
            .contains("reason=delivery needs a fresh review cycle")
    );
    assert!(
        updated.deliverables.factory_branch_anchor.is_none(),
        "a Closed -> non-Closed transition must invalidate the prior close cycle's anchor"
    );
    assert_eq!(
        updated.terminal_outcome, None,
        "active work must not retain the prior terminal disposition"
    );

    git(repo, &["checkout", "-q", "factory/worker"]);
    std::fs::write(repo.join("rework.rs"), "// new unmerged work\n").unwrap();
    git(repo, &["add", "rework.rs"]);
    git(repo, &["commit", "-q", "-m", "new unmerged rework"]);

    let mut epic = Task::new("cas-epic".into(), "Parent epic".into());
    epic.task_type = TaskType::Epic;
    let close_req: TaskCloseRequest = serde_json::from_value(serde_json::json!({
        "id": epic.id
    }))
    .unwrap();
    let gate = run_epic_close_merge_gate(&epic, &close_req, "main", repo, &[updated]);
    assert!(
        matches!(gate, EpicCloseGateOutcome::Reject(_)),
        "after status-update rework, the epic gate must inspect the live branch and block; \
             got {gate:?}"
    );
}
