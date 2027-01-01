//! The refusal that holds a repeatedly rejected task until the approach is ruled on.

use cas_factory_ops::tool_prefix;
use cas_store::{REPEAT_REVIEW_RULE_ID, StoreError};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;

/// What a rejected version changed, against the delivery's own base.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VersionSize {
    pub head: String,
    pub added: usize,
    pub files: usize,
}

/// The rejected versions' sizes as one sentence, oldest first; empty when none could be read.
pub fn growth(versions: &[VersionSize]) -> String {
    if versions.is_empty() { return String::new(); }
    let steps = |count: fn(&VersionSize) -> usize| versions.iter().map(|version| count(version).to_string()).collect::<Vec<_>>().join(" → ");
    format!(" Rejected versions, oldest first: {} added lines; {} files changed.", steps(|version| version.added), steps(|version| version.files))
}

const KEEP_REFUSED: &str = ". `approach: keep` doesn't count: the last review says the approach doesn't stand, or the same finding came back.";

// gate[G-172 repair]: Repeated rejections hold for a ruling, and three failed rounds for the operator
// gate-audit[solo]: selector Chooses who the refusal addresses; owner_may_rule decides whose note settles it.
pub fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: u64, versions: &[VersionSize], history: &str, failed: bool, solo: bool) -> McpError {
    let keep = "approach: keep <why the simplest safe version is not enough>";
    let choices = if solo {
        let task = format!("{}task action", tool_prefix::caller_prefix());
        let note = |ruling: &str| format!("`{task}=notes id={task_id} note_type=decision notes=\"{ruling}\"`");
        format!("It isn't reviewed again until you decide on the approach. Re-read the source first; don't only patch the findings. \
             Then record one decision and close it again; if another session is still open on this task, do it there: \
             {} (build the simplest safe version); {} (solve it another way){}",
            note("approach: simplify"), note("approach: drop"),
            if failed { KEEP_REFUSED.to_owned() } else { format!("; {} (build the same approach, with every finding fixed).", note(keep)) })
    } else {
        format!("No repair goes out and no new version parks until you rule on the approach. \
             Before writing repair directions, re-derive the design from the source yourself; do not only forward the findings. \
             Then put one line in the request_changes reason or in a decision note: `approach: simplify` (build the simplest safe version) \
             or `approach: drop` (solve it another way){} Either way, fix every finding in one repair. \
             No review named a simplest version? Run verification action=review_prompt task_id={task_id}.",
            if failed { KEEP_REFUSED.to_owned() } else { format!(", or `{keep}`.") })
    };
    held(task_id, rejection_id, count, versions, crate::gates::tag("G-172", format!("{}: {task_id} has {count} rejections.{}{history} {choices}", if solo { "DECISION NEEDED" } else { "SUPERVISOR DECISION" }, growth(versions))))
}

/// The refusal at the limit on failed rounds, which no ruling releases.
pub fn repair_limit_refusal(task_id: &str, rejection_id: Option<&str>, count: u64, versions: &[VersionSize], history: &str) -> McpError {
    let task = format!("{}task action", tool_prefix::caller_prefix());
    held(task_id, rejection_id, count, versions, crate::gates::tag("G-172", format!(
        "OPERATOR DECISION: {task_id} has {count} failed review rounds.{}{history} No repair or review starts again, whatever the approach, until the operator allows one more. \
         Their Commander message must say \"one more round\" and name {task_id}, or reply that to a message about {task_id} alone. Then cite it: \
         `{task}=notes id={task_id} note_type=decision notes=\"approach: <keep|simplify|drop> <why> operator #<message id>\"`. It allows one round. \
         When the last review says the approach doesn't stand, or the same finding came back, only `simplify` or `drop` counts; the same operator message still serves. \
         To stop instead: `{task}=cancel id={task_id} reason=\"<why>\"`.", growth(versions))))
}

fn held(task_id: &str, rejection_id: Option<&str>, count: u64, versions: &[VersionSize], message: String) -> McpError {
    McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: message.into(),
        data: Some(serde_json::json!({"rule_id":REPEAT_REVIEW_RULE_ID, "task_id":task_id, "rejection_id":rejection_id, "count":count, "versions":versions})),
    }
}

pub fn lease_claim_error(error: StoreError, fallback: impl FnOnce(StoreError) -> McpError) -> McpError {
    match error {
        StoreError::RepeatReviewRequired { task_id, rejection_id, count } =>
            repair_limit_refusal(&task_id, rejection_id.as_deref(), count, &[], ""),
        other => fallback(other),
    }
}
