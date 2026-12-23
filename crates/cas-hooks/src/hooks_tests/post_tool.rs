//! `post_tool` tests that need nothing from the `cas` application.

use serde_json::json;
use crate::HookInput;
use crate::handlers::handlers_middle::{handle_post_tool_use_with_test_guardrail, post_tool_context};
use std::cell::Cell;
use crate::test_fixtures::post_tool::*;

#[test]
fn post_tool_does_not_run_guardrail_for_read_hot_path() {
    let _env = crate::test_fixtures::app::home_env();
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
