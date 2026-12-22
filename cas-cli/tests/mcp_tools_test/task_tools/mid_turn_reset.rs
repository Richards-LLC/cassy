use super::operations::make_task_create_req;
use crate::support::*;
use cas::store::open_agent_store;
use rmcp::handler::server::wrapper::Parameters;

/// cas-9f8e: a worker in one long turn sends no heartbeat. Its live process
/// keeps its task when someone calls reset without `force`.
#[tokio::test]
async fn test_reset_keeps_the_task_of_a_mid_turn_worker_with_a_stale_heartbeat() {
    let mut test_env = TestEnvGuard::temp_home();
    let (temp, service) = setup_cas(&mut test_env);
    let cas_dir = temp.path().join(".cas");
    let task_store = cas::store::open_task_store(&cas_dir).expect("open task store");

    let mut worker =
        cas::types::Agent::new("mid-turn-9f8e".to_string(), "mid-turn-worker".to_string());
    worker.role = cas::types::AgentRole::Worker;
    worker.pid = Some(std::process::id());
    worker.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(100);
    open_agent_store(&cas_dir)
        .unwrap()
        .register(&worker)
        .unwrap();

    let created = service
        .cas_task_create(Parameters(make_task_create_req(
            "Mid-turn reset (cas-9f8e)",
        )))
        .await
        .expect("create task");
    let task_id = extract_task_id(&extract_text(created))
        .expect("task id")
        .to_string();
    let mut task = task_store.get(&task_id).unwrap();
    task.assignee = Some("mid-turn-worker".to_string());
    task.status = cas::types::TaskStatus::InProgress;
    task_store.update(&task).unwrap();

    let res = service
        .cas_task_reset(Parameters(cas::mcp::tools::TaskReleaseRequest {
            task_id: task_id.clone(),
            force: None,
        }))
        .await
        .expect("reset answers");
    let text = extract_text(res);
    assert!(text.contains("SAFETY GUARD"), "{text}");
    let after = task_store.get(&task_id).unwrap();
    assert_eq!(after.status, cas::types::TaskStatus::InProgress);
    assert_eq!(after.assignee.as_deref(), Some("mid-turn-worker"));
}
