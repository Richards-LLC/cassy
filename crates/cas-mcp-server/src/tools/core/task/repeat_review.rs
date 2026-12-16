use std::path::Path;
use std::sync::Arc;

use cas_store::{
    REPEAT_REVIEW_REQUIRED, REPEAT_REVIEW_RULE_ID, RequestChangesOutcome, SqliteVerificationStore,
    StoreError, VerificationStore, request_changes_for_reviewed_delivery,
};
use cas_types::{Event, EventEntityType, EventType};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;

use crate::error::CasError;
use crate::store::{AgentStore, detect::open_sqlite_agent_store};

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

const REVIEW_NOTE: &str = "whole-flow review:";

fn task_events(root: &Path, task_id: &str) -> anyhow::Result<Vec<Event>> {
    Ok(crate::store::open_event_store(root)?.list_for_entity(
        EventEntityType::Task,
        task_id,
        10_000,
    )?)
}

fn supervisor_decisions(events: &[Event]) -> impl Iterator<Item = &str> {
    events
        .iter()
        .filter(|event| event.event_type == EventType::TaskNoteAdded)
        .filter_map(|event| {
            event
                .metadata
                .as_ref()?
                .get("supervisor_decision")?
                .as_str()
        })
}

fn verified_review_artifact(
    root: &Path,
    task_id: &str,
    rejected_at: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<Option<String>> {
    let events = task_events(root, task_id)?;
    for id in supervisor_decisions(&events)
        .filter_map(|note| note.trim().strip_prefix(REVIEW_NOTE).map(str::trim))
    {
        if let Ok(artifact) = crate::artifacts::lookup_metadata(root, Some(task_id), id)
            && chrono::DateTime::parse_from_rfc3339(&artifact.created_at)
                .is_ok_and(|created| created >= rejected_at)
            && let Ok(markdown) =
                crate::artifacts::proof::read_verified_text(root, &artifact, 256 * 1024)
            && is_whole_flow_review(&markdown)
        {
            return Ok(Some(id.to_owned()));
        }
    }
    Ok(None)
}

fn is_whole_flow_review(markdown: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut text = String::new();
    let mut cells = Vec::new();
    let mut table = false;
    let mut matrix = false;
    let mut heading = false;
    let mut mismatches = false;
    let mut mismatch_item = false;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => cells.clear(),
            Event::Start(Tag::TableCell | Tag::Heading { .. } | Tag::Item) => text.clear(),
            Event::End(TagEnd::TableCell) => cells.push(text.trim().to_owned()),
            Event::End(TagEnd::TableHead) => {
                table = cells.iter().map(|cell| cell.to_ascii_lowercase()).eq([
                    "actor",
                    "operation",
                    "design",
                    "observed",
                ]
                .map(String::from));
            }
            Event::End(TagEnd::TableRow) if table => {
                matrix |= cells.len() == 4 && cells.iter().all(|cell| !cell.is_empty());
            }
            Event::End(TagEnd::Table) => table = false,
            Event::End(TagEnd::Heading(_)) => {
                heading = text.trim().eq_ignore_ascii_case("mismatches");
                mismatches = false;
            }
            Event::Start(Tag::List(_)) if heading => mismatches = true,
            Event::End(TagEnd::List(_)) => mismatches = false,
            Event::End(TagEnd::Item) if mismatches => mismatch_item |= !text.trim().is_empty(),
            Event::Text(part) | Event::Code(part) => text.push_str(&part),
            _ => {}
        }
    }
    matrix && mismatch_item
}

#[test]
fn whole_flow_review_predicate_gh2373() {
    let header = "| Actor | Operation | Design | Observed |";
    let row = "| Owner | Abort | Allowed | Unreachable |";
    let mismatches = "## Mismatches\n\n- Abort is unreachable.";
    for (head, body, tail, valid) in [
        (header, row, mismatches, true),
        (
            "| Actor | Design | Operation | Observed |",
            row,
            mismatches,
            false,
        ),
        (
            header,
            "| Owner | Abort | | Unreachable |",
            mismatches,
            false,
        ),
        (header, row, "## Mismatches\n\nAbort is unreachable.", false),
        (
            header,
            row,
            "## Mismatches\n\n## Other\n\n- Abort is unreachable.",
            false,
        ),
    ] {
        let markdown = format!("{head}\n| --- | --- | --- | --- |\n{body}\n\n{tail}\n");
        assert_eq!(is_whole_flow_review(&markdown), valid, "{markdown}");
    }
}

fn latest_repeated_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<(String, chrono::DateTime<chrono::Utc>, u64)>> {
    Ok(SqliteVerificationStore::open(root)?.latest_repeated_rejection(task_id)?)
}

// gate[G-172 repair]: Advisory whole-flow review after repeated verifier rejections
fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: Option<u64>) -> McpError {
    let count = count.map_or_else(|| "at least 2".into(), |count| count.to_string());
    McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: crate::gates::tag("G-172", format!(
            "WARNING: {task_id} has {count} verifier rejections. Before writing repair directions, re-derive the design from the source yourself; do not only forward the findings. Get one independent review of the whole affected flow, fix every finding in one repair, prepare other eligible work meanwhile and recheck only the affected evidence; a published whole-flow table is optional. Do not wait for another identical cycle. Required CI, verdict and QA still apply."
        )).into(),
        data: Some(serde_json::json!({"rule_id":REPEAT_REVIEW_RULE_ID, "task_id":task_id, "rejection_id":rejection_id})),
    }
}

pub fn is_repair_hold(error: &McpError) -> bool {
    error.data.as_ref().and_then(|data| data.get("rule_id")).and_then(|rule| rule.as_str()) == Some(REPEAT_REVIEW_RULE_ID)
}

pub fn lease_claim_error(error: StoreError, fallback: impl FnOnce(StoreError) -> McpError) -> McpError {
    match error {
        StoreError::RepeatReviewRequired { task_id, rejection_id, count, .. } =>
            repeat_review_refusal(&task_id, Some(&rejection_id), Some(count)),
        other => fallback(other),
    }
}

pub fn require_review(root: &Path, task_id: &str) -> Result<Option<String>, McpError> {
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

pub fn mismatch_brief(artifact_id: &str) -> String {
    format!("\nWhole-flow mismatch list: {artifact_id}. Use the review's full list for this repair.")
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

pub fn repair_parked(
    root: &Path, task_id: &str, owner: &str, reason: &str,
) -> Result<(RequestChangesOutcome, String), McpError> {
    repair_transition(root, task_id, reason, |brief, reviewed| {
        request_changes_for_reviewed_delivery(root, task_id, owner, brief, &[], reviewed)
            .map_err(|error| transition_error(root, task_id, error))
    })
}

pub struct RepeatHold {
    pub detail: String,
}

fn transition_key(task_id: &str, rejection: &str) -> String {
    format!("repeat-review:{task_id}:{rejection}")
}

pub fn settle(root: &Path, task_id: &str) -> anyhow::Result<Option<RepeatHold>> {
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

pub fn settle_repeated_rejections(root: &Path, now: chrono::DateTime<chrono::Utc>) -> anyhow::Result<()> {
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
    let detail = format!(
        "{task_id} held after repeated verifier rejections.{} {}",
        common_failure(root, task_id)?,
        repeat_review_refusal(task_id, Some(verdict), Some(count)).message
    );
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

/// Name what the rejections share (cas-1dbd): files whose blocking findings
/// recur across rejected verdicts, or else the latest verdict's blockers.
fn common_failure(root: &Path, task_id: &str) -> anyhow::Result<String> {
    use std::collections::{BTreeMap, BTreeSet};
    let rejected: Vec<_> = SqliteVerificationStore::open(root)?
        .get_for_task(task_id)?
        .into_iter()
        .filter(|verdict| verdict.is_rejected())
        .collect();
    let mut files = BTreeMap::<String, (usize, BTreeSet<String>)>::new();
    for verdict in &rejected {
        let mut seen = BTreeSet::new();
        for issue in verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue)) {
            let (count, categories) = files.entry(issue.file_label().to_owned()).or_default();
            categories.insert(issue.category.clone());
            if seen.insert(issue.file_label()) {
                *count += 1;
            }
        }
    }
    let mut recurring: Vec<_> = files.into_iter().filter(|(_, (count, _))| *count >= 2).collect();
    recurring.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
    let named: Vec<_> = recurring.iter().take(3).map(|(file, (count, categories))| {
        let categories: Vec<_> = categories.iter().map(String::as_str).collect();
        format!("{file} ({count} of {}: {})", rejected.len(), categories.join(", "))
    }).collect();
    if !named.is_empty() {
        return Ok(format!(" Common failure: blocking findings recur in {}.", named.join("; ")));
    }
    // `get_for_task` lists newest first.
    let latest: Vec<_> = rejected.first().map(|verdict| {
        verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue))
            .take(3).map(|issue| format!("{} ({})", issue.location(), issue.category)).collect()
    }).unwrap_or_default();
    Ok(if latest.is_empty() { String::new() } else { format!(" Latest blockers: {}.", latest.join("; ")) })
}
