//! `epic_move_work_target` tests that need nothing from the `cas` application.

use crate::CasCore;
use cas_types::{Dependency, DependencyType, Task, TaskStatus};
use tempfile::TempDir;
use crate::test_fixtures::epic_move_work_target::*;

#[tokio::test]
async fn assigned_started_epic_moves_rebind_only_unchanged_empty_source() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = TempDir::new().unwrap();
    git(repo.path(), &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(repo.path().join(".cas")).unwrap();
    std::fs::write(
        repo.path().join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-c85e\"\n\n[factory]\nepic_base_branch = \"main\"\n",
    ).unwrap();
    git(repo.path(), &["commit", "--allow-empty", "-qm", "seed"]);
    let base = git(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["branch", "epic/old", &base]);
    git(repo.path(), &["branch", "epic/new", &base]);
    let empty_lane = "factory/real-worker-empty";
    let nonempty_lane = "factory/real-worker-nonempty";
    git(repo.path(), &["branch", empty_lane, &base]);
    git(repo.path(), &["checkout", "-q", "-b", nonempty_lane, "main"]);
    std::fs::write(repo.path().join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
    git(repo.path(), &["add", "delivery.rs"]);
    git(repo.path(), &["commit", "-qm", "fix: delivered work"]);
    git(repo.path(), &["checkout", "-q", "main"]);

    let core = CasCore::with_daemon(repo.path().join(".cas"), None, None);
    core.set_agent_id_for_testing("real-supervisor".into());
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-c85e-old", "epic/old")).unwrap();
    store.add(&epic("cas-c85e-new", "epic/new")).unwrap();

    for (id, lane, delivered, assignee) in [
        ("cas-c85e-empty-start", empty_lane, false, Some("real-worker")),
        ("cas-c85e-nonempty-start", nonempty_lane, true, Some("real-worker")),
        ("cas-c85e-unassigned-empty-start", empty_lane, false, None),
    ] {
        let mut task = Task::new(id.into(), "started retarget".into());
        task.status = TaskStatus::InProgress;
        task.assignee = assignee.map(str::to_string);
        task.deliverables.work_target = Some(target("epic/old"));
        let original_start = cas_types::FactoryBranchStart {
            work_target: target("epic/old"),
            assignee: "real-worker".into(),
            branch: lane.into(),
            base_sha: base.clone(),
        };
        task.deliverables.factory_branch_start = Some(original_start.clone());
        store.add(&task).unwrap();
        store.add_dependency(&Dependency::new(
            id.into(), "cas-c85e-old".into(), DependencyType::ParentChild,
        )).unwrap();

        move_into(&core, id, "cas-c85e-new").await;
        let moved = store.get(id).unwrap();
        assert_eq!(branch_of(&store, id), "epic/new");
        let start = moved.deliverables.factory_branch_start.as_ref().unwrap();
        if delivered || assignee.is_none() {
            assert_eq!(start, &original_start, "source without eligible rebinding keeps its original start");
            assert!(!moved.notes.contains("DELIVERY BRANCH REBOUND"));
        } else {
            assert_eq!(start.work_target, target("epic/new"));
            assert!(moved.notes.contains("DELIVERY BRANCH REBOUND"));
        }
    }
}
