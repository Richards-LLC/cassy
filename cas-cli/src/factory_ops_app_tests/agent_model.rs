//! Hook-driven native model observation (moved from `cas_factory_ops::agent_model`).

use crate::delivery_app_tests::project_hold::ProjectHoldHooks;
use crate::factory_build_routing::Application;

#[test]
fn session_start_records_native_model_over_launch_default() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("native-model");
    let root = crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_NAME", "native-lead");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    env.set("CAS_FACTORY_SUPERVISOR_MODEL", "stale-launch");
    env.set("CAS_FACTORY_SUPERVISOR_EFFORT", "low");
    env.remove("CLAUDE_EFFORT");
    let input = serde_json::from_value(serde_json::json!({
        "session_id":"native-start", "hook_event_name":"SessionStart", "cwd":project,
        "model":"claude-opus-5-5", "effort":{"level":"high"}
    }))
    .unwrap();
    Application.session_start(&input, &root).unwrap();
    let agent = crate::store::open_agent_store(&root)
        .unwrap()
        .get("native-start")
        .unwrap();
    let identity = crate::agent_model::AgentModel::from_agent(&agent);
    assert_eq!(identity.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(identity.effort.as_deref(), Some("high"));
}
