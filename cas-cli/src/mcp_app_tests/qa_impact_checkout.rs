//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/qa_impact_tests.rs` that need the `cas` application.

use crate::mcp::{CasCore, CasService};
use rmcp::handler::server::wrapper::Parameters;
pub(super) use crate::mcp::test_fixtures::qa_impact_checkout::*;
use crate::mcp::test_fixtures::qa_impact_checkout::fixture;

#[tokio::test]
async fn cas_598f_finding_labels_validate_the_assigned_registry() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, _worker_service, task, _worker) = fixture(&mut env);
    registry(dir.path(), "PRIMARY-J");
    // Priority changes remain supervisor-only. The supervisor's checkout
    // also must not replace the task's assigned worker registry.
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "supervisor");
    env.set("CAS_CLONE_PATH", dir.path());
    let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
    let mut supervisor = cas_types::Agent::new_with_role("supervisor-session".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.pid = Some(std::process::id());
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id);
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
    let updated = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"update", "id":task.id, "labels":"severity:broken,reach:main,journey:WORKER-J",
    })).unwrap())).await.unwrap();
    assert_eq!(updated.is_error, Some(false));
    let store = crate::store::open_task_store(&dir.path().join(".cas")).unwrap();
    assert_eq!(store.get(&task.id).unwrap().priority.0, 1);
    let before = store.get(&task.id).unwrap();
    let error = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"update", "id":task.id, "labels":"reach:main,journey:PRIMARY-J",
    })).unwrap())).await.unwrap_err();
    assert_eq!(error.data.unwrap()["rule_id"], "finding_main_journey_required");
    assert_eq!(store.get(&task.id).unwrap().labels, before.labels);
    assert_eq!(store.get(&task.id).unwrap().priority, before.priority);
}
