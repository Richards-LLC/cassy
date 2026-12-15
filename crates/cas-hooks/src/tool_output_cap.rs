//! cas-b143: the factory's shell-output cap for a Claude pane.
//!
//! Claude Code's own limit (`BASH_MAX_OUTPUT_LENGTH`) cannot spend a token
//! budget on the useful part of a result. Measured on 2.1.339: a successful
//! result over it is replaced by the first 2 KB and a file path, and a
//! failing one keeps 5000 characters from each end of only its first
//! `BASH_MAX_OUTPUT_LENGTH` characters, silently dropping the rest. So a
//! pane gets no such variable. Its PostToolUse hook shortens an oversized
//! successful Bash result to its head and tail, with the omitted size
//! counted, the way a Codex pane's `tool_output_token_limit` does.
//!
//! Results Claude has already saved to a file (past 30,000 characters, the
//! `persistedOutputPath` field) keep Claude's own preview and path; a failing
//! command's excerpt is never over 10,000 characters.

use cas_core::hooks::{HookInput, HookOutput};
use serde_json::Value;

/// Characters per token the cap assumes.
const CHARS_PER_TOKEN: usize = 4;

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
    let budget = cas_pty::tool_output_tokens()? as usize * CHARS_PER_TOKEN;
    let mut response = input.tool_response.clone()?;
    let fields = response.as_object_mut()?;
    if fields.contains_key("persistedOutputPath")
        || fields.get("isImage") == Some(&Value::Bool(true))
    {
        return None;
    }
    let kept = head_and_tail(fields.get("stdout")?.as_str()?, budget)?;
    fields.insert("stdout".to_string(), Value::String(kept));
    Some(response)
}

/// The first and last `budget / 2` characters of `text` around a count of
/// what was left out; `None` when `text` fits.
fn head_and_tail(text: &str, budget: usize) -> Option<String> {
    let total = text.chars().count();
    if total <= budget {
        return None;
    }
    let half = budget / 2;
    let head_end = text.char_indices().nth(half)?.0;
    let tail_start = text.char_indices().nth(total - half)?.0;
    let omitted_tokens = (total - 2 * half).div_ceil(CHARS_PER_TOKEN);
    Some(format!(
        "{}\n… ~{omitted_tokens} tokens omitted …\n{}",
        &text[..head_end],
        &text[tail_start..]
    ))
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

    /// The measured shape of Claude 2.1.339's result for `seq 1 4000` (18,892
    /// characters, a third past a 4000-token cap's 16,000).
    #[test]
    fn an_oversized_success_keeps_its_head_and_tail_and_counts_the_rest() {
        let mut env = TestEnvGuard::new();
        env.set(TOOL_OUTPUT_TOKENS_ENV, "4000");
        let numbers: Vec<String> = (1..=4000).map(|n| n.to_string()).collect();
        let stdout = numbers.join("\n");
        let result =
            bash_result(serde_json::json!({"stdout": stdout, "stderr": "", "interrupted": false}));

        let kept = stdout_the_model_reads(&result).expect("over the cap, so shortened");

        assert!(kept.starts_with("1\n2\n3\n"), "the head survives");
        assert!(kept.ends_with("\n3999\n4000"), "the final line survives");
        let omitted = (stdout.chars().count() - 16_000).div_ceil(4);
        assert!(
            kept.contains(&format!("~{omitted} tokens omitted")),
            "{kept}"
        );
        assert!(
            kept.chars().count() < 16_100,
            "within the cap plus its marker"
        );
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
