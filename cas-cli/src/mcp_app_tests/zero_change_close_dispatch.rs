//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/zero_change_close_tests.rs` that need the `cas` application.

use cas_types::{Task, TaskRisk, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::zero_change_close_tests::{
    commit_file, git, head_sha, init_worker_repo_with_origin,
};

/// cas-defb: a no-code delivery is its validated external proof, not the
/// moving epic head. A sibling merge into the epic during review must not
/// stale its dispatch (three re-dispatches in 20 minutes on 2026-10-27).
#[tokio::test]
async fn no_code_dispatch_survives_a_sibling_merge_into_its_epic_cas_defb() {
    use crate::mcp::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/live", "main"]);
    git(p, &["push", "-q", "origin", "epic/live"]);

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-defb-fixture\"\n[verification]\nenabled = true\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-defb-supervisor";
    agents.register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let worker = "cas-defb-worker";
    agents.register(&Agent::new_with_role(
        worker.into(), "qa-worker".into(), AgentRole::Worker,
    )).unwrap();
    let mut task = Task::new("cas-defb-qa".into(), "no-code QA pass".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.into());
    task.task_type = TaskType::Chore;
    task.risk = vec![TaskRisk::None];
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/qa/ledger".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-defb-fixture".into(),
        target_branch: "epic/live".into(),
    });
    store.add(&task).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "QA ledger published",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id)
        .unwrap().unwrap_or_else(|| panic!("close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "epic/live"]);
    commit_file(p, "sibling.rs", "feat: an unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling", "-m", "merge sibling"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("a sibling merge into the epic must not stale a no-code dispatch");
    service.task(Parameters(request)).await.unwrap();
    let retry = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(retry.id, dispatch.id, "close retries must reuse the no-code dispatch");

    // cas-f43d (GH #1513 ask 4): a read-only investigation declared with
    // no_delivery, without the no-code note, is pinned the same way: the
    // epic tip moving and the checkout's uncommitted files changing must
    // not stale its dispatch.
    let mut sweep = Task::new("cas-f43d-sweep".into(), "read-only sweep".into());
    sweep.status = TaskStatus::InProgress;
    sweep.assignee = Some(worker.into());
    sweep.task_type = TaskType::Spike;
    sweep.risk = vec![TaskRisk::None];
    sweep.deliverables.work_target = task.deliverables.work_target.clone();
    // Like gabber's tasks, the worker started on a recorded lane at the
    // epic tip and committed nothing to it.
    git(p, &["branch", "factory/cas-defb-worker", "epic/live"]);
    git(p, &["push", "-q", "origin", "factory/cas-defb-worker"]);
    let lane = |target: &Option<WorkTarget>| Some(cas_types::FactoryBranchStart {
        work_target: target.clone().unwrap(), assignee: worker.into(),
        branch: "factory/cas-defb-worker".into(), base_sha: head_sha(p),
    });
    sweep.deliverables.factory_branch_start = lane(&sweep.deliverables.work_target);
    store.add(&sweep).unwrap();
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": sweep.id, "no_delivery": true,
        "reason": "read-only sweep; evidence in the artifact",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &sweep.id)
        .unwrap().unwrap_or_else(|| panic!("no-delivery close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");
    git(p, &["checkout", "-q", "-b", "factory/sibling-2", "epic/live"]);
    commit_file(p, "sibling2.rs", "feat: another unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling-2", "-m", "merge sibling 2"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    std::fs::write(p.join("scratch.md"), "uncommitted investigation notes").unwrap();
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("epic movement and uncommitted files must not stale a no-delivery dispatch");
    std::fs::remove_file(p.join("scratch.md")).unwrap();

}
