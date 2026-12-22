//! The refusal that holds a repeatedly rejected task until the approach is ruled on.

use cas_factory_ops::tool_prefix;
use cas_store::{REPEAT_REVIEW_RULE_ID, StoreError};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;

// gate[G-172 repair]: Repeated rejections hold for the supervisor's ruling on the approach
// gate-audit[keep]: selector Chooses which rulings the refusal names; approach_ruling_owed decides whether `keep` settles it.
// gate-audit[solo]: selector Chooses who the refusal addresses; owner_may_rule decides whose note settles it.
pub fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: Option<u64>, keep: bool, solo: bool) -> McpError {
    let rejections = count.map_or_else(|| "at least 2".into(), |count| count.to_string());
    let choices = if solo {
        let task = format!("{}task action", tool_prefix::caller_prefix());
        let note = |ruling: &str| format!("`{task}=notes id={task_id} note_type=decision notes=\"approach: {ruling}\"`");
        let keep = if keep {
            format!("{} (build the same approach, with every finding fixed)", note("keep <why the simplest safe version is not enough>"))
        } else {
            String::from("`approach: keep` no longer counts")
        };
        format!("It isn't reviewed again until you decide on the approach. Re-read the source first; don't only patch the findings. \
             Then record one decision and close it again; if another session is still open on this task, do it there: \
             {} (build the simplest safe version); {} (solve it another way); {keep}.", note("simplify"), note("drop"))
    } else if keep {
        format!("No repair goes out and no new version parks until you rule on the approach. \
             Before writing repair directions, re-derive the design from the source yourself; do not only forward the findings. \
             Then put one line in the request_changes reason or in a decision note: `approach: keep <why the simplest safe version is not enough>`, \
             `approach: simplify` (build the simplest safe version) or `approach: drop`. If you keep it, fix every finding in one repair. \
             No review named a simplest version? Run verification action=review_prompt task_id={task_id}.")
    } else {
        String::from("`approach: keep <why>` alone no longer releases it. \
             Put `approach: simplify` (build the simplest safe version) or `approach: drop` in the request_changes reason or in a decision note. \
             Only the operator can allow another round of the same approach: ask them, then cite their reply: \
             `approach: keep <why> operator #<message id>`.")
    };
    McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: crate::gates::tag("G-172", format!("{}: {task_id} has {rejections} rejections. {choices}", if solo { "DECISION NEEDED" } else { "SUPERVISOR DECISION" })).into(),
        data: Some(serde_json::json!({"rule_id":REPEAT_REVIEW_RULE_ID, "task_id":task_id, "rejection_id":rejection_id, "count":count})),
    }
}

pub fn lease_claim_error(error: StoreError, fallback: impl FnOnce(StoreError) -> McpError) -> McpError {
    match error {
        StoreError::RepeatReviewRequired { task_id, rejection_id, count, .. } =>
            repeat_review_refusal(&task_id, Some(&rejection_id), Some(count), true, false),
        other => fallback(other),
    }
}
