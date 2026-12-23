//! `worker_commit_guard` tests that need nothing from the `cas` application.

use crate::handle_pre_tool_use;
use crate::store::{open_agent_store, open_task_store};
use crate::types::{Agent, AgentRole, Task};

/// cas-beaf incident (cas-06f53): the daemon's bound verifier claimed the
/// dispatch, then the factory supervisor spawned a second task-verifier.
/// That spawn is refused while the bound verifier runs, and allowed again
/// once it has finished.
#[test]
fn factory_verifier_spawn_waits_for_the_running_bound_verifier_cas_beaf() {
    let _env = crate::test_fixtures::app::home_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    let cas_root = crate::store::init_cas_dir(tmp.path()).expect("init cas");
    let agents = open_agent_store(&cas_root).expect("agent store");
    let owner = Agent::new_with_role("factory-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    agents.register(&owner).expect("register supervisor");
    open_task_store(&cas_root)
        .expect("task store")
        .add(&Task::new("cas-beaf-two".into(), "Two verifiers".into()))
        .expect("task");
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_root, "cas-beaf-two", &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    )
    .expect("dispatch");
    let bound = Agent::new_sub_agent(format!("task-verifier-{}", dispatch.id), "task-verifier".into(), owner.id.clone());
    cas_store::issue_server_verifier_handoff(&cas_root, "cas-beaf-two", &dispatch.id, &owner.id, "daemon")
        .expect("handoff");
    cas_store::bind_server_verifier_handoff_and_register_child(&cas_root, &owner.id, &bound)
        .expect("bound verifier claims the dispatch");

    let mut input = crate::HookInput::default();
    input.hook_event_name = "PreToolUse".to_string();
    input.session_id = owner.id.clone();
    input.agent_role = Some("supervisor".into());
    input.cwd = tmp.path().to_string_lossy().to_string();
    input.tool_name = Some("Agent".to_string());
    input.tool_use_id = Some("tool-use-second-verifier".to_string());
    input.tool_input = Some(serde_json::json!({
        "subagent_type": "task-verifier", "prompt": "Verify task cas-beaf-two"
    }));
    let decision = |input: &crate::HookInput| {
        serde_json::to_value(handle_pre_tool_use(input, Some(&cas_root)).expect("pretool"))
            .expect("serialize")["hookSpecificOutput"]
            .clone()
    };
    let refused = decision(&input);
    assert_ne!(refused["permissionDecision"], "deny", "{refused}");
    assert!(refused["additionalContext"].as_str().is_some_and(|context| crate::gates::codes_in(context).contains(&"H-34")), "{refused}");

    agents.graceful_shutdown(&bound.id).expect("bound verifier finished");
    assert_ne!(decision(&input)["permissionDecision"], "deny");
}
