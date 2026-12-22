//! Input-bound close gate facts in the existing task execution state.
use std::path::Path;

use anyhow::Result;
pub(crate) use cas_types::TaskCloseRefusal as Refusal;
use cas_types::TaskStatus;
use rmcp::model::CallToolResult;
use serde_json::Value;

pub use cas_landing::close_refusal::{BATCH_CLOSE_RULE, current, key};
pub(super) use cas_landing::close_refusal::from_state;
use cas_landing::close_refusal::input_digest;

/// Give an actual gate a machine identity at its rejecting branch. Ordinary
/// parameter errors and park handoffs never acquire a gate identity here.
pub fn gate(code: &str, next_action: &str, message: impl Into<String>) -> CallToolResult {
    let mut result = CallToolResult::error(vec![rmcp::model::ContentBlock::text(message.into())]);
    result.structured_content = Some(serde_json::json!({
        "code": code, "next_action": next_action, "operator_action_required": false,
    }));
    result
}

/// Called after every close path, including early gates and background closes.
/// A refused tool answer is a gate even before it gains specific metadata.
/// Protocol errors (including INVALID_PARAMS/INVALID_REQUEST), successful
/// closes and park handoffs clear the previous gate fact.
pub fn record(
    root: &Path,
    id: &str,
    result: &Result<CallToolResult, rmcp::ErrorData>,
) -> Result<()> {
    use super::lifecycle::close_ops::is_merge_handoff;
    let metadata = match result {
        Ok(answer)
            if answer.is_error == Some(true)
                && !answer.content.iter().any(|content| {
                    matches!(content,
                rmcp::model::ContentBlock::Text(text) if text.text.lines().any(is_merge_handoff))
                }) =>
        {
            Some(answer.structured_content.clone().unwrap_or(Value::Null))
        }
        _ => None,
    };
    let store = crate::store::open_task_store_local(root)?;
    let task = store.get(id)?;
    let refusal = metadata.and_then(|metadata| {
        if task.is_terminal() || task.status == TaskStatus::AwaitingMerge {
            return None;
        }
        let code = metadata
            .get("rule_id")
            .or_else(|| metadata.get("code"))
            .and_then(Value::as_str)
            .filter(|code| !code.trim().is_empty())
            .unwrap_or("close_gate");
        Some(Refusal {
            code: code.to_string(),
            next_action: metadata
                .get("next_action")
                .and_then(Value::as_str)
                .filter(|action| !action.trim().is_empty())
                .unwrap_or("resolve_close_gate")
                .to_string(),
            operator_action_required: metadata
                .get("operator_action_required")
                .and_then(Value::as_bool)
                == Some(true)
                || metadata.get("required_actor").and_then(Value::as_str) == Some("operator"),
            input_digest: input_digest(&task),
        })
    });
    if refusal.is_some()
        || store
            .get_execution_state(id)?
            .is_some_and(|state| state.get("close_refusal").is_some())
    {
        store.patch_execution_state(id, &serde_json::json!({"close_refusal": refusal}))?;
    }
    Ok(())
}
