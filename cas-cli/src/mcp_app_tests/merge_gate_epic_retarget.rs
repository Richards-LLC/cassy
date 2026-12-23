//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests.rs` that need the `cas` application.

use cas_types::{Task, TaskRisk, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::git_evidence::{git_commit_is_ancestor, git_ref_exists};
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::run_factory_branch_merge_gate;
use crate::mcp::tools::core::task::lifecycle::close_ops::effective_close_work_target;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::MergeStateGateOutcome;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    base_req,
    git,
    init_factory_repo,
    rev_parse_local,
};
use crate::test_env_guard::TestEnvGuard;

// A newly created epic exists only on origin; the worker's old parent
// and its prior review cycle must not supply integration evidence.
#[tokio::test]
async fn retargeted_remote_only_epic_parks_unmerged_delivery_cas_1cc7() {
    use crate::mcp::CasService;
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = init_factory_repo("retarget-worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["branch", "epic/previous-cas-new-parent", "main"]);
    git(
        p,
        &["push", "-q", "origin", "main:epic/current-cas-new-parent"],
    );
    let branch = "factory/retarget-worker-cas-retarget";
    git(p, &["checkout", "-q", "-b", branch]);
    std::fs::write(p.join("delivery.rs"), "// cas-retarget delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-retarget): delivery"]);
    git(p, &["push", "-q", "origin", branch]);
    let tip = rev_parse_local(p, branch);
    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-retarget-fixture\"\n[verification]\nenabled = false\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "retarget-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("retarget-supervisor".into());
    let mut task = Task::new("cas-retarget".into(), "Retargeted delivery".into());
    task.status = TaskStatus::InProgress;
    task.task_type = TaskType::Bug;
    task.assignee = Some("retarget-worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-retarget-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    for (id, target) in [
        ("cas-old-parent", "main"),
        ("cas-new-parent", "epic/current-cas-new-parent"),
    ] {
        let mut epic = Task::new(id.into(), "Parent epic".into());
        epic.task_type = TaskType::Epic;
        if id == "cas-new-parent" {
            epic.branch = Some("epic/previous-cas-new-parent".into());
        }
        epic.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-retarget-fixture".into(),
            target_branch: target.into(),
        });
        store.add(&epic).unwrap();
    }
    let supervisor_service = CasService::new(core, None);
    for request in [
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_remove", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-new-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"}),
    ] {
        let response = supervisor_service
            .task(Parameters(serde_json::from_value(request).unwrap()))
            .await
            .unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
    }
    assert!(!git_ref_exists(p, "epic/current-cas-new-parent"));
    assert!(!git_commit_is_ancestor(
        p,
        &tip,
        "origin/epic/current-cas-new-parent"
    ));
    agents
        .register(&Agent::new_with_role(
            "retarget-worker-id".into(),
            "retarget-worker".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let worker = CasCore::with_daemon(root.clone(), None, None);
    worker.set_agent_id_for_testing("retarget-worker-id".into());
    let service = CasService::new(worker, None);
    let response = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"close", "id":task.id, "reason":"ready for review"}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        store.get(&task.id).unwrap().status,
        TaskStatus::AwaitingMerge,
        "{response:?}"
    );
    assert_eq!(response.is_error, Some(true));
    assert!(response.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff))));
    let message = format!("{response:?}");
    assert!(
        message.contains("epic/current-cas-new-parent")
            && !message.contains("epic/previous-cas-new-parent"),
        "close must name the same effective target as show: {message}"
    );

    // A previously inherited child target also follows the renamed lane.
    let mut parked = store.get(&task.id).unwrap();
    parked
        .deliverables
        .work_target
        .as_mut()
        .unwrap()
        .target_branch = "epic/previous-cas-new-parent".into();
    store.update(&parked).unwrap();
    let shown = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"show", "id":task.id, "brief":true}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    let shown = format!("{shown:?}");
    assert!(
        shown.contains("Target: project:cas-retarget-fixture @ epic/current-cas-new-parent"),
        "{shown}"
    );
    let epic = store.get("cas-new-parent").unwrap();
    let target = effective_close_work_target(&parked, Some(&epic)).unwrap();
    assert_eq!(target.target_branch, "epic/current-cas-new-parent");
    git(
        p,
        &[
            "push",
            "-q",
            "origin",
            &format!("{tip}:refs/heads/epic/current-cas-new-parent"),
        ],
    );
    let outcome =
        run_factory_branch_merge_gate(&parked, &base_req(&task.id), &target.target_branch, p);
    assert!(
        matches!(
            outcome,
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "merged delivery must pass the renamed target's ancestry gate: {outcome:?}"
    );

    // A frozen delivery target is repaired explicitly by its supervisor.
    let update = serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"});
    let refused = service
        .task(Parameters(serde_json::from_value(update.clone()).unwrap()))
        .await
        .unwrap_err();
    assert!(refused.message.contains("proof_scope_fix"), "{refused:?}");
    let mut repair = update;
    repair["proof_scope_fix"] = serde_json::json!(true);
    repair["reason"] = serde_json::json!("repair inherited target after epic rename");
    let refused = service
        .task(Parameters(serde_json::from_value(repair.clone()).unwrap()))
        .await
        .unwrap_err();

    assert_eq!(
        store.get(&task.id).unwrap().deliverables.work_target,
        parked.deliverables.work_target
    );
    env.set("CAS_AGENT_ROLE", "supervisor");
    let repaired = supervisor_service
        .task(Parameters(serde_json::from_value(repair).unwrap()))
        .await
        .unwrap();
    assert_ne!(repaired.is_error, Some(true), "{repaired:?}");
    let repaired = store.get(&task.id).unwrap();
    assert_eq!(repaired.status, TaskStatus::AwaitingMerge);
    assert!(repaired.same_parked_source(&parked));
    assert_eq!(
        repaired.deliverables.work_target.unwrap().target_branch,
        "epic/current-cas-new-parent"
    );
    let updated = supervisor_service.task(Parameters(serde_json::from_value(serde_json::json!({"action":"update", "id":"cas-new-parent", "target_branch":"epic/current-cas-new-parent"})).unwrap())).await.unwrap();
    assert_ne!(updated.is_error, Some(true), "{updated:?}");
    assert_eq!(
        store.get("cas-new-parent").unwrap().branch.as_deref(),
        Some("epic/current-cas-new-parent")
    );
}
