//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/lifecycle_tests.rs` that need the `cas` application.

use cas_types::AgentRole;

use crate::mcp::tools::service::factory_ops::ui_hooks::Application;
use crate::mcp::{CasCore, CasService};

fn worker_named(name: &str, id: &str) -> cas_types::Agent {
    let mut agent = cas_types::Agent::new(id.to_string(), name.to_string());
    agent.role = AgentRole::Worker;
    // The reporter's worker had just closed its last task: idle, no task
    // assigned. If identity resolution filtered on a non-idle state this
    // is the case that would fail.
    agent.status = cas_types::AgentStatus::Idle;
    agent
}

// GH #1362: fresh registry heartbeats can outlive the owning daemon.
fn adopted_fleet_gh1362(
    caller: &str,
) -> (
    crate::test_env_guard::TestEnvGuard,
    CasService,
    cas_types::Agent,
) {
    use cas_types::{Dependency, DependencyType, Task, TaskType};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "adopter-session");
    env.set("CAS_AGENT_NAME", "adopter");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_SUPERVISOR_NAME", "old-supervisor");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for (name, session) in [
        ("old-supervisor", "dead-session"),
        ("adopter", "adopter-session"),
    ] {
        let mut supervisor = worker_named(name, &format!("id-{name}"));
        supervisor.role = AgentRole::Supervisor;
        supervisor.factory_session = Some(session.into());
        agents.register(&supervisor).unwrap();
    }
    let mut worker = worker_named("orphan-worker", "orphan-id");
    worker.factory_session = Some("dead-session".into());
    worker.metadata.insert("worker_cli".into(), "claude".into());
    agents.register(&worker).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = Task::new("cas-adopted-epic".into(), "Adopted epic".into());
    epic.task_type = TaskType::Epic;
    epic.epic_verification_owner = Some("adopter".into());
    tasks.add(&epic).unwrap();
    let mut task = Task::new("cas-orphan-work".into(), "Orphan work".into());
    task.assignee = Some(worker.name.clone());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    agents.add_working_epic(&worker.id, &epic.id).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            task.id,
            epic.id,
            DependencyType::ParentChild,
        ))
        .unwrap();
    let mut metadata = Application::create_metadata(
        "dead-session",
        i32::MAX as u32,
        "old-supervisor",
        std::slice::from_ref(&worker.name),
        env.home().to_str(),
    );
    metadata.daemon_pid_starttime = Some(1);
    Application::ensure_sessions_dir().unwrap();
    std::fs::write(
        Application::metadata_path("dead-session"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    Application::init_team(
        "dead-session",
        std::slice::from_ref(&worker.name),
        env.home(),
        "old-supervisor",
    )
    .unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.set_agent_id_for_testing(if caller == "orphan-id" {
        caller.into()
    } else {
        format!("id-{caller}")
    });
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (env, service, worker)
}

#[tokio::test]
async fn adopter_delivers_to_original_claude_inbox_gh1362() {
    let (mut env, service, worker) = adopted_fleet_gh1362("adopter");
    let request = serde_json::from_value(serde_json::json!({
        "action": "message", "target": worker.name,
        "summary": "recovery", "message": "Preserve your committed work"
    }))
    .unwrap();
    service.message_send(request).await.unwrap();
    let queue = crate::store::open_prompt_queue_store(&service.inner.cas_root).unwrap();
    let row = queue
        .latest_session_activity("dead-session")
        .unwrap()
        .unwrap();
    assert!(
        Application::inbox_has_unread_copy("dead-session", &worker.name, "supervisor", &row),
        "orphan Claude must receive its body in the original team inbox"
    );
    env.set("CAS_AGENT_NAME", &worker.name);
    env.set("CAS_FACTORY_SESSION", "dead-session");
    env.set("CAS_AGENT_ROLE", "worker");
    let input = cas_core::hooks::types::HookInput {
        hook_event_name: "PostToolUse".into(),
        agent_role: Some("worker".into()),
        ..Default::default()
    };
    let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
    let context =
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox_after_tool_result(
            Some(&service.inner.cas_root), &input, None, &mut budget,
        )
        .and_then(|outcome| outcome.text)
        .expect("the next actual tool boundary renders the recovery body");
    assert!(context.contains("Preserve your committed work"));
    let queue = crate::store::open_prompt_queue_store(&service.inner.cas_root).unwrap();
    let report = queue.message_delivery_report(row.id).unwrap().unwrap();
    assert_eq!(
        report.recipient_receipt,
        Some(cas_store::SurfacingSource::HookSurfaced)
    );
    let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
    assert!(
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox_after_tool_result(
            Some(&service.inner.cas_root), &input, None, &mut budget,
        )
        .and_then(|outcome| outcome.text).is_none(),
        "a second hook cannot render the same recovery body again"
    );
}
