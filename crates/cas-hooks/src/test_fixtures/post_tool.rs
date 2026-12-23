//! Fixtures shared by `hooks_tests::post_tool` and `cas-cli/src/hooks_app_tests/post_tool.rs`.

use crate::HookOutput;

pub fn warning_output() -> HookOutput {
    HookOutput::with_post_tool_context("TMPFS WARNING".to_string())
}
