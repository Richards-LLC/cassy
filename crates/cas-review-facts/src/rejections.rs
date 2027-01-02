//! What a task's earlier rejections owe: the recorded verdicts and returns, the
//! ruling they wait for, the whole-flow review that releases a repair, and the
//! notice that holds the task.

use std::path::{Path, PathBuf};

use cas_landing::repair_hold::mismatch_brief;
use cas_landing::repeat_review_refusal::{VersionSize, growth, repair_limit_refusal, repeat_review_refusal};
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

/// Only reviews since the last approval can hold a new repair.
struct History {
    rejected: Vec<cas_types::Verification>,
    returns: Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)>,
}

impl History {
    fn read(root: &Path, task_id: &str) -> anyhow::Result<Self> {
        let verdicts = SqliteVerificationStore::open(root)?.get_for_task(task_id)?;
        let approved = verdicts.iter().find(|v| v.is_approved()).map(|v| v.created_at);
        let rejected = verdicts.into_iter().filter(|v| v.is_rejected() && Some(v.created_at) > approved).collect();
        let returns = supervisor_returns(root, task_id)?.into_iter().filter(|(at, _)| Some(*at) > approved).collect();
        Ok(Self { rejected, returns })
    }

    fn brief(&self) -> String {
        let mut brief = String::new();
        for verdict in self.rejected.iter().rev() {
            brief.push_str(&format!("\n{}: {}", verdict.id, verdict.summary));
            for issue in verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue)) {
                brief.push_str(&format!("\n{} ({}): {}", issue.location(), issue.category, issue.problem));
            }
        }
        for (_, review) in &self.returns {
            if review["rejection"] == true && let Some(reason) = review["reason"].as_str() {
                let label = if review["held"] == true { "Pending outside review" } else { "Outside review" };
                brief.push_str(&format!("\n{label}: {reason}"));
            }
        }
        brief
    }
}

pub fn repair_brief(root: &Path, task_id: &str) -> anyhow::Result<String> {
    Ok(History::read(root, task_id)?.brief())
}

pub fn rejected_before(root: &Path, task_id: &str, dispatch: &str) -> anyhow::Result<bool> {
    let history = History::read(root, task_id)?;
    Ok(history.rejected.iter().any(|v| v.dispatch_id.as_deref() != Some(dispatch))
        || history.returns.iter().any(|(_, r)| r["rejection"] == true))
}

/// Whether a return's reason passes on a review's rejection. "Re-park for
/// review" cites none.
fn cites_review(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase().replace("for review", "").replace("and review", "");
    reason.contains("review") || rules_on_approach(&reason)
        || reason.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| word.starts_with("ver-"))
}

/// Whether a return is a failed round. Red CI, failing tests, a merge conflict or a source
/// grant sends work back without judging it. Anything else judges it, cited
/// review or not, so leaving the word out never hides a round.
pub fn fails_delivery(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    !lower.contains("merge_source=") && (cites_review(reason) || !["failing test", "merge conflict", "conflicts with main", "conflicts with the target"].iter().any(|cause| lower.contains(cause))
        && !lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| matches!(word, "ci" | "rebase" | "lint" | "fmt")))
}

/// The newest rejected verdict, once this task has been rejected twice.
pub fn latest_repeated_rejection(root: &Path, task_id: &str) -> anyhow::Result<Option<(String, chrono::DateTime<chrono::Utc>, u64)>> {
    if cas_runtime::config::Config::load(root)?.verification_advisory_only() { return Ok(None); }
    let Some(rounds) = cas_store::RepairLimit::review_rounds(root, task_id, false, "")? else { return Ok(None) };
    Ok(rounds.rejection_id.map(|id| (id, rounds.failed_at, rounds.count)))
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
/// `approach: simplify` or `approach: drop`. Keeping it needs the reason.
fn rules_on_approach(text: &str) -> bool {
    approach_ruling(text).is_some()
}

fn approach_ruling(text: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let line = line.trim().to_ascii_lowercase();
        let ruling = line.strip_prefix("approach:")?;
        let ruling = ruling.trim_start();
        let (word, rest) = ruling.split_at(ruling.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(ruling.len()));
        (matches!(word, "simplify" | "drop") || word == "keep" && rest.chars().any(char::is_alphanumeric)).then(|| word.to_owned())
    })
}

/// Where a review records the commit it covered.
pub fn review_scope_path(root: &Path, dispatch: &str) -> PathBuf {
    cas_store::RepairLimit::review_scope_path(root, dispatch)
}

fn version_size(root: &Path, task: &cas_types::Task, head: &str) -> Option<VersionSize> {
    let (repo, target) = cas_workflow::factory_delivery_wake::task_context(root, &task.id).ok()?;
    let start = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    let (added, files) = cas_workflow::delivery_identity::DeliveryIdentity::measure(&repo, head, &target, start)?.size()?;
    Some(VersionSize { head: head.to_owned(), added, files })
}

/// A size that can't be read is left out.
fn rejected_sizes(root: &Path, task_id: &str, include_parked: bool) -> Vec<VersionSize> {
    let Ok(task) = crate::store::open_task_store(root).and_then(|tasks| Ok(tasks.get(task_id)?)) else { return Vec::new() };
    let parked = include_parked.then(|| delivered_head(root, &task).ok().flatten()).flatten();
    let mut heads: Vec<_> = cas_store::RepairLimit::rejected_heads(root, task_id).unwrap_or_default().into_iter()
        .filter_map(|(_, head)| head).chain(parked).collect();
    // A refused return and the verdict on the same version are one rejection.
    heads.dedup();
    heads.iter().filter_map(|head| version_size(root, &task, head)).collect()
}

/// The rejected version and `head`, when `head` repairs it after `approach:
/// simplify` and adds more lines.
pub fn grew_after_simplify(root: &Path, task: &cas_types::Task, head: &str) -> anyhow::Result<Option<(VersionSize, VersionSize)>> {
    let mut heads = cas_store::RepairLimit::rejected_heads(root, &task.id)?;
    let Some((_, Some(rejected))) = heads.pop() else { return Ok(None) };
    let previous = heads.iter().rev().find(|(_, head)| head.as_ref() != Some(&rejected)).map(|(at, _)| *at);
    let ruling = task_events(root, &task.id)?.into_iter().filter(|event| Some(event.created_at) > previous)
        .filter_map(|event| {
            let data = event.metadata?;
            let returned = &data["supervisor_return"];
            let reason = if returned["held"] == true { None } else { returned["reason"].as_str() };
            let text = data["supervisor_decision"].as_str().or(data["owner_decision"].as_str()).or(reason)?;
            Some((event.created_at, approach_ruling(text)?))
        }).max_by_key(|(at, _)| *at);
    if rejected == head || ruling.is_none_or(|(_, ruling)| ruling != "simplify") { return Ok(None); }
    Ok(version_size(root, task, &rejected).zip(version_size(root, task, head)).filter(|(before, after)| after.added > before.added))
}

pub fn growth_warning(grew: &Option<(VersionSize, VersionSize)>) -> String {
    grew.as_ref().map(|(before, after)| format!(
        "\n\nWARNING: the ruling was `approach: simplify`, but this version adds more lines than the one it repairs: {} → {}.",
        before.added, after.added)).unwrap_or_default()
}

/// Returns that name CI, a conflict or a source grant go uncounted this often.
/// Later ones count, so no wording sends a delivery back without limit. In the
/// round the operator allowed, every return counts.
const FREE_RETURNS: usize = 2;

/// The version a return judges. An epic records no anchor; its dispatch holds the head.
pub fn delivered_head(root: &Path, task: &cas_types::Task) -> anyhow::Result<Option<String>> {
    match &task.deliverables.factory_branch_anchor {
        Some(anchor) => Ok(Some(anchor.clone())),
        None => Ok(cas_store::RepairLimit::dispatched_head(root, &task.id)?),
    }
}

/// Whether returning the parked delivery for `reason` is a failed round that
/// neither a verdict nor an earlier refused return has recorded.
pub fn unrecorded_failure(root: &Path, task: &cas_types::Task, reason: &str) -> anyhow::Result<bool> {
    if parked_rejection(root, &task.id)?.is_some() { return Ok(false); }
    let returns = supervisor_returns(root, &task.id)?;
    if !fails_delivery(reason) && cas_store::repair_limit(root, &task.id, false, "")?.is_none() {
        let approved = SqliteVerificationStore::open(root)?.get_for_task(&task.id)?.into_iter()
            .filter(|verdict| verdict.status == cas_types::VerificationStatus::Approved).map(|verdict| verdict.created_at).max();
        let free = returns.iter().filter(|(at, returned)| returned["free"] == true && Some(*at) > approved).count();
        if free < FREE_RETURNS { return Ok(false); }
    }
    let returned = returns.iter().filter(|(_, returned)| returned["held"] != true).map(|(at, _)| *at).max();
    let head = delivered_head(root, task)?;
    Ok(!returns.iter().any(|(at, held)| held["held"] == true && Some(*at) > returned
        && held["head"].as_str() == head.as_deref()))
}

/// Refuse to start another round of a task at the limit on failed rounds.
pub fn refuse_past_limit(root: &Path, task_id: &str) -> Result<(), McpError> {
    match cas_store::repair_limit(root, task_id, false, "") {
        Ok(Some(limit)) if limit.operator.is_none() => {
            // The stop holds even when the operator can't be told yet.
            if let Err(error) = ask_operator(root, task_id) { tracing::warn!(%task_id, %error, "operator not told of the stop"); }
            Err(repair_limit_refusal(task_id, limit.rejection_id.as_deref(), limit.count, &rejected_sizes(root, task_id, false)))
        }
        Ok(_) => Ok(()),
        Err(error) => Err(McpError::new(ErrorCode::INTERNAL_ERROR, format!("Could not read the failed rounds of {task_id}: {error}"), None)),
    }
}

/// A supervisor-owned epic has no worker, so its owner answers for it.
fn delivery_worker(task: &cas_types::Task) -> Option<&str> {
    task.deliverables.factory_branch_start.as_ref().map(|start| start.assignee.as_str())
        .or(task.assignee.as_deref()).or(task.epic_verification_owner.as_deref())
}

/// Each field occupies its own line. Compare the whole path, including spaces.
/// The worker name references the session without copying private transcript text.
fn cites_candidate(root: &Path, task: &cas_types::Task, head: Option<&str>, text: &str) -> bool {
    let Some(worker) = delivery_worker(task) else { return false };
    let field = |key: &str| {
        let mut values = text.lines().filter_map(|line| line.trim().strip_prefix(key)).map(str::trim);
        let value = values.next()?;
        (!value.is_empty() && values.next().is_none()).then_some(value)
    };
    let (Some(source), Some(correction), Some(rationale)) =
        (field("source:"), field("correction:"), field("rationale:")) else { return false };
    if field("worker:") != Some(worker) || correction == rationale
        || [head, Some(source), Some(worker)].into_iter().flatten().any(|s| s == correction || s == rationale)
    { return false; }
    let delivery = &task.deliverables;
    let proof = delivery.no_delivery_close_intent.as_ref().and_then(|intent| intent.no_code_proof.as_deref());
    // An epic binds its assembled head without a worker's branch start.
    let base = delivery.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    let report = delivery.evidence_only.is_some() || delivery.negative_result.is_some() || proof.is_some()
        || base.is_none() && task.execution_note.as_deref() == Some("no-code");
    if let Some(head) = head.filter(|head| !report && base != Some(*head)) {
        let Ok((repo, target)) = cas_workflow::factory_delivery_wake::task_context(root, &task.id) else { return false };
        return field("candidate:") == Some(head)
            && cas_workflow::delivery_identity::DeliveryIdentity::measure(&repo, head, &target, base)
                .is_some_and(|delivery| delivery.paths.iter().any(|path| path == source));
    }
    // A report may have an incidental checkout but its source is the recorded proof.
    task.external_ref.as_deref() == Some(source)
        || proof == Some(source)
        || delivery.evidence_only.as_ref().is_some_and(|e| e.artifact_path == source || e.reference == source)
        || delivery.negative_result.as_ref().is_some_and(|e| e.artifact_path == source || e.reference == source)
}

/// From the second rejection the supervisor rules on the approach before anyone
/// builds a third version. The debt comes from the task's history: a pushed
/// version replaces the latest dispatch, never the rejections. `returning` is the
/// reason of the supervisor's own request_changes, itself a rejection when it
/// fails a delivery nobody recorded. Without a factory the task's owner rules.
/// From the third failed round since an approval only the operator allows another.
pub fn approach_ruling_owed(root: &Path, task_id: &str, returning: Option<&str>) -> anyhow::Result<Option<McpError>> {
    if cas_runtime::config::Config::load(root)?.verification_advisory_only() { return Ok(None); }
    let task = crate::store::open_task_store(root)?.get(task_id)?;
    let another = match returning {
        Some(reason) => unrecorded_failure(root, &task, reason)?,
        None => false,
    };
    let Some(rounds) = cas_store::RepairLimit::review_rounds(root, task_id, another, returning.unwrap_or_default())?
        else { return Ok(None) };
    // The store checks keep eligibility on operator citations too, including
    // direct lease and review admissions that never enter this function.
    if rounds.operator.is_some() { return Ok(None); }
    let history = History::read(root, task_id)?;
    let mut detail = history.brief();
    if rounds.repeated_blocker { detail.push_str("\nA blocking finding recurred. Cannot keep this approach."); }
    if rounds.negative_approach { detail.push_str("\nA reviewer rejected the approach. Cannot keep this approach."); }
    if another && let Some(reason) = returning { detail.push_str(&format!("\nPending outside review: {reason}")); }
    if rounds.requires_operator() {
        ask_operator(root, task_id)?;
        let mut error = repair_limit_refusal(task_id, rounds.rejection_id.as_deref(), rounds.count, &rejected_sizes(root, task_id, another));
        error.message.to_mut().push_str(&detail);
        return Ok(Some(error));
    }
    let returned = history.returns.iter().filter(|(_, r)| r["held"] != true).map(|(at, _)| *at).max();
    let newest = history.rejected.first().map(|v| v.created_at).max(Some(rounds.failed_at));
    if !another && returned >= newest { return Ok(None); }
    let since = if another { newest.max(returned) } else { newest };
    let events = task_events(root, task_id)?;
    let decision = events.iter().filter(|event| Some(event.created_at) > since)
        .filter_map(|event| {
            let data = event.metadata.as_ref()?;
            let note = data["supervisor_decision"].as_str().or(data["owner_decision"].as_str())?;
            rules_on_approach(note).then_some((event.created_at, note))
        }).max_by_key(|(at, _)| *at);
    let text = returning.filter(|reason| rules_on_approach(reason)).or(decision.map(|(_, note)| note));
    let solo = solo_session(crate::store::open_agent_store(root)?.as_ref(), &task)?.is_ok();
    // After a permitted push the anchor can move. The rejected candidate is
    // still the one the decision must cite until the next review.
    let reviewed = if another { None } else { rounds.rejected_heads.last().and_then(|(_, head)| head.as_deref()) };
    let delivered = delivered_head(root, &task)?;
    let head = reviewed.or(delivered.as_deref());
    if let Some(text) = text {
        match approach_ruling(text).as_deref() {
            Some("drop") => detail.push_str("\nApproach dropped. Cancel this task instead of sending a repair."),
            Some("keep") if rounds.negative_approach || rounds.repeated_blocker => (),
            Some("simplify" | "keep") if solo || cites_candidate(root, &task, head, text) => return Ok(None),
            _ => (),
        }
    }
    if !solo && let Some(worker) = delivery_worker(&task) {
        if let Some(head) = head { detail.push_str(&format!("\ncandidate: {head}")); }
        detail.push_str(&format!("\nworker: {worker}"));
    }
    let mut error = repeat_review_refusal(task_id, rounds.rejection_id.as_deref(), rounds.count, &rejected_sizes(root, task_id, another), solo);
    error.message.to_mut().push_str(&detail);
    Ok(Some(error))
}

pub fn supervisor_returns(root: &Path, task_id: &str) -> anyhow::Result<Vec<(chrono::DateTime<chrono::Utc>, serde_json::Value)>> {
    Ok(task_events(root, task_id)?.into_iter()
        .filter_map(|event| Some((event.created_at, event.metadata?.get("supervisor_return")?.clone()))).collect())
}

pub fn require_review(root: &Path, task_id: &str) -> Result<Option<String>, McpError> {
    refuse_past_limit(root, task_id)?;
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
    let mut owed = owed.message.to_string();
    if let Some(dispatch) = verdict.dispatch_id.as_deref().filter(|_| verdict.rejects_on_warnings_only()) {
        owed = format!("{owed}\n{}", crate::verdict::accept_rejection(Some(&verdict), task_id, dispatch));
    }
    let detail = enqueue_hold(root, task_id, &rejection, &owed, owner.as_deref())?;
    Ok(Some(RepeatHold { detail: format!("\n{detail}") }))
}

pub fn settle_repeated_rejections(root: &Path, now: chrono::DateTime<chrono::Utc>) -> anyhow::Result<()> {
    if cas_runtime::config::Config::load(root)?.verification_advisory_only() { return Ok(()); }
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

/// Tell the operator once per stop what failed and what was last decided.
pub fn ask_operator(root: &Path, task_id: &str) -> anyhow::Result<()> {
    if cas_runtime::config::Config::load(root)?.verification_advisory_only() { return Ok(()); }
    let Some(limit) = cas_store::repair_limit(root, task_id, false, "")?.filter(|limit| limit.operator.is_none()) else { return Ok(()) };
    if crate::store::open_task_store(root)?.get(task_id)?.is_terminal() { return Ok(()); }
    // Naming another task here would make a bare "one more round" reply ambiguous.
    let first = |text: &str| text.trim().lines().next().unwrap_or_default().split(' ')
        .map(|word| if word.to_ascii_lowercase().contains("cas-") && !word.contains(task_id) { "another task" } else { word })
        .collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>();
    let events = task_events(root, task_id)?;
    let returns = supervisor_returns(root, task_id)?;
    let decisions = supervisor_decisions(&events).filter(|note| rules_on_approach(note));
    let decided = events.iter().filter(|event| supervisor_decisions(std::slice::from_ref(event)).any(rules_on_approach))
        .map(|event| event.created_at).zip(decisions)
        .chain(returns.iter().filter(|(_, returned)| returned["held"] != true)
            .filter_map(|(at, returned)| Some((*at, returned["reason"].as_str()?))))
        .max_by_key(|(at, _)| *at).map_or_else(|| "none".into(), |(_, text)| first(text));
    let failed = returns.iter().filter(|(_, returned)| returned["rejection"] == true)
        .filter_map(|(at, returned)| Some((*at, returned["reason"].as_str()?.lines()
            .filter(|line| !rules_on_approach(line)).collect::<Vec<_>>().join(" "))))
        .chain(History::read(root, task_id)?.rejected.into_iter().map(|verdict| (verdict.created_at, verdict.summary)))
        .max_by_key(|(at, _)| *at).map(|(_, text)| first(&text)).unwrap_or_default();
    let detail = format!(
        "{task_id} stopped after {} failed review rounds.{}{} Last failure: {failed}\nLast decision: {decided}\n\
         Reply \"one more round\" to allow one, or say to stop the task.",
        limit.count, growth(&rejected_sizes(root, task_id, false)), common_failure(root, task_id)?);
    crate::supervisor_notices::enqueue_once(
        root, &crate::supervisor_notices::Recipient::operator("supervisor-recovery"), "repair_limit", &detail,
        &format!("{task_id}:{}", limit.failed_at.to_rfc3339()), Some(serde_json::json!({"task_id":task_id})),
    )?;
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
    Ok(recurring(&History::read(root, task_id)?.rejected))
}

fn recurring(rejected: &[cas_types::Verification]) -> Vec<RecurringBlockingFile> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut occurrences = BTreeMap::<_, BTreeSet<_>>::new();
    for verdict in rejected {
        for key in verdict.rejection.blockers.iter().flatten() {
            occurrences.entry(key).or_default().insert(&verdict.id);
        }
    }
    let mut files = BTreeMap::<String, (usize, BTreeSet<String>)>::new();
    for verdict in rejected {
        let mut seen = BTreeSet::new();
        for (issue, key) in verdict.issues.iter().zip(&verdict.rejection.blockers) {
            if !key.as_ref().is_some_and(|key| occurrences[key].len() >= 2) { continue; }
            let label = issue.file_label();
            let (count, categories) = files.entry(label.to_owned()).or_default();
            categories.insert(issue.category.clone());
            if seen.insert(label) { *count += 1; }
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
    recurring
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
    let rejected = History::read(root, task_id)?.rejected;
    let latest: Vec<_> = rejected.first().map(|verdict| {
        verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue))
            .take(3).map(|issue| format!("{} ({})", issue.location(), issue.category)).collect()
    }).unwrap_or_default();
    Ok(if latest.is_empty() { String::new() } else { format!(" Latest blockers: {}.", latest.join("; ")) })
}
