//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs` that need the `cas` application.

use cas_types::{Agent, AgentRole, Task, TaskStatus, VerificationProofBoundary, VerificationStatus};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::CasCore;
use crate::test_env_guard::TestEnvGuard;

fn fixture(
    env: &mut TestEnvGuard,
) -> (
    tempfile::TempDir,
    CasCore,
    Task,
    cas_types::VerificationDispatch,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    agents
        .register(&Agent::new_with_role(
            "review-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("review-supervisor".into());
    let mut task = Task::new("cas-5dc0-fixture".into(), "Review lifecycle fixture".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("implementer".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    task.deliverables.parked_branch = Some("factory/implementer".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root,
        &task.id,
        "implementer",
        "review-supervisor",
        &VerificationProofBoundary {
            receipt_id: Some(cas_store::delivery_cycles(&root, &task.id).unwrap().pop().unwrap().cycle_id),
            ..VerificationProofBoundary::task()
        },
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    (dir, core, task, dispatch)
}

#[tokio::test]
async fn cas_ce3e_dead_active_verifier_allows_supervisor_verdict() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, task, dispatch) = fixture(&mut env);
    let mut process = crate::bounded_process::Command::new("sh")
        .args(["-c", "exit 0"]).spawn().unwrap();
    let mut child = Agent::new_sub_agent(
        "exited-verifier".into(), "task-verifier".into(), "review-supervisor".into(),
    );
    child.pid = Some(process.id());
    crate::mcp::daemon::stamp_pid_fingerprint(&mut child, process.id());
    process.wait().unwrap();
    core.open_agent_store().unwrap().register(&child).unwrap();
    let issued = cas_store::issue_verifier_capability(
        &core.cas_root, &task.id, "review-supervisor",
    ).unwrap();
    cas_store::bind_verifier_capability(&core.cas_root, &issued.token, &child.id).unwrap();
    cas_store::claim_verification_dispatch(
        &core.cas_root, &task.id, "review-supervisor", &child.id, &issued.capability.id,
    ).unwrap();
    let input = cas_core::hooks::HookInput {
        hook_event_name: "PreToolUse".into(),
        session_id: "review-supervisor".into(),
        agent_role: Some("supervisor".into()),
        cwd: core.cas_root.parent().unwrap().to_string_lossy().into_owned(),
        tool_name: Some("Agent".into()),
        tool_use_id: Some("replacement-verifier".into()),
        tool_input: Some(serde_json::json!({
            "subagent_type":"task-verifier", "prompt":format!("Verify task {}", task.id),
        })),
        ..Default::default()
    };
    let hook = crate::hooks::handlers::handle_pre_tool_use(&input, Some(&core.cas_root)).unwrap();
    assert_ne!(serde_json::to_value(hook).unwrap()["hookSpecificOutput"]["permissionDecision"], "deny");
    let result = core.cas_verification_add(Parameters(
        serde_json::from_value(serde_json::json!({
            "task_id":task.id,"dispatch_id":dispatch.id,
            "status":"rejected","summary":"Recover after verifier exit",
            "issues":"[{\"file\":\"src/lib.rs\",\"category\":\"correctness\",\"impact\":\"correctness\",\"problem\":\"incomplete\",\"triage\":{\"reach\":\"secondary\",\"repro\":\"cargo test lib fails\"}}]"
        })).unwrap(),
    )).await.expect("an exited verifier cannot block a supervisor verdict");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let recorded = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id)
        .unwrap().unwrap();
    assert_eq!(recorded.status, VerificationStatus::Rejected);
    assert_eq!(recorded.provenance, cas_types::VerificationProvenance::SupervisorDirect);
}
