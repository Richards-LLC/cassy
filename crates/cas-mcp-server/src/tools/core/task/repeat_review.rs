use std::path::Path;
use std::sync::Arc;

use cas_store::{
    RequestChangesOutcome, SqliteVerificationStore,
    StoreError, VerificationStore, request_changes_for_reviewed_delivery,
};
use cas_types::{Event, EventEntityType, EventType};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;

use crate::error::CasError;
use crate::store::{AgentStore, detect::open_sqlite_agent_store};

pub use cas_landing::repair_hold::{is_repair_hold, mismatch_brief};
pub use cas_review_facts::rejections::{refuse_past_limit, require_review, settle};
pub(crate) use cas_review_facts::rejections::{RepairAdmission, admit_repair, approach_ruling_owed, recurring_blocking_files, supervisor_returns};
use cas_review_facts::rejections::{
    APPROACH_ANSWERS, ask_operator, fails_delivery, markdown_tables, outside_factory,
    solo_session, unrecorded_failure, unrecorded_rejections, verified_review_artifact,
};
#[cfg(any(test, feature = "test-support"))]
use cas_review_facts::rejections::REVIEW_NOTE;
pub use cas_landing::repeat_review_refusal::lease_claim_error;

/// Supply optional whole-flow review evidence to MCP lease previews.
pub(crate) fn open_agent_store_with_review(
    cas_dir: &Path,
) -> Result<Arc<dyn AgentStore>, CasError> {
    let root = cas_dir.to_path_buf();
    let store = open_sqlite_agent_store(cas_dir)?.with_lease_review(move |task_id, rejected_at| {
        verified_review_artifact(&root, task_id, rejected_at).map_err(|error| {
            StoreError::Other(format!(
                "Could not inspect whole-flow review for {task_id}: {error}"
            ))
        })
    });
    Ok(Arc::new(store))
}

pub(crate) use super::lifecycle::qa_evidence_gate::FLOW_FILE_NAME;
const FLOW_MAX_BYTES: u64 = 256 * 1024;
/// Whether `caller` may rule on this task's approach itself: no factory, so no
/// supervisor, and no other open session is working on it.
pub(crate) fn owner_may_rule(agents: &dyn AgentStore, task: &cas_types::Task, caller: &cas_types::Agent) -> anyhow::Result<bool> {
    Ok(std::env::var_os("CAS_FACTORY_MODE").is_none() && outside_factory(caller)
        && solo_session(agents, task)?.is_ok_and(|open| open.is_none_or(|open| open.id == caller.id)))
}

/// Whether `markdown` carries a populated outcomes × required result × code line table.
pub(crate) fn has_flow_table(markdown: &str) -> bool {
    markdown_tables(markdown).into_iter().any(|(headers, rows)| {
        headers.len() >= 3
            && headers.iter().all(|cell| !cell.is_empty())
            && rows.iter().any(|row| {
                row.len() == headers.len() && row.iter().all(|cell| !cell.is_empty())
            })
    })
}

/// The review's answers as the verdict summary keeps them, one line each.
pub(crate) fn approach_answers(stands: bool, why: &str, simplest: &str) -> String {
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}{}\n{}{}\n", APPROACH_ANSWERS[usize::from(!stands)], line(why), APPROACH_ANSWERS[2], line(simplest))
}

/// Whether a version pushed to a parked delivery stays on its branch until the
/// supervisor rules. The worker hears it once per rejection, not on every poll.
pub(crate) fn holds_pushed_version(root: &Path, task: &cas_types::Task) -> anyhow::Result<bool> {
    let Some(owed) = approach_ruling_owed(root, &task.id, None)? else { return Ok(false) };
    let count = owed.data.as_ref().map(|data| data["count"].to_string()).unwrap_or_default();
    if let Err(error) = super::lifecycle::supervisor_push::queue_approach_wait_notice(root, task, &count) {
        tracing::warn!(task_id = %task.id, %error, "worker not told that its push waits for a ruling");
    }
    Ok(true)
}

/// Whether an earlier round than `dispatch` already rejected this task: a
/// recorded verdict, or a delivery the supervisor returned without one.
pub(crate) fn rejected_before(root: &Path, task_id: &str, dispatch: &str) -> anyhow::Result<bool> {
    Ok(SqliteVerificationStore::open(root)?.get_for_task(task_id)?.iter()
        .any(|verdict| verdict.is_rejected() && verdict.dispatch_id.as_deref() != Some(dispatch))
        || unrecorded_rejections(root, task_id)? > 0)
}

/// Record a supervisor's own `request_changes`. Outside reviews reject this way
/// without a verdict, and cas-4b3a2 took seven that nothing counted. `rejection`
/// marks one of those; a recorded verdict already counts itself. `held` marks a
/// return that was refused: its failed review counts, and nothing went back.
/// `operator` is the message that allowed a round past the limit.
fn record_return(
    root: &Path, task: &cas_types::Task, supervisor_id: &str, reason: &str, rejection: bool, held: bool, operator: Option<i64>,
) -> anyhow::Result<()> {
    crate::store::open_event_store(root)?.record(&Event::new(
        EventType::TaskNoteAdded, EventEntityType::Task, &task.id, format!("Delivery returned by the supervisor: {}", task.id),
    ).with_session(supervisor_id).with_metadata(serde_json::json!({
        "supervisor_return":{"reason":reason, "head":task.deliverables.factory_branch_anchor, "rejection":rejection, "held":held, "free":!rejection && !fails_delivery(reason), "operator":operator}})))?;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub async fn publish_test_review(root: &Path, task_id: &str, supervisor_id: &str) -> String {
    use rmcp::handler::server::wrapper::Parameters;

    let config = crate::config::Config::load(root).unwrap();
    let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let [task_dir, _] = crate::config::factory_task_artifact_dirs(root, &base, task_id);
    std::fs::create_dir_all(&task_dir).unwrap();
    let path = task_dir.join("whole-flow-review.md");
    std::fs::write(&path, "| Actor | Operation | Design | Observed |\n| --- | --- | --- | --- |\n| Owner | Abort | Allowed | Unreachable |\n\n## Mismatches\n- Abort is unreachable.\n").unwrap();
    let supervisor = crate::CasCore::with_daemon(root.to_path_buf(), None, None);
    supervisor.set_agent_id_for_testing(supervisor_id.into());
    supervisor.artifact_publish(Parameters(serde_json::from_value(serde_json::json!({
        "action": "publish", "task_id": task_id, "path": path,
    })).unwrap())).await.unwrap();
    let artifact = cas_store::SqliteArtifactStore::open(root).unwrap().list_for_task(task_id)
        .unwrap().into_iter().find(|artifact| artifact.name == "whole-flow-review.md").unwrap();
    supervisor.cas_task_notes(Parameters(crate::tools::TaskNotesRequest {
        id: task_id.into(), note_type: "decision".into(), note: format!("{REVIEW_NOTE} {}", artifact.id),
        reason: None, supervisor_override: None,
    })).await.unwrap();
    artifact.id
}

/// A supervisor's own return: it rules on the approach when one is owed, and
/// it is recorded so that the next review and the next return count it.
pub(crate) fn supervisor_transition<T>(
    root: &Path, task: &cas_types::Task, supervisor_id: &str, reason: &str,
    transition: impl FnOnce(&str, Option<&str>) -> Result<T, McpError>,
) -> Result<(T, String), McpError> {
    let unreadable = |error: anyhow::Error| McpError::new(ErrorCode::INTERNAL_ERROR, format!("Could not read the rejections of {}: {error}", task.id), None);
    let rejection = unrecorded_failure(root, task, reason).map_err(unreadable)?;
    if let Some(owed) = approach_ruling_owed(root, &task.id, Some(reason)).map_err(unreadable)? {
        // The failed review counts even though its repair is refused, so another reason cannot hide it.
        if rejection { record_return(root, task, supervisor_id, reason.trim(), true, true, None).map_err(unreadable)?; }
        ask_operator(root, &task.id).map_err(unreadable)?;
        return Err(owed);
    }
    let operator = cas_store::repair_limit(root, &task.id, rejection, reason)
        .map_err(|error| unreadable(error.into()))?.and_then(|limit| limit.operator);
    let returned = admitted_transition(root, &task.id, reason, transition)?;
    record_return(root, task, supervisor_id, reason.trim(), rejection, false, operator).map_err(unreadable)?;
    Ok(returned)
}

/// A return Cassy makes on its own, which never outruns an owed ruling.
pub(crate) fn repair_transition<T>(
    root: &Path, task_id: &str, reason: &str,
    transition: impl FnOnce(&str, Option<&str>) -> Result<T, McpError>,
) -> Result<(T, String), McpError> {
    if let Some(owed) = approach_ruling_owed(root, task_id, None)
        .map_err(|error| McpError::new(ErrorCode::INTERNAL_ERROR, format!("Could not read the rejections of {task_id}: {error}"), None))?
    { return Err(owed); }
    admitted_transition(root, task_id, reason, transition)
}

fn admitted_transition<T>(
    root: &Path, task_id: &str, reason: &str,
    transition: impl FnOnce(&str, Option<&str>) -> Result<T, McpError>,
) -> Result<(T, String), McpError> {
    let admission = admit_repair(root, task_id)?;
    let brief = format!("{}{}", reason.trim(), admission.brief());
    let outcome = transition(&brief, admission.reviewed())?;
    let withdrawn = crate::factory_delivery_wake::task_context(root, task_id).map_err(|error| error.to_string())
        .and_then(|(repo, target)| crate::tools::core::workflow::withdraw(root, &repo, &target, task_id));
    if let Err(error) = withdrawn {
        tracing::warn!(%task_id, %error, "landing candidate of a returned delivery is dissolved by the next pass");
    }
    Ok((outcome, brief))
}

pub(crate) fn transition_error(error: StoreError) -> McpError {
    lease_claim_error(error, |error| McpError::new(ErrorCode::INVALID_PARAMS, format!("request_changes rejected: {error}"), None))
}

pub fn repair_parked(
    root: &Path, task_id: &str, owner: &str, reason: &str,
) -> Result<(RequestChangesOutcome, String), McpError> {
    repair_transition(root, task_id, reason, |brief, reviewed| {
        request_changes_for_reviewed_delivery(root, task_id, owner, brief, &[], reviewed, None)
            .map_err(|error| transition_error(error))
    })
}

/// Refuse re-park/close after a 2nd distinct rejection with blocking findings in
/// the same file until `FLOW.md` exists in the task artifacts directory with a
/// populated outcomes × required result × code line table (cas-60ea).
// gate[G-184 park as-of]: Repeated same-file rejection requires FLOW.md before re-park
pub(crate) fn flow_park_refusal(cas_root: &Path, task: &cas_types::Task) -> Result<(), String> {
    if let Some(owed) = approach_ruling_owed(cas_root, &task.id, None)
        .map_err(|error| format!("could not read the rejections of {}: {error}", task.id))?
    { return Err(owed.message.into_owned()); }
    let recurring = recurring_blocking_files(cas_root, &task.id).map_err(|error| {
        crate::gates::tag(
            "G-184",
            format!("FLOW TABLE CHECK FAILED: could not read rejection history for {}: {error}", task.id),
        )
    })?;
    if recurring.is_empty() {
        return Ok(());
    }
    let config = crate::config::Config::load(cas_root).map_err(|error| {
        crate::gates::tag("G-184", format!("FLOW TABLE REQUIRED: {error}"))
    })?;
    let paths = crate::config::resolved_factory_artifact_paths(
        cas_root,
        config.factory().artifacts_root.as_deref(),
    );
    let dir = super::lifecycle::qa_evidence_gate::task_evidence_dir(cas_root, task)
        .map_err(|error| crate::gates::tag("G-184", format!("FLOW TABLE REQUIRED: {error}")))?;
    if dir.exists()
        && crate::config::canonical_factory_task_artifact_dir(&paths.base, &dir).is_none()
    {
        return Err(crate::gates::tag(
            "G-184",
            format!(
                "FLOW TABLE REQUIRED: task {} artifact directory escapes its project namespace.",
                task.id
            ),
        ));
    }
    let flow_path = dir.join(FLOW_FILE_NAME);
    crate::artifacts::proof::restore_cited_evidence(cas_root, task, &flow_path);
    let named = recurring
        .iter()
        .take(3)
        .map(|entry| {
            format!(
                "{} ({} of {}: {})",
                entry.file,
                entry.rejection_count,
                entry.total_rejections,
                entry.categories.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let invalid = |problem: &str| {
        crate::gates::tag(
            "G-184",
            format!(
                "FLOW TABLE REQUIRED: task {} has repeated blocking findings in {named}, and `{}` {problem}.\n\n\
                 Next: write `{}` with a markdown table mapping every outcome in the affected flow:\n\
                 `| Outcome | Required result | Code line |`\n\
                 Then fix the defect class across the whole flow, commit, push and retry `{}task action=close id={}`.",
                task.id,
                flow_path.display(),
                flow_path.display(),
                crate::tools::core::guidance::caller_prefix(),
                task.id,
            ),
        )
    };
    if flow_path.is_file() {
        let meta = std::fs::metadata(&flow_path).map_err(|error| {
            invalid(&format!("could not be read ({error})"))
        })?;
        if meta.len() > FLOW_MAX_BYTES {
            return Err(invalid(&format!("exceeds the {FLOW_MAX_BYTES}-byte limit")));
        }
        let markdown = std::fs::read_to_string(&flow_path).map_err(|error| {
            invalid(&format!("could not be read as UTF-8 ({error})"))
        })?;
        return if has_flow_table(&markdown) {
            Ok(())
        } else {
            Err(invalid("does not contain a populated 3-column markdown table (outcomes × required result × code line)"))
        };
    }
    if let Ok(committed) = crate::artifacts::proof::committed_task_artifacts(cas_root, &task.id)
        && committed.iter().any(|artifact| {
            artifact.name == FLOW_FILE_NAME
                && crate::artifacts::proof::read_verified_text(cas_root, artifact, FLOW_MAX_BYTES)
                    .is_ok_and(|markdown| has_flow_table(&markdown))
        })
    {
        return Ok(());
    }
    Err(invalid("is missing"))
}

/// Resolve task-scoped `FLOW.md` evidence and verifier prompt guidance for automatic review.
pub(crate) fn verifier_flow_context(
    cas_root: &Path,
    task: &cas_types::Task,
    evidence_dir: &Path,
    artifacts: &[serde_json::Value],
) -> (Option<serde_json::Value>, String) {
    let flow_artifact = artifacts
        .iter()
        .find(|entry| {
            entry["task_id"].as_str() == Some(task.id.as_str())
                && entry["name"].as_str() == Some(FLOW_FILE_NAME)
        })
        .map(|entry| {
            serde_json::json!({
                "name": FLOW_FILE_NAME,
                "artifact_id": entry["artifact_id"],
                "path": entry["path"],
                "sha256": entry["sha256"],
            })
        });
    let flow_path = evidence_dir.join(FLOW_FILE_NAME);
    crate::artifacts::proof::restore_cited_evidence(cas_root, task, &flow_path);
    let flow_evidence = if flow_path.is_file() {
        let mut entry = serde_json::json!({
            "name": FLOW_FILE_NAME,
            "path": flow_path,
        });
        if let Some(artifact) = flow_artifact.as_ref() {
            entry["artifact_id"] = artifact["artifact_id"].clone();
            entry["sha256"] = artifact["sha256"].clone();
        }
        Some(entry)
    } else {
        flow_artifact
    };
    let flow_note = flow_evidence
        .as_ref()
        .and_then(|entry| entry["path"].as_str())
        .map(|path| {
            format!(
                "Repair flow table ({FLOW_FILE_NAME}): {path}. Read {FLOW_FILE_NAME} (outcomes × required result × code line) and verify every listed outcome against the bound candidate's code and tests.\n"
            )
        })
        .unwrap_or_default();
    (flow_evidence, flow_note)
}

#[cfg(test)]
mod flow_tests {
    use super::*;

    #[test]
    fn flow_table_predicate_requires_three_columns_and_populated_row() {
        let valid_cases = [
            "| Outcome | Required result | Code line |\n| --- | --- | --- |\n| 2nd same-file rejection | Refuse re-park | repeat_review.rs:380 |\n",
            "| Actor | Operation | Design | Observed |\n| --- | --- | --- | --- |\n| Owner | Abort | Allowed | Unreachable |\n",
        ];
        for markdown in valid_cases {
            assert!(has_flow_table(markdown), "{markdown}");
        }
        let invalid_cases = [
            "",
            "Fixed the bug in repeat_review.rs.",
            "| Outcome | Result |\n| --- | --- |\n| Reject | Hold |\n",
            "| Outcome | Required result | Code line |\n| --- | --- | --- |\n",
            "| Outcome | Required result | Code line |\n| --- | --- | --- |\n| Reject | Hold |  |\n",
        ];
        for markdown in invalid_cases {
            assert!(!has_flow_table(markdown), "{markdown}");
        }
    }

}
