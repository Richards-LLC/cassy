//! `cloud_peers_detail` tests that need nothing from the `cas` application.

use std::path::Path;
use crate::cloud::peers;
use crate::cloud::peers_detail::*;
use crate::types::{LeaseStatus, Task};
use chrono::Utc;
use crate::test_fixtures::cloud_peers_detail::*;

/// The task tool's reset, as the MCP server runs it for `root`.
fn task_resetter(root: &Path) -> impl AsyncFn(&str) -> Result<(), String> {
    use crate::tools::TaskReleaseRequest;
    use rmcp::handler::server::wrapper::Parameters;

    let core = crate::CasCore::with_daemon(root.to_path_buf(), None, None);
    async move |task_id: &str| {
        core.cas_task_reset(Parameters(TaskReleaseRequest {
            task_id: task_id.into(),
            force: None,
        }))
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
}

/// The epic close gate's stranded-branch measure for `task`: its factory
/// branch and the commits on it that `parent` lacks.
fn branch_status(task: &Task, parent: &str, repo: &Path) -> (Option<String>, u32) {
    use crate::tools::core::task::lifecycle::close_ops::collect_epic_branch_statuses;

    let row = collect_epic_branch_statuses(std::slice::from_ref(task), parent, repo).remove(0);
    (row.factory_branch, row.unmerged_count)
}

/// cas-47a2: reset retires a dead worker's branch binding; once the new
/// worker starts, the peer view names the new worker's branch, not the dead
/// one as a parked delivery, and the old branch survives only as history.
#[tokio::test]
async fn cas_47a2_reset_then_new_worker_start_shows_the_new_branch() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = crate::types::Task::new("cas-reset".into(), "Reassigned work".into());
    task.status = crate::types::TaskStatus::InProgress;
    task.assignee = Some("dead-worker".into());
    // The dead worker's commit-time binding (attribution hook).
    task.deliverables.parked_branch = Some("factory/dead-worker-cas-reset".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    tasks.add(&task).unwrap();

    let reset_task = task_resetter(&root);
    reset_task("cas-reset").await.unwrap();
    let reset = tasks.get("cas-reset").unwrap();
    assert_eq!(reset.deliverables.parked_branch, None);
    assert_eq!(reset.deliverables.factory_branch_anchor, None);
    assert_eq!(reset.deliverables.handoff_branches, ["factory/dead-worker-cas-reset"]);
    assert_eq!(reset.deliverables.historical_factory_branch_anchors, ["a".repeat(40)]);

    // The new worker starts: assigned, in progress, live lease on its branch.
    let mut started = reset;
    started.status = crate::types::TaskStatus::InProgress;
    started.assignee = Some("new-worker".into());
    tasks.update(&started).unwrap();
    let mut worker = agent("new-worker", "worker", "lane", "alpha", REPO, 1);
    worker
        .metadata
        .insert("branch".into(), "factory/new-worker-cas-reset".into());
    let agents = vec![agent("sup", "supervisor", "lane", "alpha", REPO, 1), worker];
    let locks = vec![lease("cas-reset", "new-worker", LeaseStatus::Active, 600)];
    let details = assemble_peer_details(
        peers::repo_peers(&agents, REPO, &[], None, Utc::now()),
        &agents,
        &locks,
        &[],
        tasks.as_ref(),
        Some("test-user"),
        Utc::now(),
    );
    let work = &details[0].work;
    let row = work.tasks.iter().find(|t| t.task_id == "cas-reset").unwrap();
    assert_eq!(row.branch.as_deref(), Some("factory/new-worker-cas-reset"));
    assert_eq!(row.head_sha, None);
    assert!(
        work.waiting_merges.iter().all(|w| w.kind != "parked_delivery"),
        "{:?}",
        work.waiting_merges
    );

    // cas-b28c: the stranded-branch gate still measures the retired lane.
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "factory/dead-worker-cas-reset"]);
    git(&["commit", "-q", "--allow-empty", "-m", "dead worker's stranded work"]);
    git(&["checkout", "-q", "main"]);
    let (branch, count) =
        branch_status(&tasks.get("cas-reset").unwrap(), "main", repo.path());
    assert_eq!(branch.as_deref(), Some("factory/dead-worker-cas-reset"));
    assert_eq!(count, 1);

    // cas-2b10: an old-style shared lane retired by reset is still measured,
    // and commits claiming another task strand nothing here (cas-dbbf).
    let mut shared = crate::types::Task::new("cas-shared".into(), "Shared-lane work".into());
    shared.status = crate::types::TaskStatus::InProgress;
    shared.assignee = Some("dead-worker".into());
    shared.deliverables.parked_branch = Some("factory/dead-worker".into());
    tasks.add(&shared).unwrap();
    reset_task("cas-shared").await.unwrap();
    git(&["checkout", "-q", "-b", "factory/dead-worker", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "feat: later lane work (cas-beef)"]);
    let measure =
        || branch_status(&tasks.get("cas-shared").unwrap(), "main", repo.path());
    let (branch, count) = measure();
    assert_eq!(branch.as_deref(), Some("factory/dead-worker"));
    assert_eq!(count, 0);
    git(&["commit", "-q", "--allow-empty", "-m", "dead worker's own shared-lane work"]);
    let (_, count) = measure();
    assert_eq!(count, 2, "own work blocks epic close");
}
