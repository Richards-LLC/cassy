//! What a verifier dispatch and its recorded verdict say to the daemon.

use cas_factory_ops::tool_prefix;
use cas_types::{TaskType, Verification, VerificationDispatch, VerificationStatus, VerificationType};

pub const VERIFIER_FACTORY_STORE_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

pub fn required_verification_type(task_type: TaskType) -> VerificationType {
    if task_type == TaskType::Epic {
        VerificationType::Epic
    } else {
        VerificationType::Task
    }

}

pub fn refusal_code(message: &str) -> &str {
    message.split_once(':').map_or(message, |(code, _)| code).trim()
}

/// The other supported route. A native Task/Agent child on the supervisor's
/// MCP connection shares its caller and cannot record this verdict.
pub fn direct_verdict(dispatch: &VerificationDispatch) -> String {
    format!(
        "For mechanical evidence only, the registered supervisor may record it directly: {}verification action=add task_id={} dispatch_id={} status=approved|rejected summary=\"<review and verdict>\" (a rejection also needs coverage). Do not spawn a native Task/Agent verifier; it shares your MCP caller and cannot record.",
        tool_prefix::supervisor_prefix(),
        dispatch.task_id,
        dispatch.id,
    )
}

/// The question a claimed review is waiting on. Its verifier has stopped, so
/// only a supervisor can move the dispatch on. A supervisor's own answer is
/// also recorded as a `supervisor_call`, and is not a question.
pub fn open_question(root: &std::path::Path, dispatch: &VerificationDispatch) -> cas_store::Result<Option<Verification>> {
    if dispatch.state != cas_types::VerificationDispatchState::Claimed {
        return Ok(None);
    }
    Ok(cas_store::get_verification_for_dispatch(root, &dispatch.id)?.filter(|call|
        call.status == cas_types::VerificationStatus::SupervisorCall
            && call.provenance == cas_types::VerificationProvenance::TaskVerifier
            && call.agent_id == dispatch.verifier_agent_id))
}

/// An expired claim no longer takes an answer, only a verdict.
pub fn question_route(dispatch: &VerificationDispatch, question: &Verification) -> String {
    let answer = if dispatch.deadline_at > chrono::Utc::now() {
        format!("Answer it and the review continues on this dispatch: {}verification action=add task_id={} dispatch_id={} status=supervisor_call summary=\"<answer>\". ",
            tool_prefix::supervisor_prefix(), dispatch.task_id, dispatch.id)
    } else {
        String::new()
    };
    format!("The verifier stopped on a question only a registered supervisor can answer: \"{}\". {answer}{}",
        question.summary, direct_verdict(dispatch))
}

pub fn operator_merge(task_id: &str, dispatch_id: &str) -> String {
    format!(
        "If the operator answers this rejection with \"merge it\", record that on the same dispatch and the merge continues: {}verification action=add task_id={task_id} dispatch_id={dispatch_id} status=approved summary=\"operator #<message id>\".",
        tool_prefix::supervisor_prefix(),
    )
}

pub fn accept_rejection(verdict: Option<&Verification>, task_id: &str, dispatch_id: &str) -> String {
    let operator = operator_merge(task_id, dispatch_id);
    if !verdict.is_some_and(Verification::rejects_on_warnings_only) {
        return operator;
    }
    format!(
        "This rejection has no blocking finding. Accept its warnings on the same dispatch and the merge continues: {prefix}verification action=add task_id={task_id} dispatch_id={dispatch_id} status=approved summary=\"{} <why they do not block>\". Or return it: {prefix}task action=request_changes id={task_id} reason=\"<repair>\". {operator}",
        cas_store::ACCEPT_WARNINGS,
        prefix = tool_prefix::supervisor_prefix(),
    )
}

pub const ACCOUNTS_EXHAUSTED_CODE: &str = "verifier_accounts_exhausted";

pub fn waiting_on_exhausted_accounts(verdict: &Verification) -> bool {
    verdict.status == VerificationStatus::SupervisorCall
        && refusal_code(&verdict.summary) == ACCOUNTS_EXHAUSTED_CODE
}
