//! How a repair held for the supervisor's ruling is recognised and briefed.

use cas_store::REPEAT_REVIEW_RULE_ID;
use rmcp::ErrorData as McpError;

pub fn is_repair_hold(error: &McpError) -> bool {
    error.data.as_ref().and_then(|data| data.get("rule_id")).and_then(|rule| rule.as_str()) == Some(REPEAT_REVIEW_RULE_ID)
}

pub fn mismatch_brief(artifact_id: &str) -> String {
    format!("\nWhole-flow mismatch list: {artifact_id}. Use the review's full list for this repair.")
}
