//! cas-b143: the factory's shell-output cap for a Claude pane.
//!
//! Claude Code's own limit (`BASH_MAX_OUTPUT_LENGTH`) cannot spend a token
//! budget on the useful part of a result. Measured on 2.1.339: a successful
//! result over it is replaced by the first 2 KB and a file path, and a
//! failing one keeps 5000 characters from each end of only its first
//! `BASH_MAX_OUTPUT_LENGTH` characters, silently dropping the rest. So a
//! pane gets no such variable. Its PostToolUse hook shortens an oversized
//! successful Bash result to its head and tail, with the original size
//! counted, the way a Codex pane's `tool_output_token_limit` does.
//!
//! Results Claude has already saved to a file (past 30,000 characters, the
//! `persistedOutputPath` field) keep Claude's own preview and path; a failing
//! command's excerpt is never over 10,000 characters.

use cas_core::hooks::{HookInput, HookOutput};
use cas_runtime::tool_preview::{preview_text, text_budget};
use serde_json::Value;

/// `output`, shortening the Bash result in `input` when the pane's cap
/// (`CAS_FACTORY_TOOL_OUTPUT_TOKENS`) is set and the result is over it.
pub(crate) fn cap_bash_result(output: HookOutput, input: &HookInput) -> HookOutput {
    match capped_response(input) {
        Some(response) => output.with_updated_tool_output(response),
        None => output,
    }
}

fn capped_response(input: &HookInput) -> Option<Value> {
    if input.tool_name.as_deref() != Some("Bash")
        || crate::harness_policy::own_harness_from_env() != cas_mux::SupervisorCli::Claude
    {
        return None;
    }
    let budget = text_budget()?;
    let mut response = input.tool_response.clone()?;
    let fields = response.as_object_mut()?;
    if fields.contains_key("persistedOutputPath")
        || fields.get("isImage") == Some(&Value::Bool(true))
    {
        return None;
    }
    let stdout = fields
        .get("stdout")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let stderr = fields
        .get("stderr")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if stdout.len() + stderr.len() <= budget {
        return None;
    }
    // A short stream keeps its share intact. Split the rest between long streams.
    let err_budget = stderr
        .len()
        .min((budget / 2).max(budget.saturating_sub(stdout.len())));
    let out = preview_text(stdout, budget - err_budget);
    let err = preview_text(stderr, err_budget);
    if out.is_none() && err.is_none() {
        return None;
    }
    if let Some(text) = out {
        fields.insert("stdout".into(), Value::String(text));
    }
    if let Some(text) = err {
        fields.insert("stderr".into(), Value::String(text));
    }
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;
    use cas_pty::TOOL_OUTPUT_TOKENS_ENV;

    fn bash_result(response: Value) -> HookInput {
        serde_json::from_value(serde_json::json!({
            "session_id": "s", "cwd": "/tmp", "hook_event_name": "PostToolUse",
            "tool_name": "Bash", "tool_input": {"command": "seq 1 4000"},
            "tool_response": response,
        }))
        .unwrap()
    }

    fn stdout_the_model_reads(input: &HookInput) -> Option<String> {
        let wire = serde_json::to_value(cap_bash_result(HookOutput::empty(), input)).unwrap();
        let stdout = &wire["hookSpecificOutput"]["updatedToolOutput"]["stdout"];
        stdout.as_str().map(str::to_string)
    }

    #[test]
    fn an_oversized_success_keeps_its_head_and_tail_and_saves_both_streams() {
        let mut env = TestEnvGuard::temp_home();
        let home = env.home().to_owned();
        env.set("TMPDIR", &home);
        env.set(TOOL_OUTPUT_TOKENS_ENV, "4000");
        let stdout = (1..=4000)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let stderr = format!("warning {} last diagnostic", "猫".repeat(4000));
        let input = bash_result(serde_json::json!({
            "stdout": stdout, "stderr": stderr, "interrupted": false, "isImage": false
        }));
        let wire = serde_json::to_value(cap_bash_result(HookOutput::empty(), &input)).unwrap();
        let result = &wire["hookSpecificOutput"]["updatedToolOutput"];
        assert_eq!(result["isImage"], false);
        assert_eq!(result["interrupted"], false);
        for (key, original) in [("stdout", stdout), ("stderr", stderr)] {
            let kept = result[key].as_str().unwrap();
            assert!(kept.len() <= 8000 && kept.starts_with(&original[..5]));
            assert!(kept.ends_with(&original[original.len() - 5..]));
            assert!(kept.contains(&format!("{} bytes total", original.len())));
            let path = kept
                .split_once("full output at ")
                .unwrap()
                .1
                .lines()
                .next()
                .unwrap();
            assert_eq!(std::fs::read_to_string(path).unwrap(), original);
        }
    }

    #[test]
    fn a_result_within_the_cap_or_outside_its_scope_is_left_alone() {
        let mut env = TestEnvGuard::new();
        env.set(TOOL_OUTPUT_TOKENS_ENV, "4000");
        let big = "x".repeat(20_000);
        let fits = bash_result(serde_json::json!({"stdout": "x".repeat(16_000)}));
        let saved = bash_result(serde_json::json!({"stdout": big, "persistedOutputPath": "/f"}));
        let image = bash_result(serde_json::json!({"stdout": big, "isImage": true}));
        let mut other_tool = bash_result(serde_json::json!({"stdout": big}));
        other_tool.tool_name = Some("Read".into());
        for input in [fits, saved, image, other_tool] {
            assert_eq!(stdout_the_model_reads(&input), None);
        }

        env.set(TOOL_OUTPUT_TOKENS_ENV, "0");
        assert_eq!(
            stdout_the_model_reads(&bash_result(serde_json::json!({"stdout": big}))),
            None
        );
    }
}
