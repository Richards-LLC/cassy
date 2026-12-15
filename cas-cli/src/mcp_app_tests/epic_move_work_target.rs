//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/update/epic_move_work_target_tests.rs` that need the `cas` application.
//!
//! cas-c85e (GH #997): `task update epic=` moves the delivery target with
//! the task, so worktree_merge never inherits a stale trunk target.
use crate::mcp::CasCore;
use crate::mcp::tools::types::{DependencyRequest, TaskUpdateRequest};
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType, WorkTarget};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;

const REPO: &str = "project:cas-c85e";

fn target(branch: &str) -> WorkTarget {
    WorkTarget {
        repo_selector: REPO.into(),
        target_branch: branch.into(),
    }
}

fn epic(id: &str, lane: &str) -> Task {
    let mut epic = Task::new(id.into(), format!("epic {lane}"));
    epic.task_type = TaskType::Epic;
    epic.branch = Some(lane.into());
    epic.deliverables.work_target = Some(target("main"));
    epic
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

async fn move_into(core: &CasCore, task_id: &str, epic_id: &str) {
    let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task_id,
        "epic": epic_id,
    }))
    .unwrap();
    core.cas_task_update(Parameters(req))
        .await
        .unwrap_or_else(|error| panic!("move {task_id} into {epic_id}: {}", error.message));
}

fn branch_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> String {
    store
        .get(id)
        .unwrap()
        .deliverables
        .work_target
        .expect("task keeps a WorkTarget")
        .target_branch
}

#[tokio::test]
async fn epic_move_rebinds_a_pinned_previous_lane_and_reports_a_distinct_target_cas_0ef5() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-0ef5-old", "epic/old")).unwrap();
    store.add(&epic("cas-0ef5-new", "epic/new")).unwrap();
    let mut legacy = epic("cas-0ef5-legacy", "epic/legacy");
    legacy.deliverables.work_target = None;
    store.add(&legacy).unwrap();
    let mut failures = Vec::new();
    for (id, parent, pinned, branch, status, expected) in [
        ("cas-0ef5-pinned", "cas-0ef5-old", true, "epic/old", TaskStatus::Open, "epic/new"),
        ("cas-0ef5-inherited", "cas-0ef5-old", false, "epic/old", TaskStatus::InProgress, "epic/new"),
        ("cas-0ef5-distinct", "cas-0ef5-old", true, "release/selected", TaskStatus::Blocked, "release/selected"),
        ("cas-0ef5-branch-only", "cas-0ef5-legacy", true, "epic/legacy", TaskStatus::Open, "epic/new"),
    ] {
        let mut task = Task::new(id.into(), "Move between release trains".into());
        task.status = status;
        task.deliverables.work_target = Some(target(branch));
        task.deliverables.work_target_pinned = pinned;
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target(branch), assignee: "prior-worker".into(),
            branch: "factory/prior-worker".into(), base_sha: "a".repeat(40),
        });
        store.add(&task).unwrap();
        store.add_dependency(&Dependency::new(
            id.into(), parent.into(), DependencyType::ParentChild,
        )).unwrap();
        let response = core.cas_task_update(Parameters(serde_json::from_value(
            serde_json::json!({"id":id,"epic":"cas-0ef5-new"}),
        ).unwrap())).await.unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        let moved = store.get(id).unwrap();
        let actual = moved.deliverables.work_target.as_ref().unwrap();
        if actual != &target(expected) {
            failures.push(format!("{id}: expected {}, got {}", expected, actual.target_branch));
        }
        assert_eq!(parent_of(&store, id), vec!["cas-0ef5-new".to_string()]);
        assert_eq!(moved.deliverables.factory_branch_start, task.deliverables.factory_branch_start);
        if branch == expected {
            let reply = response.content.iter().filter_map(|c| c.as_text())
                .map(|c| c.text.as_str()).collect::<String>();
            if !reply.contains(branch) {
                failures.push(format!("{id}: preserved branch {branch} absent from reply"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn update_epic_moves_work_target_to_epic_lane_but_keeps_explicit_pin_cas_c85e() {
    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-c85e-epica", "epic/a")).unwrap();
    store.add(&epic("cas-c85e-epicb", "epic/b")).unwrap();

    // The GH #997 shape: created standalone on trunk, then moved.
    let mut trunk_task = Task::new("cas-c85e-trunk".into(), "created on main".into());
    trunk_task.deliverables.work_target = Some(target("main"));
    store.add(&trunk_task).unwrap();
    move_into(&core, &trunk_task.id, "cas-c85e-epica").await;
    assert_eq!(
        branch_of(&store, &trunk_task.id),
        "epic/a",
        "a task moved into an epic must deliver on the epic lane, not main"
    );

    // Moving between epics carries the inherited lane along.
    move_into(&core, &trunk_task.id, "cas-c85e-epicb").await;
    assert_eq!(branch_of(&store, &trunk_task.id), "epic/b");

    // A task with no target at all inherits too.
    let bare = Task::new("cas-c85e-bare".into(), "no target".into());
    store.add(&bare).unwrap();
    move_into(&core, &bare.id, "cas-c85e-epica").await;
    assert_eq!(branch_of(&store, &bare.id), "epic/a");

    // An explicit distinct lane is operator authority and stays.
    let mut pinned = Task::new("cas-c85e-pinned".into(), "release pin".into());
    pinned.deliverables.work_target = Some(target("release/operator-selected"));
    store.add(&pinned).unwrap();
    move_into(&core, &pinned.id, "cas-c85e-epica").await;
    assert_eq!(
        branch_of(&store, &pinned.id),
        "release/operator-selected",
        "an explicit non-default target must not be overwritten"
    );
}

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

async fn add_parent(core: &CasCore, task_id: &str, epic_id: &str) -> Result<(), String> {
    let req: DependencyRequest = serde_json::from_value(serde_json::json!({
        "from_id": task_id,
        "to_id": epic_id,
        "dep_type": "parent",
    }))
    .unwrap();
    core.cas_task_dep_add(Parameters(req))
        .await
        .map(|_| ())
        .map_err(|error| error.message.to_string())
}

fn parent_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> Vec<String> {
    store
        .get_dependencies(id)
        .unwrap()
        .into_iter()
        .filter(|dep| dep.dep_type == DependencyType::ParentChild)
        .map(|dep| dep.to_id)
        .collect()
}

/// cas-6fb6: the 17 cas-f29b moves that kept their old epic lane. The
/// old parent edge was already gone (cas-8f1b: dep_remove first), or the
/// old epic carried only a branch. Either way the old lane follows the
/// task to the new epic; a release pin no epic owns stays.
#[tokio::test]
async fn re_parenting_moves_a_target_on_another_epics_lane_cas_6fb6() {
    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-6fb6-old", "epic/old")).unwrap();
    let mut branch_only = Task::new("cas-6fb6-c4d3".into(), "epic with a branch only".into());
    branch_only.task_type = TaskType::Epic;
    branch_only.branch = Some("epic/c4d3".into());
    store.add(&branch_only).unwrap();
    store.add(&epic("cas-6fb6-new", "epic/new")).unwrap();

    // The old parent edge was removed before the move.
    let mut orphaned = Task::new("cas-6fb6-orphan".into(), "edge already removed".into());
    orphaned.deliverables.work_target = Some(target("epic/old"));
    store.add(&orphaned).unwrap();
    move_into(&core, &orphaned.id, "cas-6fb6-new").await;
    assert_eq!(branch_of(&store, &orphaned.id), "epic/new");

    // The old epic has a branch but no WorkTarget, and the edge exists.
    let mut on_c4d3 = Task::new("cas-6fb6-lane".into(), "on a branch-only epic".into());
    on_c4d3.deliverables.work_target = Some(target("epic/c4d3"));
    store.add(&on_c4d3).unwrap();
    store
        .add_dependency(&Dependency::new(on_c4d3.id.clone(), branch_only.id.clone(), DependencyType::ParentChild))
        .unwrap();
    move_into(&core, &on_c4d3.id, "cas-6fb6-new").await;
    assert_eq!(branch_of(&store, &on_c4d3.id), "epic/new");
    assert_eq!(parent_of(&store, &on_c4d3.id), vec!["cas-6fb6-new".to_string()]);

    // dep_add parent follows the same rule.
    let mut via_dep_add = Task::new("cas-6fb6-dep".into(), "parent-linked".into());
    via_dep_add.deliverables.work_target = Some(target("epic/old"));
    store.add(&via_dep_add).unwrap();
    add_parent(&core, &via_dep_add.id, "cas-6fb6-new").await.unwrap();
    assert_eq!(branch_of(&store, &via_dep_add.id), "epic/new");

    // An explicitly chosen non-epic target is preserved by both paths.
    let mut pinned = Task::new("cas-6fb6-pinned".into(), "release pin".into());
    pinned.deliverables.work_target = Some(target("release/operator-selected"));
    store.add(&pinned).unwrap();
    move_into(&core, &pinned.id, "cas-6fb6-new").await;
    assert_eq!(branch_of(&store, &pinned.id), "release/operator-selected");
    let mut pinned_dep = Task::new("cas-6fb6-pinned-dep".into(), "hotfix pin".into());
    pinned_dep.deliverables.work_target = Some(target("hotfix/operator"));
    store.add(&pinned_dep).unwrap();
    add_parent(&core, &pinned_dep.id, "cas-6fb6-new").await.unwrap();
    assert_eq!(branch_of(&store, &pinned_dep.id), "hotfix/operator");
}

/// cas-6fb6: a delivery already parked for merge is not retargeted
/// implicitly. Both paths refuse with the proof_scope_fix route and leave
/// the parent edge and the target untouched.
#[tokio::test]
async fn re_parenting_a_parked_delivery_is_refused_with_guidance_cas_6fb6() {
    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-6fb6-old", "epic/old")).unwrap();
    store.add(&epic("cas-6fb6-new", "epic/new")).unwrap();
    let mut parked = Task::new("cas-6fb6-parked".into(), "parked".into());
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.work_target = Some(target("epic/old"));
    store.add(&parked).unwrap();
    store
        .add_dependency(&Dependency::new(parked.id.clone(), "cas-6fb6-old".into(), DependencyType::ParentChild))
        .unwrap();

    let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": parked.id,
        "epic": "cas-6fb6-new",
    }))
    .unwrap();
    let refused = core.cas_task_update(Parameters(req)).await.unwrap_err().message.to_string();
    assert!(
        refused.contains("DELIVERY PROOF SCOPE LOCKED") && refused.contains("proof_scope_fix")
            && refused.contains("epic/new"),
        "{refused}"
    );
    assert_eq!(branch_of(&store, &parked.id), "epic/old");
    assert_eq!(parent_of(&store, &parked.id), vec!["cas-6fb6-old".to_string()]);

    let refused = add_parent(&core, &parked.id, "cas-6fb6-new").await.unwrap_err();
    assert!(
        refused.contains("RE-PARENT REFUSED") && refused.contains("proof_scope_fix=true")
            && refused.contains("target_branch=epic/new"),
        "{refused}"
    );
    assert_eq!(branch_of(&store, &parked.id), "epic/old");
    assert_eq!(parent_of(&store, &parked.id), vec!["cas-6fb6-old".to_string()]);
}

/// cas-6fb6 (cas-940f): dep_add parent on a task left on the trunk
/// fallback, into an epic whose own target is its lane, used to keep the
/// trunk target. It now follows the epic, as `update epic=` does.
#[tokio::test]
async fn dep_add_parent_moves_a_trunk_fallback_onto_a_lane_targeted_epic_cas_6fb6() {
    let repo = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let status = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.path().join(".gitignore"), ".cas/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-q", "-m", "seed"]);
    git(&["branch", "epic/f29b"]);
    let cas_dir = repo.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-6fb6-fixture\"\n\n[factory]\nepic_base_branch = \"main\"\n",
    )
    .unwrap();
    let at = |branch: &str| WorkTarget {
        repo_selector: "project:cas-6fb6-fixture".into(),
        target_branch: branch.into(),
    };
    assert!(
        crate::mcp::tools::core::task::repo_context::resolve_repo_context(&cas_dir, &at("main")).is_ok(),
        "precondition: the fixture project resolves"
    );

    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let mut lane_epic = Task::new("cas-6fb6-f29b".into(), "lane-targeted epic".into());
    lane_epic.task_type = TaskType::Epic;
    lane_epic.branch = Some("epic/f29b".into());
    lane_epic.deliverables.work_target = Some(at("epic/f29b"));
    store.add(&lane_epic).unwrap();
    let mut trunk = Task::new("cas-6fb6-940f".into(), "trunk fallback".into());
    trunk.deliverables.work_target = Some(at("main"));
    store.add(&trunk).unwrap();

    add_parent(&core, &trunk.id, &lane_epic.id).await.unwrap();
    assert_eq!(branch_of(&store, &trunk.id), "epic/f29b");
}

#[tokio::test]
async fn repeating_update_epic_repairs_a_task_moved_before_the_fix_cas_c85e() {
    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    store.add(&epic("cas-c85e-epic", "epic/live")).unwrap();

    // Pre-fix state: the parent edge exists but the target is still main.
    let mut stale = Task::new("cas-c85e-stale".into(), "stale".into());
    stale.deliverables.work_target = Some(target("main"));
    store.add(&stale).unwrap();
    store
        .add_dependency(&Dependency::new(
            stale.id.clone(),
            "cas-c85e-epic".into(),
            DependencyType::ParentChild,
        ))
        .unwrap();

    move_into(&core, &stale.id, "cas-c85e-epic").await;
    assert_eq!(branch_of(&store, &stale.id), "epic/live");
}
