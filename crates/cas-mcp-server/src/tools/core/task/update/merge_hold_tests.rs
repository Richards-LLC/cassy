use cas_types::{Agent, AgentRole, Task, TaskStatus};
use chrono::{Duration, Utc};

async fn update(core: &crate::mcp::CasCore, patch: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    core.cas_task_update_with_delivery_mode(
        serde_json::from_value(serde_json::json!({"id": "cas-6f92"})).unwrap(),
        None, None, false, None, Some(patch), None, None, false,
    ).await
}

/// GH #2278: only a live supervisor holds a parked delivery, for a
/// bounded time. Cassy stamps the supervisor and the parked anchor and
/// records the owner and reason on the task.
#[tokio::test]
async fn only_a_supervisor_holds_a_parked_delivery_gh2278() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let lead = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    let agents = lead.open_agent_store().unwrap();
    let supervisor = Agent::new_with_role("hold-supervisor".into(), "lead-2278".into(), AgentRole::Supervisor);
    let worker = Agent::new_with_role("hold-worker".into(), "worker-2278".into(), AgentRole::Worker);
    agents.register(&supervisor).unwrap();
    agents.register(&worker).unwrap();
    let store = crate::store::open_task_store_local(&root).unwrap();
    let anchor = "6f92".repeat(10);
    let mut parked = Task::new("cas-6f92".into(), "Awaiting an external review".into());
    (parked.status, parked.assignee) = (TaskStatus::AwaitingMerge, Some(worker.name.clone()));
    parked.deliverables.factory_branch_anchor = Some(anchor.clone());
    store.add(&parked).unwrap();
    let until = Utc::now() + Duration::hours(12);
    let hold = |until: chrono::DateTime<Utc>| serde_json::json!({"merge_hold": {"owner": "Ben", "reason": "GitHub review of prompt text", "until": until}});
    let held = || store.get_execution_state("cas-6f92").unwrap().and_then(|state| state.get("merge_hold").cloned());

    let assignee = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    assignee.set_agent_id_for_testing(worker.id.clone());
    assert!(update(&assignee, hold(until)).await.is_err(), "a worker cannot hold its own delivery");
    lead.set_agent_id_for_testing(supervisor.id.clone());
    for until in [Utc::now() - Duration::minutes(1), Utc::now() + Duration::days(8)] {
        assert!(update(&lead, hold(until)).await.is_err(), "unbounded or past deadline {until}");
    }
    let forged = serde_json::json!({"merge_hold": {"owner": "Ben", "reason": "r", "until": until, "anchor": anchor}});
    assert!(update(&lead, forged).await.is_err(), "the anchor is stamped, never supplied");
    assert!(held().is_none());

    update(&lead, hold(until)).await.unwrap_or_else(|error| panic!("{}", error.message));
    let stored: cas_types::TaskMergeHold = serde_json::from_value(held().unwrap()).unwrap();
    assert_eq!(stored, cas_types::TaskMergeHold {
        owner: "Ben".into(), reason: "GitHub review of prompt text".into(), until,
        supervisor: supervisor.name.clone(), anchor,
    });
    let notes = store.get("cas-6f92").unwrap().notes;
    assert!(notes.contains("Ben") && notes.contains("GitHub review of prompt text"), "{notes}");

    // Only a parked delivery can be held.
    let mut working = store.get("cas-6f92").unwrap();
    working.status = TaskStatus::InProgress;
    store.update(&working).unwrap();
    update(&lead, serde_json::json!({"merge_hold": null})).await.unwrap_or_else(|error| panic!("{}", error.message));
    assert!(update(&lead, hold(until)).await.is_err());
    assert!(held().is_none());
}
