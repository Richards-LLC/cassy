//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs` that need the `cas` application.

use serde_json::json;

use crate::hooks::{HookInput, handle_post_tool_use};
use crate::test_env_guard::TestEnvGuard;
use crate::hooks::HookOutput;
use crate::hooks::handlers::handlers_middle::{handle_post_tool_use_with_test_guardrail, post_tool_context};
use std::cell::Cell;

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

fn write_input() -> HookInput {
    HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: "/tmp".to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(json!({
            "file_path": "/tmp/out.bin",
            "content": "large content"
        })),
        ..Default::default()
    }
}

fn context(output: &HookOutput) -> String {
    post_tool_context(output).unwrap_or_default().to_string()
}

fn warning_output() -> HookOutput {
    HookOutput::with_post_tool_context("TMPFS WARNING".to_string())
}

#[test]
fn post_tool_guardrail_warning_survives_capture_allowlist_skip() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[hooks]\ncapture_tools = [\"Bash\"]\n",
    )
    .unwrap();

    let output = handle_post_tool_use_with_test_guardrail(
        &write_input(),
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_guardrail_warning_returns_after_normal_bash_side_effects() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    let input = HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(json!({ "command": "dd if=/dev/zero of=/tmp/blob" })),
        tool_response: Some(json!({ "exitCode": 0 })),
        ..Default::default()
    };

    let output = handle_post_tool_use_with_test_guardrail(
        &input,
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_guardrail_warning_survives_capture_disabled() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[hooks]\ncapture_enabled = false\n",
    )
    .unwrap();

    let output = handle_post_tool_use_with_test_guardrail(
        &write_input(),
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_does_not_run_guardrail_for_read_hot_path() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    let called = Cell::new(false);
    let input = HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Read".to_string()),
        tool_input: Some(json!({ "file_path": "src/lib.rs" })),
        ..Default::default()
    };

    let output = handle_post_tool_use_with_test_guardrail(
        &input,
        Some(tmp.path()),
        |_cas_root, _input| {
            called.set(true);
            Some(warning_output())
        },
    )
    .unwrap();

    assert!(!called.get(), "Read must not enter tmpfs guardrail");
    assert!(post_tool_context(&output).is_none());
    assert!(
        !tmp.path().join("tmpfs_guardrail").exists(),
        "Read hot path must not touch guardrail state"
    );
}
