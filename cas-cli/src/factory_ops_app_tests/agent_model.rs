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
    let identity = || {
        let agents = crate::store::open_agent_store(&root).unwrap();
        crate::agent_model::AgentModel::from_agent(&agents.get("native-start").unwrap())
    };
    assert_eq!(identity().model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(identity().effort.as_deref(), Some("high"));

    // SessionStart waits on the daemon socket, so a /model switch made there
    // lands after the hook began and before it finishes.
    let socket = crate::mcp::socket::socket_path(&root);
    let daemon = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let during = std::thread::scope(|scope| {
        let switch = scope.spawn(|| {
            let _starting = daemon.accept().unwrap();
            let to_model = serde_json::from_value(serde_json::json!({
                "session_id":"native-start", "to_model":"claude-opus-5-6"
            }))
            .unwrap();
            crate::hooks::handle_hook("PostModelSwitch", to_model).unwrap();
            identity().model
        });
        crate::hooks::handle_hook("SessionStart", input).unwrap();
        switch.join().unwrap()
    });
    assert_eq!(during.as_deref(), Some("claude-opus-5-6"));
    assert_eq!(identity().model.as_deref(), Some("claude-opus-5-6"));
}
