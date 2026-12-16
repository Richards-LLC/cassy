//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/supervisor_foreground_guard.rs` that need the `cas` application.

use crate::hooks::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use crate::test_support::{pretool_blocked as blocked, pretool_warned as warned};
use cas_core::hooks::types::HookInput;

fn refusal_codes(tool_input: serde_json::Value) -> Option<Vec<&'static str>> {
    refusal_codes_as(tool_input, None)
}

fn refusal_codes_as(tool_input: serde_json::Value, agent_id: Option<&str>) -> Option<Vec<&'static str>> {
    let input = HookInput {
        session_id: "supervisor-foreground-fixture".into(),
        cwd: "/test".into(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Bash".into()),
        tool_input: Some(tool_input),
        agent_role: Some("supervisor".into()),
        agent_id: agent_id.map(Into::into),
        ..HookInput::default()
    };
    let output = handle_pre_tool_use(&input, None).unwrap();
    assert!(!blocked(&output), "a demoted guard never blocks");
    Some(warned(&output)).filter(|codes| !codes.is_empty())
}

#[test]
fn cas_5495_pid_waits_and_one_off_process_searches_are_allowed() {
    let _env = TestEnvGuard::temp_home();
    for command in [
        "pgrep -f cargo",
        "while pgrep cargo; do sleep 5; done",
        "while kill -0 12345 2>/dev/null; do sleep 5; done",
        "cas wait --log build.log --until 'Finished'",
        "git commit -m 'stop the while pgrep -f loop: do done'",
    ] {
        let tool_input = serde_json::json!({"command": command, "run_in_background": true});
        assert!(!refusal_codes(tool_input).unwrap_or_default().contains(&"H-51"), "{command}");
    }
}
