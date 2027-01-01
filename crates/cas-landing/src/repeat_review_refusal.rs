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

// gate[G-172 repair]: Repeated rejections hold for a ruling, and three failed rounds for the operator
// gate-audit[solo]: selector Chooses who the refusal addresses; owner_may_rule decides whose note settles it.
pub fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: u64, versions: &[VersionSize], citation: Option<&str>, solo: bool) -> McpError {
    let choices = if solo {
        let task = format!("{}task action", tool_prefix::caller_prefix());
        let note = |ruling: &str| format!("`{task}=notes id={task_id} note_type=decision notes=\"approach: {ruling}\"`");
        format!("It isn't reviewed again until you decide on the approach. Re-read the source first; don't only patch the findings. \
             Then record one decision and close it again; if another session is still open on this task, do it there: \
             {} (build the simplest safe version); {} (solve it another way); {} (build the same approach, with every finding fixed).",
            note("simplify"), note("drop"), note("keep <why the simplest safe version is not enough>"))
    } else {
        let prefix = tool_prefix::caller_prefix();
        let citation = citation.unwrap_or("<commit> <path> \"<words from a changed line>\"");
        let version = citation.split(' ').next().unwrap_or_default();
        format!("No repair goes out and no new version parks until you reread four sources and decide. \
             Read your brief and the acceptance criteria (`{prefix}task action=show id={task_id} full=true`), \
             the worker's transcript (`{prefix}coordination action=peer_transcript peer=<worker> message=<regex>`) and what {version} delivered. \
             Before writing repair directions, re-derive the design from the source yourself; do not only forward the findings. \
             To allow one repair, put these five lines in the request_changes reason or in a decision note. Cassy checks each citation:\n\
             approach: <keep|simplify> \"<what the newest rejection found>\" <the delivered path to correct>: <the correction and why it will work>\n\
             brief \"<words from the description or design>\": <your finding, quoting a \"further detail\" of the brief>\n\
             transcript <timestamp of one of the worker's records>: <what the worker did, quoting a \"path or words\" that record shares with the delivery or the task; never paste its private words>\n\
             diff {citation}: <your finding, quoting a \"further detail\" of that change>\n\
             task \"<words from the acceptance criteria>\": <your finding, quoting a \"further detail\" of the criteria>\n\
             The approach quotes the newest rejection's summary or findings; if that round isn't recorded yet, describe it on a line of its own and quote that. If nothing changed in Git, quote task words instead of a path. \
             `simplify` builds the simplest safe version. If you keep the approach, fix every finding in one repair. \
             To scrap it: `{prefix}task action=cancel id={task_id} reason=\"<why>\"`. \
             No review named a simplest version? Run verification action=review_prompt task_id={task_id}.")
    };
    held(task_id, rejection_id, count, versions, crate::gates::tag("G-172", format!("{}: {task_id} has {count} rejections.{} {choices}", if solo { "DECISION NEEDED" } else { "SUPERVISOR DECISION" }, growth(versions))))
}

/// The refusal at the limit on failed rounds, which no ruling releases.
pub fn repair_limit_refusal(task_id: &str, rejection_id: Option<&str>, count: u64, versions: &[VersionSize]) -> McpError {
    let task = format!("{}task action", tool_prefix::caller_prefix());
    held(task_id, rejection_id, count, versions, crate::gates::tag("G-172", format!(
        "OPERATOR DECISION: {task_id} has {count} failed review rounds.{} No repair or review starts again, whatever the approach, until the operator allows one more. \
         Their Commander message must say \"one more round\" and name {task_id}, or reply that to a message about {task_id} alone. Then cite it: \
         `{task}=notes id={task_id} note_type=decision notes=\"approach: <keep|simplify> <why> operator #<message id>\"`. It allows one round. \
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
            repair_limit_refusal(&task_id, rejection_id.as_deref(), count, &[]),
        other => fallback(other),
    }
}
