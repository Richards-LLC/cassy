//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs` that need the `cas` application.

use serde_json::json;

use crate::hooks::{HookInput, handle_post_tool_use};
use crate::test_env_guard::TestEnvGuard;

#[test]
fn supervisor_post_tool_use_resets_factory_progress_clock() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "post-tool-supervisor");
    env.set("CAS_AGENT_NAME", "supervisor");

    super::fixtures::write_session_metadata(
        "post-tool-supervisor",
        std::process::id(),
        None,
        Some("/tmp/project"),
    )
    .unwrap();

    let input = HookInput {
        session_id: "post-tool-supervisor-session".to_string(),
        cwd: "/tmp/project".to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Read".to_string()),
        tool_input: Some(json!({ "file_path": "src/lib.rs" })),
        ..Default::default()
    };
    handle_post_tool_use(&input, Some(&env.home().join(".cas"))).unwrap();

    assert!(
        super::fixtures::session_has_supervisor_mcp_call("post-tool-supervisor").unwrap(),
        "a supervisor Read PostToolUse event must refresh factory progress"
    );
}
