//! What a task's earlier rejections owe: the recorded verdicts and returns, the
//! ruling they wait for, the whole-flow review that releases a repair, and the
//! notice that holds the task.

use std::path::Path;

use cas_landing::repair_hold::mismatch_brief;
use cas_landing::repeat_review_refusal::repeat_review_refusal;
use cas_store::{AgentStore, SqliteVerificationStore, VerificationStore, resolve_agent_identity};
use cas_types::{Event, EventEntityType, EventType};
use rmcp::ErrorData as McpError;
use rmcp::model::ErrorCode;


#[cfg(test)]
mod tests;

pub const REVIEW_NOTE: &str = "whole-flow review:";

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
pub fn outside_factory(agent: &cas_types::Agent) -> bool {
    agent.role == cas_types::AgentRole::Standard && agent.agent_type != cas_types::AgentType::SubAgent
        && agent.parent_id.is_none() && agent.factory_session.is_none()
}

/// The open session working on the task, by its lease or else as assignee.
/// `Err` when the task belongs to a factory. An ended session leaves only its
/// name on the task, which is a factory's when it started a branch there or a
/// supervisor is live to rule.
pub fn solo_session(agents: &dyn AgentStore, task: &cas_types::Task) -> anyhow::Result<Result<Option<cas_types::Agent>, ()>> {
    let holder = agents.get_lease(&task.id)?.and_then(|lease| agents.get(&lease.agent_id).ok());
    let assignee = task.assignee.as_deref().and_then(|assignee| resolve_agent_identity(agents, assignee));
    let ended = assignee.is_none() && (task.deliverables.factory_branch_start.is_some()
        || agents.list(None)?.iter().any(|agent| agent.role == cas_types::AgentRole::Supervisor && agent.is_alive()));
    if ended || holder.iter().chain(&assignee).any(|agent| !outside_factory(agent)) { return Ok(Err(())); }
    Ok(Ok(holder.or(assignee).filter(cas_types::Agent::is_alive)))
}

pub fn verified_review_artifact(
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

pub fn markdown_tables(markdown: &str) -> Vec<(Vec<String>, Vec<Vec<String>>)> {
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

pub fn unrecorded_rejections(root: &Path, task_id: &str) -> anyhow::Result<usize> {
    Ok(supervisor_returns(root, task_id)?.iter().filter(|(_, returned)| returned["rejection"] == true).count())
}

/// Whether a return's reason passes on a review's rejection. Red CI, a merge
/// conflict or a source grant sends work back without judging it, and "re-park
/// for review" cites none.
pub fn cites_review(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase().replace("for review", "").replace("and review", "");
    !reason.contains("merge_source=") && (reason.contains("review") || rules_on_approach(&reason, |_| true)
        || reason.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| word.starts_with("ver-")))
}

/// The newest rejected verdict, once this task has been rejected twice.
pub fn latest_repeated_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<(String, chrono::DateTime<chrono::Utc>, u64)>> {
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
pub fn parked_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<String>> {
    let Some(dispatch) = cas_store::get_latest_verification_dispatch(root, task_id)?
        .filter(|dispatch| dispatch.state != cas_types::VerificationDispatchState::Invalidated) else { return Ok(None) };
    Ok(cas_store::get_verification_for_dispatch(root, &dispatch.id)?.filter(|verdict| verdict.is_rejected()).map(|verdict| verdict.id))
}

pub const APPROACH_ANSWERS: [&str; 3] = ["Approach stands: ", "Approach doesn't stand: ", "Simplest safe version: "];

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
            crate::operator_message::operator_message(root, id), Ok(Some(message)) if Some(message.created_at) > since))
    })
}

/// From the second rejection the supervisor rules on the approach before anyone
/// builds a third version. The debt comes from the task's history: a pushed
/// version replaces the latest dispatch, never the rejections. `returning` is the
/// reason of the supervisor's own request_changes, itself a rejection when it
/// cites a review nobody recorded. Without a factory the task's owner rules. From
/// the third rejection since an approval, keeping the approach takes an operator
/// message newer than that rejection.
pub fn approach_ruling_owed(root: &Path, task_id: &str, returning: Option<&str>) -> anyhow::Result<Option<McpError>> {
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

pub fn supervisor_returns(root: &Path, task_id: &str) -> anyhow::Result<Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)>> {
    Ok(task_events(root, task_id)?.into_iter()
        .filter_map(|event| Some((event.created_at, event.metadata?.get("supervisor_return")?.clone()))).collect())
}

pub fn require_review(root: &Path, task_id: &str) -> Result<Option<String>, McpError> {
    Ok(admit_repair(root, task_id)?.artifact_id)
}

#[derive(Default)]
pub struct RepairAdmission {
    reviewed_rejection: Option<String>,
    pub artifact_id: Option<String>,
}

impl RepairAdmission {
    pub fn reviewed(&self) -> Option<&str> {
        self.reviewed_rejection.as_deref()
    }

    pub fn brief(&self) -> String {
        self.artifact_id.as_deref().map(mismatch_brief).unwrap_or_default()
    }
}

pub fn admit_repair(root: &Path, task_id: &str) -> Result<RepairAdmission, McpError> {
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
pub struct RecurringBlockingFile {
    pub file: String,
    pub rejection_count: usize,
    pub total_rejections: usize,
    pub categories: Vec<String>,
}

/// Files whose blocking findings recur across at least two distinct rejected
/// verifications for `task_id` (cas-1dbd / cas-60ea).
pub fn recurring_blocking_files(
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
