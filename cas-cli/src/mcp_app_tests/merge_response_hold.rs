//! MCP tests from `crates/cas-mcp-server/src/tools/service/merge_response.rs` that need the `cas` application.

use rmcp::model::CallToolResult;
use serde_json::{Value, json};

use crate::mcp::tools::service::merge_response::{Joined, hold_needs_no_action};

fn held(data: Value) -> Joined {
    Ok(Err(rmcp::ErrorData::invalid_params("task cas-x: merge held", Some(data))))
}

#[test]
fn only_a_hold_with_no_outstanding_action_is_quiet() {
    let queued = {
        let mut result = CallToolResult::success(vec![]);
        result.structured_content = Some(json!({"reason": crate::factory_ci_retry::PR_MERGE_QUEUED}));
        Ok(Ok(result))
    };
    let cases = [
        (held(json!({"reason":"automatic_verifier_scheduled","dispatch_id":"d","production_batch_qa":null})), true),
        (held(json!({"reason":"candidate_preparation_pending"})), true),
        (queued, true),
        (held(json!({"reason":"automatic_verifier_scheduled","production_batch_qa":"staff its browser walk"})), false),
        (held(json!({"reason":crate::factory_ci_retry::CI_PENDING})), false),
        (Ok(Err(rmcp::ErrorData::invalid_params("G-104: supervisor must recover", None))), false),
    ];
    for (index, (joined, quiet)) in cases.iter().enumerate() {
        assert_eq!(hold_needs_no_action(joined), *quiet, "case {index}");
    }
}
