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

pub(crate) use super::lifecycle::qa_evidence_gate::FLOW_FILE_NAME;
const FLOW_MAX_BYTES: u64 = 256 * 1024;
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

/// Whether this registration is an ordinary session: no factory and no parent.
/// It reads the stored row, because a worker can lose its environment.
fn outside_factory(agent: &cas_types::Agent) -> bool {
    agent.role == cas_types::AgentRole::Standard && agent.agent_type != cas_types::AgentType::SubAgent
        && agent.parent_id.is_none() && agent.factory_session.is_none()
}

/// The open session working on the task, by its lease or else as assignee.
/// `Err` when the task belongs to a factory. An ended session leaves only its
/// name on the task, which is a factory's when it started a branch there or a
/// supervisor is live to rule.
fn solo_session(agents: &dyn AgentStore, task: &cas_types::Task) -> anyhow::Result<Result<Option<cas_types::Agent>, ()>> {
    let holder = agents.get_lease(&task.id)?.and_then(|lease| agents.get(&lease.agent_id).ok());
    let assignee = task.assignee.as_deref().and_then(|assignee| super::resolve_agent_identity(agents, assignee));
    let ended = assignee.is_none() && (task.deliverables.factory_branch_start.is_some()
        || agents.list(None)?.iter().any(|agent| agent.role == cas_types::AgentRole::Supervisor && agent.is_alive()));
    if ended || holder.iter().chain(&assignee).any(|agent| !outside_factory(agent)) { return Ok(Err(())); }
    Ok(Ok(holder.or(assignee).filter(cas_types::Agent::is_alive)))
}

/// Whether `caller` may rule on this task's approach itself: no factory, so no
/// supervisor, and no other open session is working on it.
pub(crate) fn owner_may_rule(agents: &dyn AgentStore, task: &cas_types::Task, caller: &cas_types::Agent) -> anyhow::Result<bool> {
    Ok(std::env::var_os("CAS_FACTORY_MODE").is_none() && outside_factory(caller)
        && solo_session(agents, task)?.is_ok_and(|open| open.is_none_or(|open| open.id == caller.id)))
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

fn markdown_tables(markdown: &str) -> Vec<(Vec<String>, Vec<Vec<String>>)> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut tables = Vec::new();
    let mut text = String::new();
    let mut cells = Vec::new();
    let mut headers = Vec::new();
    let mut rows = Vec::new();
    let mut in_table = false;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Table(_)) => {
                in_table = true;
                headers.clear();
                rows.clear();
            }
            Event::Start(Tag::TableHead | Tag::TableRow) if in_table => cells.clear(),
            Event::Start(Tag::TableCell) if in_table => text.clear(),
            Event::End(TagEnd::TableCell) if in_table => cells.push(text.trim().to_owned()),
            Event::End(TagEnd::TableHead) if in_table => {
                headers = std::mem::take(&mut cells);
            }
            Event::End(TagEnd::TableRow) if in_table => {
                rows.push(std::mem::take(&mut cells));
            }
            Event::End(TagEnd::Table) if in_table => {
                tables.push((std::mem::take(&mut headers), std::mem::take(&mut rows)));
                in_table = false;
            }
            Event::Text(part) | Event::Code(part) if in_table => text.push_str(&part),
            _ => {}
        }
    }
    tables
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

fn is_whole_flow_review(markdown: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let matrix = markdown_tables(markdown).into_iter().any(|(headers, rows)| {
        headers
            .iter()
            .map(|cell| cell.to_ascii_lowercase())
            .eq(["actor", "operation", "design", "observed"].map(String::from))
            && rows
                .iter()
                .any(|row| row.len() == 4 && row.iter().all(|cell| !cell.is_empty()))
    });
    let mut text = String::new();
    let mut heading = false;
    let mut mismatches = false;
    let mut mismatch_item = false;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Heading { .. } | Tag::Item) => text.clear(),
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

fn unrecorded_rejections(root: &Path, task_id: &str) -> anyhow::Result<usize> {
    Ok(supervisor_returns(root, task_id)?.iter().filter(|(_, returned)| returned["rejection"] == true).count())
}

/// Whether a return's reason passes on a review's rejection. Red CI, a merge
/// conflict or a source grant sends work back without judging it, and "re-park
/// for review" cites none.
fn cites_review(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase().replace("for review", "").replace("and review", "");
    !reason.contains("merge_source=") && (reason.contains("review") || rules_on_approach(&reason, |_| true)
        || reason.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| word.starts_with("ver-")))
}

/// The newest rejected verdict, once this task has been rejected twice.
fn latest_repeated_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<(String, chrono::DateTime<chrono::Utc>, u64)>> {
    let rejected = rejected_verdicts(root, task_id)?;
    let count = rejected.len() + unrecorded_rejections(root, task_id)?;
    Ok(rejected.into_iter().max_by_key(|verdict| verdict.created_at).filter(|_| count >= 2)
        .map(|verdict| (verdict.id, verdict.created_at, count as u64)))
}

fn rejected_verdicts(root: &Path, task_id: &str) -> anyhow::Result<Vec<cas_types::Verification>> {
    let mut verdicts = SqliteVerificationStore::open(root)?.get_for_task(task_id)?;
    verdicts.retain(|verdict| verdict.is_rejected());
    Ok(verdicts)
}

/// The recorded rejection of the delivery parked now, if it has one. A return
/// that passes it on is not a second rejection.
fn parked_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<String>> {
    let Some(dispatch) = cas_store::get_latest_verification_dispatch(root, task_id)?
        .filter(|dispatch| dispatch.state != cas_types::VerificationDispatchState::Invalidated) else { return Ok(None) };
    Ok(cas_store::get_verification_for_dispatch(root, &dispatch.id)?.filter(|verdict| verdict.is_rejected()).map(|verdict| verdict.id))
}

const APPROACH_ANSWERS: [&str; 3] = ["Approach stands: ", "Approach doesn't stand: ", "Simplest safe version: "];

/// The review's answers as the verdict summary keeps them, one line each.
pub(crate) fn approach_answers(stands: bool, why: &str, simplest: &str) -> String {
    let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}{}\n{}{}\n", APPROACH_ANSWERS[usize::from(!stands)], line(why), APPROACH_ANSWERS[2], line(simplest))
}

/// A supervisor's ruling on the approach: a line `approach: keep <why>`,
/// `approach: simplify` or `approach: drop`. Keeping it needs the reason, and
/// `keeps` decides whether that is enough.
fn rules_on_approach(text: &str, keeps: impl Fn(&str) -> bool) -> bool {
    text.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        let Some(ruling) = line.strip_prefix("approach:") else { return false };
        let ruling = ruling.trim_start();
        let (word, rest) = ruling.split_at(ruling.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(ruling.len()));
        matches!(word, "simplify" | "drop") || word == "keep" && rest.chars().any(char::is_alphanumeric) && keeps(rest)
    })
}

/// Whether `<why> operator #<message id>` cites the operator's own Commander
/// message, sent after `since`. An unreadable queue proves nothing.
fn operator_keeps(root: &Path, ruling: &str, since: Option<chrono::DateTime<chrono::Utc>>) -> bool {
    ruling.rsplit_once("operator #").is_some_and(|(why, id)| {
        let id = id.split(|c: char| !c.is_ascii_digit()).next().and_then(|id| id.parse().ok());
        why.chars().any(char::is_alphanumeric) && id.is_some_and(|id| matches!(
            crate::tools::core::rules::operator_message(root, id), Ok(Some(message)) if Some(message.created_at) > since))
    })
}

/// From the second rejection the supervisor rules on the approach before anyone
/// builds a third version. The debt comes from the task's history: a pushed
/// version replaces the latest dispatch, never the rejections. `returning` is the
/// reason of the supervisor's own request_changes, itself a rejection when it
/// cites a review nobody recorded. Without a factory the task's owner rules. From
/// the third rejection since an approval, keeping the approach takes an operator
/// message newer than that rejection.
pub(crate) fn approach_ruling_owed(root: &Path, task_id: &str, returning: Option<&str>) -> anyhow::Result<Option<McpError>> {
    let verdicts = SqliteVerificationStore::open(root)?.get_for_task(task_id)?;
    let rejected: Vec<_> = verdicts.iter().filter(|verdict| verdict.is_rejected()).collect();
    let returns = supervisor_returns(root, task_id)?;
    let unrecorded = returns.iter().filter(|(_, returned)| returned["rejection"] == true).map(|(at, _)| *at);
    let newest = rejected.iter().map(|verdict| verdict.created_at).chain(unrecorded.clone()).max();
    let returned = returns.iter().map(|(at, _)| *at).max();
    let another = returning.is_some_and(cites_review) && parked_rejection(root, task_id)?.is_none();
    let count = rejected.len() + unrecorded.clone().count() + usize::from(another);
    if count < 2 { return Ok(None); }
    // A return goes through only when nothing is owed, so one settles every
    // rejection up to it. So does an approval. Neither answers `another`.
    let approved = verdicts.iter().filter(|verdict| verdict.status == cas_types::VerificationStatus::Approved)
        .map(|verdict| verdict.created_at).max();
    let settled = !another && returned.max(approved) >= newest;
    let rounds = usize::from(another) + rejected.iter().map(|verdict| verdict.created_at).chain(unrecorded)
        .filter(|at| Some(*at) > approved).count();
    let mut since = if another { newest.max(returned) } else { newest };
    // What answered the second rejection never answers the third: the ruling is
    // newer than the version going back.
    if another && rounds >= 3 {
        since = since.max(cas_store::get_latest_verification_dispatch(root, task_id)?.map(|dispatch| dispatch.requested_at));
    }
    let rules = |text: &str| rules_on_approach(text, |ruling| rounds < 3 || operator_keeps(root, ruling, since));
    let ruled = settled || returning.is_some_and(rules)
        || task_events(root, task_id)?.iter().any(|event| Some(event.created_at) > since
            && (supervisor_decisions(std::slice::from_ref(event)).any(rules)
                || event.metadata.as_ref().and_then(|data| data["owner_decision"].as_str()).is_some_and(rules)));
    let verdict = rejected.iter().max_by_key(|verdict| verdict.created_at);
    if ruled { return Ok(None); }
    let task = crate::store::open_task_store(root)?.get(task_id)?;
    let solo = solo_session(crate::store::open_agent_store(root)?.as_ref(), &task)?.is_ok();
    Ok(Some(repeat_review_refusal(task_id, verdict.map(|verdict| verdict.id.as_str()), Some(count as u64), rounds < 3, solo)))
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
/// marks one of those; a recorded verdict already counts itself.
fn record_return(root: &Path, task: &cas_types::Task, supervisor_id: &str, reason: &str, rejection: bool) -> anyhow::Result<()> {
    crate::store::open_event_store(root)?.record(&Event::new(
        EventType::TaskNoteAdded, EventEntityType::Task, &task.id, format!("Delivery returned by the supervisor: {}", task.id),
    ).with_session(supervisor_id).with_metadata(serde_json::json!({
        "supervisor_return":{"reason":reason, "head":task.deliverables.factory_branch_anchor, "rejection":rejection}})))?;
    Ok(())
}

pub(crate) fn supervisor_returns(root: &Path, task_id: &str) -> anyhow::Result<Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)>> {
    Ok(task_events(root, task_id)?.into_iter()
        .filter_map(|event| Some((event.created_at, event.metadata?.get("supervisor_return")?.clone()))).collect())
}

// gate[G-172 repair]: Repeated rejections hold for the supervisor's ruling on the approach
// gate-audit[keep]: selector Chooses which rulings the refusal names; approach_ruling_owed decides whether `keep` settles it.
// gate-audit[solo]: selector Chooses who the refusal addresses; owner_may_rule decides whose note settles it.
fn repeat_review_refusal(task_id: &str, rejection_id: Option<&str>, count: Option<u64>, keep: bool, solo: bool) -> McpError {
    let rejections = count.map_or_else(|| "at least 2".into(), |count| count.to_string());
    let choices = if solo {
        let task = format!("{}task action", crate::tools::core::guidance::caller_prefix());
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

pub fn is_repair_hold(error: &McpError) -> bool {
    error.data.as_ref().and_then(|data| data.get("rule_id")).and_then(|rule| rule.as_str()) == Some(REPEAT_REVIEW_RULE_ID)
}

pub fn lease_claim_error(error: StoreError, fallback: impl FnOnce(StoreError) -> McpError) -> McpError {
    match error {
        StoreError::RepeatReviewRequired { task_id, rejection_id, count, .. } =>
            repeat_review_refusal(&task_id, Some(&rejection_id), Some(count), true, false),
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
    tracing::warn!(%task_id, %rejection, count, "repair after repeated rejections has no whole-flow review");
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

/// A supervisor's own return: it rules on the approach when one is owed, and
/// it is recorded so that the next review and the next return count it.
pub(crate) fn supervisor_transition<T>(
    root: &Path, task: &cas_types::Task, supervisor_id: &str, reason: &str,
    transition: impl FnOnce(&str, Option<&str>) -> Result<T, McpError>,
) -> Result<(T, String), McpError> {
    let unreadable = |error: anyhow::Error| McpError::new(ErrorCode::INTERNAL_ERROR, format!("Could not read the rejections of {}: {error}", task.id), None);
    if let Some(owed) = approach_ruling_owed(root, &task.id, Some(reason)).map_err(unreadable)? { return Err(owed); }
    let rejection = cites_review(reason) && parked_rejection(root, &task.id).map_err(unreadable)?.is_none();
    let returned = admitted_transition(root, &task.id, reason, transition)?;
    if let Err(error) = record_return(root, task, supervisor_id, reason.trim(), rejection) {
        tracing::warn!(task_id = %task.id, %error, "returned delivery not counted as a rejection");
    }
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

pub(crate) fn transition_error(root: &Path, task_id: &str, error: StoreError) -> McpError {
    if matches!(&error, StoreError::Parse(reason) if reason == REPEAT_REVIEW_REQUIRED) {
        let latest = latest_repeated_rejection(root, task_id).ok().flatten();
        return repeat_review_refusal(task_id, latest.as_ref().map(|(id, _, _)| id.as_str()), latest.as_ref().map(|(_, _, count)| *count), true, false);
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
    let Some(owed) = approach_ruling_owed(root, task_id, None)? else { return Ok(None) };
    let Some((rejection, _, _)) = latest_repeated_rejection(root, task_id)? else {
        return Ok(None);
    };
    let store = crate::store::open_task_store(root)?;
    if store.get(task_id)?.is_terminal() {
        return Ok(None);
    }
    let verdict = SqliteVerificationStore::open(root)?.get(&rejection)?;
    let owner = verdict.dispatch_id.as_deref()
        .map(|dispatch| cas_store::get_verification_dispatch(root, dispatch)).transpose()?
        .map(|dispatch| dispatch.owner_agent_id);
    let detail = enqueue_hold(root, task_id, &rejection, &owed.message, owner.as_deref())?;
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
    root: &Path, task_id: &str, verdict: &str, owed: &str, owner: Option<&str>,
) -> anyhow::Result<String> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let recipient = crate::supervisor_notices::resolve(
        &agents,
        owner,
        None,
    );
    let answers: String = SqliteVerificationStore::open(root)?.get(verdict)?.summary.lines()
        .filter(|line| APPROACH_ANSWERS.iter().any(|answer| line.starts_with(answer)))
        .map(|line| format!("\n{line}")).collect();
    let detail = format!(
        "{task_id} held after repeated verifier rejections.{}{answers}\n{owed}",
        common_failure(root, task_id)?,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecurringBlockingFile {
    pub(crate) file: String,
    pub(crate) rejection_count: usize,
    pub(crate) total_rejections: usize,
    pub(crate) categories: Vec<String>,
}

/// Files whose blocking findings recur across at least two distinct rejected
/// verifications for `task_id` (cas-1dbd / cas-60ea).
pub(crate) fn recurring_blocking_files(
    root: &Path,
    task_id: &str,
) -> anyhow::Result<Vec<RecurringBlockingFile>> {
    use std::collections::{BTreeMap, BTreeSet};
    let rejected: Vec<_> = SqliteVerificationStore::open(root)?
        .get_for_task(task_id)?
        .into_iter()
        .filter(|verdict| verdict.is_rejected())
        .collect();
    if rejected.len() < 2 {
        return Ok(Vec::new());
    }
    let mut files = BTreeMap::<String, (usize, BTreeSet<String>)>::new();
    for verdict in &rejected {
        let mut seen = BTreeSet::new();
        for issue in verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue)) {
            let label = issue.file_label();
            let (count, categories) = files.entry(label.to_owned()).or_default();
            categories.insert(issue.category.clone());
            if seen.insert(label) {
                *count += 1;
            }
        }
    }
    let total_rejections = rejected.len();
    let mut recurring: Vec<_> = files
        .into_iter()
        .filter(|(_, (count, _))| *count >= 2)
        .map(|(file, (rejection_count, categories))| RecurringBlockingFile {
            file,
            rejection_count,
            total_rejections,
            categories: categories.into_iter().collect(),
        })
        .collect();
    recurring.sort_by_key(|entry| std::cmp::Reverse(entry.rejection_count));
    Ok(recurring)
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

/// Name what the rejections share (cas-1dbd): files whose blocking findings
/// recur across rejected verdicts, or else the latest verdict's blockers.
fn common_failure(root: &Path, task_id: &str) -> anyhow::Result<String> {
    let recurring = recurring_blocking_files(root, task_id)?;
    let named: Vec<_> = recurring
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
        .collect();
    if !named.is_empty() {
        return Ok(format!(" Common failure: blocking findings recur in {}.", named.join("; ")));
    }
    // `get_for_task` lists newest first.
    let rejected: Vec<_> = SqliteVerificationStore::open(root)?
        .get_for_task(task_id)?
        .into_iter()
        .filter(|verdict| verdict.is_rejected())
        .collect();
    let latest: Vec<_> = rejected.first().map(|verdict| {
        verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue))
            .take(3).map(|issue| format!("{} ({})", issue.location(), issue.category)).collect()
    }).unwrap_or_default();
    Ok(if latest.is_empty() { String::new() } else { format!(" Latest blockers: {}.", latest.join("; ")) })
}

#[cfg(test)]
mod flow_tests {
    use super::*;
    use cas_store::VerificationStore;
    use cas_types::{IssueSeverity, Verification, VerificationIssue, VerificationStatus};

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

    #[test]
    fn recurring_blocking_files_matches_only_two_distinct_rejections_with_blocking_findings() {
        let temp = tempfile::TempDir::new().unwrap();
        let store = SqliteVerificationStore::open(temp.path()).unwrap();
        store.init().unwrap();

        let add_verdict = |id: &str, task_id: &str, issues: Vec<VerificationIssue>| {
            let mut v = Verification::new(id.into(), task_id.into());
            v.status = VerificationStatus::Rejected;
            v.issues = issues;
            store.add(&v).unwrap();
        };

        // Single rejection with 2 blocking issues in the same file -> not recurring.
        add_verdict("ver-single-1", "cas-single", vec![
            VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "First".into()),
            VerificationIssue::new("src/flow.rs".into(), "safety".into(), "Second".into()),
        ]);
        assert!(recurring_blocking_files(temp.path(), "cas-single").unwrap().is_empty());

        // Two rejections with blocking issues in different files -> not recurring.
        add_verdict("ver-diff-1", "cas-diff", vec![
            VerificationIssue::new("src/a.rs".into(), "correctness".into(), "Bug A".into()),
        ]);
        add_verdict("ver-diff-2", "cas-diff", vec![
            VerificationIssue::new("src/b.rs".into(), "correctness".into(), "Bug B".into()),
        ]);
        assert!(recurring_blocking_files(temp.path(), "cas-diff").unwrap().is_empty());

        // Two rejections with only warnings in the same file -> not recurring.
        let warning = |problem: &str| VerificationIssue {
            severity: IssueSeverity::Warning,
            ..VerificationIssue::new("src/warn.rs".into(), "style".into(), problem.into())
        };
        add_verdict("ver-warn-1", "cas-warn", vec![warning("Warn 1")]);
        add_verdict("ver-warn-2", "cas-warn", vec![warning("Warn 2")]);
        assert!(recurring_blocking_files(temp.path(), "cas-warn").unwrap().is_empty());

        // Two distinct rejections with blocking findings in the same file -> recurring.
        add_verdict("ver-same-1", "cas-same", vec![
            VerificationIssue::new("src/flow.rs".into(), "correctness".into(), "Missing guard".into()),
        ]);
        add_verdict("ver-same-2", "cas-same", vec![
            VerificationIssue::new("src/flow.rs".into(), "edge_case".into(), "Reverse transition".into()),
        ]);
        let recurring = recurring_blocking_files(temp.path(), "cas-same").unwrap();
        assert_eq!(recurring.len(), 1);
        assert_eq!(recurring[0].file, "src/flow.rs");
        assert_eq!(recurring[0].rejection_count, 2);
        assert_eq!(recurring[0].total_rejections, 2);
        assert_eq!(recurring[0].categories, vec!["correctness", "edge_case"]);
    }
}
