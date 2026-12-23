use crate::support::*;
use cas::mcp::CasService;
use cas::store::open_task_store;
use cas::types::{AgentRole, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;

fn task_req(value: serde_json::Value) -> cas_mcp::TaskRequest {
    serde_json::from_value(value).unwrap()
}

/// OpenCode has no verifier child, so its supervisor records the epic verdict.
/// The refusal must name that call in OpenCode's spelling, and it must work.
#[tokio::test]
async fn an_opencode_supervisor_can_review_and_close_its_epic() {
    let mut test_env = TestEnvGuard::temp_home();
    let (temp, service) = setup_cas_as(&mut test_env, AgentRole::Supervisor);
    let cas_dir = temp.path().join(".cas");
    let service = CasService::new(service, None);
    let _env = ScopedFactoryEnv::apply(&mut test_env, &[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("opencode")),
    ]);
    let task = async |request: serde_json::Value| extract_text(service.task(Parameters(task_req(request))).await.unwrap());

    let created = task(serde_json::json!({"action": "create", "title": "epic", "task_type": "epic", "risk": "none"})).await;
    let id = extract_task_id(&created).unwrap().to_string();
    task(serde_json::json!({"action": "start", "id": id})).await;
    let close = serde_json::json!({"action": "close", "id": id, "reason": "all child tasks complete"});

    let refused = task(close.clone()).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &id).unwrap().expect("a review is owed");
    let call = format!(" cas_verification action=add task_id={id} dispatch_id={}", dispatch.id);
    assert!(refused.contains(&call), "{refused}");

    let verdict = serde_json::json!({
        "action": "add", "task_id": id, "dispatch_id": dispatch.id,
        "status": "approved", "summary": "Reviewed.", "verification_type": "epic",
    });
    service.verification(Parameters(serde_json::from_value(verdict).unwrap())).await.expect("record the verdict");
    let closed = task(close).await;
    assert_eq!(open_task_store(&cas_dir).unwrap().get(&id).unwrap().status, TaskStatus::Closed, "{closed}");
}
