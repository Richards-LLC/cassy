use std::path::Path;

use cas_store::{REPEAT_REVIEW_REQUIRED, REPEAT_REVIEW_RULE_ID, RequestChangesOutcome, SqliteVerificationStore, StoreError, VerificationStore, request_changes_for_reviewed_delivery};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;

pub(crate) use crate::store::detect::verified_review_artifact;

fn latest_repeated_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<(String, chrono::DateTime<chrono::Utc>, u64)>> {
    Ok(SqliteVerificationStore::open(root)?.latest_repeated_rejection(task_id)?)
}

// gate[G-172 repair]: Advisory whole-flow review after repeated verifier rejections
fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: Option<u64>) -> McpError {
    let count = count.map_or_else(|| "at least 2".into(), |count| count.to_string());
    McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: crate::gates::tag("G-172", format!(
            "WARNING: {task_id} has {count} verifier rejections. Use an independent review of the affected flow; a published whole-flow table is optional."
        )).into(),
        data: Some(serde_json::json!({"rule_id":REPEAT_REVIEW_RULE_ID, "task_id":task_id, "rejection_id":rejection_id})),
    }
}

pub(crate) fn is_repair_hold(error: &McpError) -> bool {
    error.data.as_ref().and_then(|data| data.get("rule_id")).and_then(|rule| rule.as_str()) == Some(REPEAT_REVIEW_RULE_ID)
}

pub(crate) fn lease_claim_error(error: StoreError, fallback: impl FnOnce(StoreError) -> McpError) -> McpError {
    match error {
        StoreError::RepeatReviewRequired { task_id, rejection_id, count, .. } =>
            repeat_review_refusal(&task_id, Some(&rejection_id), Some(count)),
        other => fallback(other),
    }
}

pub(crate) fn require_review(root: &Path, task_id: &str) -> Result<Option<String>, McpError> {
    Ok(admit_repair(root, task_id)?.artifact_id)
}

#[derive(Default)]
pub(crate) struct RepairAdmission {
    reviewed_rejection: Option<String>,
    pub(crate) artifact_id: Option<String>,
}

impl RepairAdmission {
    pub(crate) fn reviewed(&self) -> Option<&str> {
        self.reviewed_rejection.as_deref()
    }

    pub(crate) fn brief(&self) -> String {
        self.artifact_id.as_deref().map(mismatch_brief).unwrap_or_default()
    }
}

pub(crate) fn admit_repair(root: &Path, task_id: &str) -> Result<RepairAdmission, McpError> {
    let internal = |error: anyhow::Error| McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: format!("Could not inspect whole-flow review for {task_id}: {error}").into(),
        data: None,
    };
    let Some((rejection, rejected_at, count)) = latest_repeated_rejection(root, task_id).map_err(internal)? else {
        return Ok(RepairAdmission::default());
    };
    let artifact_id = verified_review_artifact(root, task_id, rejected_at).map_err(internal)?;
    if artifact_id.is_some() {
        return Ok(RepairAdmission { reviewed_rejection: Some(rejection), artifact_id });
    }
    tracing::warn!(%task_id, warning = %repeat_review_refusal(task_id, Some(&rejection), Some(count)).message);
    Ok(RepairAdmission::default())
}

pub(crate) fn mismatch_brief(artifact_id: &str) -> String {
    format!("\nWhole-flow mismatch list: {artifact_id}. Use the review's full list for this repair.")
}

#[cfg(test)]
pub(crate) async fn publish_test_review(root: &Path, task_id: &str, supervisor_id: &str) -> String {
    use rmcp::handler::server::wrapper::Parameters;

    use crate::store::detect::REVIEW_NOTE;

    let config = crate::config::Config::load(root).unwrap();
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let [task_dir, _] = crate::config::factory_task_artifact_dirs(root, &base, task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    let path = task_dir.join("whole-flow-review.md");
    std::fs::write(&path, "| Actor | Operation | Design | Observed |\n| --- | --- | --- | --- |\n| Owner | Abort | Allowed | Unreachable |\n\n## Mismatches\n- Abort is unreachable.\n").unwrap();
    let supervisor = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
    supervisor.set_agent_id_for_testing(supervisor_id.into());
    supervisor.artifact_publish(Parameters(serde_json::from_value(serde_json::json!({
        "action": "publish", "task_id": task_id, "path": path,
    })).unwrap())).await.unwrap();
    let artifact = cas_store::SqliteArtifactStore::open(root).unwrap().list_for_task(task_id)
        .unwrap().into_iter().find(|artifact| artifact.name == "whole-flow-review.md").unwrap();
    supervisor.cas_task_notes(Parameters(crate::mcp::tools::TaskNotesRequest {
        id: task_id.into(), note_type: "decision".into(), note: format!("{REVIEW_NOTE} {}", artifact.id),
        reason: None, supervisor_override: None,
    })).await.unwrap();
    artifact.id
}

pub(crate) fn repair_transition<T>(
    root: &Path, task_id: &str, reason: &str,
    transition: impl FnOnce(&str, Option<&str>) -> Result<T, McpError>,
) -> Result<(T, String), McpError> {
    let admission = admit_repair(root, task_id)?;
    let brief = format!("{}{}", reason.trim(), admission.brief());
    transition(&brief, admission.reviewed())
        .map(|outcome| (outcome, brief))
}

pub(crate) fn transition_error(root: &Path, task_id: &str, error: StoreError) -> McpError {
    if matches!(&error, StoreError::Parse(reason) if reason == REPEAT_REVIEW_REQUIRED) {
        let latest = latest_repeated_rejection(root, task_id).ok().flatten();
        return repeat_review_refusal(task_id, latest.as_ref().map(|(id, _, _)| id.as_str()), latest.as_ref().map(|(_, _, count)| *count));
    }
    McpError::new(ErrorCode::INVALID_PARAMS, format!("request_changes rejected: {error}"), None)
}

pub(crate) fn repair_parked(
    root: &Path, task_id: &str, owner: &str, reason: &str,
) -> Result<(RequestChangesOutcome, String), McpError> {
    repair_transition(root, task_id, reason, |brief, reviewed| {
        request_changes_for_reviewed_delivery(root, task_id, owner, brief, &[], reviewed)
            .map_err(|error| transition_error(root, task_id, error))
    })
}

pub(crate) struct RepeatHold {
    pub detail: String,
}

fn transition_key(task_id: &str, rejection: &str) -> String {
    format!("repeat-review:{task_id}:{rejection}")
}

pub(crate) fn settle(root: &Path, task_id: &str) -> anyhow::Result<Option<RepeatHold>> {
    let verifications = SqliteVerificationStore::open(root)?;
    let Some((rejection, _, count)) = verifications.latest_repeated_rejection(task_id)? else {
        return Ok(None);
    };
    let store = crate::store::open_task_store(root)?;
    if store.get(task_id)?.is_terminal() {
        return Ok(None);
    }
    let verdict = verifications.get(&rejection)?;
    let owner = verdict.dispatch_id.as_deref()
        .map(|dispatch| cas_store::get_verification_dispatch(root, dispatch)).transpose()?
        .map(|dispatch| dispatch.owner_agent_id);
    let detail = enqueue_hold(root, task_id, &rejection, count, owner.as_deref())?;
    Ok(Some(RepeatHold { detail: format!("\n{detail}") }))
}

pub(crate) fn settle_repeated_rejections(root: &Path, now: chrono::DateTime<chrono::Utc>) -> anyhow::Result<()> {
    let verifications = SqliteVerificationStore::open(root)?;
    let notices = crate::store::open_supervisor_queue_store(root)?;
    for task_id in verifications.tasks_with_repeated_rejections(now)? {
        let Some((rejection, _, _)) = verifications.latest_repeated_rejection(&task_id)? else { continue };
        if notices.get_by_transition_key(&transition_key(&task_id, &rejection))?
            .is_some_and(|notice| notice.prompt_delivered_at.is_some() || notice.supervisor_id == "operator")
        {
            continue;
        }
        if let Err(error) = settle(root, &task_id) {
            tracing::warn!(%task_id, %error, "repeat-review settlement unsuccessful");
        }
    }
    Ok(())
}

fn enqueue_hold(
    root: &Path, task_id: &str, verdict: &str, count: u64, owner: Option<&str>,
) -> anyhow::Result<String> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let recipient = crate::supervisor_notices::resolve(
        &agents,
        owner,
        None,
    );
    let detail = format!("{task_id} held after repeated verifier rejections. {}", repeat_review_refusal(task_id, Some(verdict), Some(count)).message);
    crate::supervisor_notices::enqueue_keyed(
        root,
        &recipient,
        "premerge_verification",
        &detail,
        &transition_key(task_id, verdict),
        Some(serde_json::json!({"task_id":task_id,"verification_id":verdict,"rejection_action":"hold_escalate"})),
    )?;
    Ok(detail)
}
