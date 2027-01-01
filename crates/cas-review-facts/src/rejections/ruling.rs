//! What a supervisor read before ruling on a twice-rejected delivery: the
//! brief, the worker's transcript, the rejected diff and the task. Each
//! citation is looked up in its source, so a claim to have read it is not enough.

use std::path::Path;

use cas_types::Task;
use chrono::{DateTime, Utc};
use rmcp::ErrorData as McpError;

use crate::cloud::peer_mailbox::{MailboxHooks, transcript};

/// Shorter quotes match by chance.
const MIN_QUOTE: usize = 12;

/// The rejected version a ruling is about.
pub(super) enum Candidate {
    Commit(String),
    /// Work that changes nothing in Git: the record its review judged, with the
    /// words the worker closed on or, without those, the verdict's.
    Record { id: String, dispatch: Option<String>, text: String },
}

impl Candidate {
    pub(super) fn id(&self) -> &str {
        match self { Self::Commit(id) | Self::Record { id, .. } => id }
    }

    /// How a ruling cites it.
    pub(super) fn citation(&self) -> String {
        match self {
            Self::Commit(head) => format!("{} <path> \"<words from a changed line>\"", head.get(..12).unwrap_or(head)),
            Self::Record { id, .. } => format!("{id} \"<words from the rejected close reason or verdict>\""),
        }
    }
}

pub(super) fn candidate(root: &Path, task: &Task) -> anyhow::Result<Option<Candidate>> {
    if let Some(head) = &task.deliverables.factory_branch_anchor { return Ok(Some(Candidate::Commit(head.clone()))); }
    if let Some(intent) = &task.deliverables.no_delivery_close_intent {
        return Ok(Some(Candidate::Record { id: intent.dispatch_id.clone(), dispatch: Some(intent.dispatch_id.clone()), text: intent.reason.clone() }));
    }
    // A review of work outside Git records the commit it ran at, which changes nothing.
    if let Some((_, Some(head))) = super::rejected_heads(root, &task.id)?.pop()
        && delivery(root, task, &head).is_none_or(|delivery| !delivery.paths.is_empty()) { return Ok(Some(Candidate::Commit(head))); }
    Ok(super::rejected_verdicts(root, &task.id)?.into_iter().max_by_key(|verdict| verdict.created_at)
        .map(|verdict| Candidate::Record { id: verdict.id, dispatch: verdict.dispatch_id, text: verdict.summary }))
}

pub(super) fn with_missing(mut owed: McpError, missing: &[String]) -> McpError {
    if !missing.is_empty() {
        owed.message = format!("{}\nThis ruling does not count yet: {}.", owed.message, missing.join("; ")).into();
    }
    owed
}

/// What keeps `ruling` from allowing a repair; empty when its reason and all
/// four citations hold for the current candidate.
pub(super) fn unsupported(root: &Path, task: &Task, ruling: &str) -> anyhow::Result<Vec<String>> {
    let cited = |source: &str| ruling.lines().find_map(|line| line.trim().strip_prefix(source)?.strip_prefix(' ')).unwrap_or_default();
    let mut missing = Vec::new();
    let mut findings = Vec::new();
    let mut check = |source: &str, finding: &str, problem: Option<String>| {
        let finding = words(finding).to_lowercase();
        if let Some(problem) = problem {
            missing.push(format!("{source}: {problem}"));
        } else if !specific(&finding) || findings.contains(&finding) {
            missing.push(format!("{source}: say specifically what you found, not that you read it"));
        }
        findings.push(finding);
    };

    let why = ruling.lines().rev().find_map(|line| {
        let line = line.trim();
        line.get(..9).filter(|start| start.eq_ignore_ascii_case("approach:"))?;
        line[9..].trim_start().split_once(' ').map(|(_, why)| why)
    }).unwrap_or_default();
    check("approach", why, None);

    let written = |text: String| if text.trim().is_empty() { task.title.clone() } else { text };
    for (source, text) in [
        ("brief", written(format!("{}\n{}", task.description, task.design))),
        ("task", written(task.acceptance_criteria.clone())),
    ] {
        let finding = quoting(cited(source), |quote| cites(quote, &text));
        check(source, finding.unwrap_or_default(), finding.is_none().then(|| "quote its own words".into()));
    }

    let line = cited("diff");
    let (version, path) = line.split('"').next().unwrap_or_default().trim().split_once(' ')
        .unwrap_or((line.split(' ').next().unwrap_or_default(), ""));
    let mut finding = None;
    let problem = match candidate(root, task)? {
        None => Some("this task has no recorded candidate".into()),
        Some(Candidate::Commit(head)) if version.len() < 7 || !head.starts_with(version) => Some(format!("cite the rejected candidate {head}")),
        Some(Candidate::Commit(head)) => match delivery(root, task, &head) {
            None => Some(format!("Git can't read the delivery at {head}")),
            Some(delivery) => {
                // A whole changed line is enough, however short it is.
                finding = delivery.changed_lines(path.trim()).and_then(|lines| quoting(line, |quote|
                    cites(quote, &lines) || lines.lines().any(|line| !quote.trim().is_empty() && words(line) == words(quote))));
                finding.is_none().then(|| "quote a line this candidate changes, with its path".into())
            }
        },
        Some(Candidate::Record { id, .. }) if version != id => Some(format!("nothing changed in Git; cite the rejected record {id}")),
        Some(Candidate::Record { text, .. }) => {
            finding = quoting(line, |quote| cites(quote, &text));
            finding.is_none().then(|| "quote that record's own words".into())
        }
    };
    check("diff", finding.unwrap_or_default(), problem);

    let (at, finding) = cited("transcript").split_once(": ").unwrap_or_default();
    check("transcript", finding, transcript_problem(root, task, at.trim())?);
    Ok(missing)
}

pub(super) fn delivery(root: &Path, task: &Task, head: &str) -> Option<cas_workflow::delivery_identity::DeliveryIdentity> {
    let (repo, target) = cas_workflow::factory_delivery_wake::task_context(root, &task.id).ok()?;
    let start = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    cas_workflow::delivery_identity::DeliveryIdentity::measure(&repo, head, &target, start)
}

/// A record is named by its time alone, which keeps the transcript's words out
/// of the task. It belongs to the task's worker and to the rejected version.
fn transcript_problem(root: &Path, task: &Task, cited: &str) -> anyhow::Result<Option<String>> {
    let Some(at) = record_time(cited) else { return Ok(Some("cite the timestamp of one of the worker's records".into())) };
    if Some(at) <= previous_round(root, task)? { return Ok(Some("that record is older than the previous rejection".into())); }
    let Some(assignee) = task.assignee.as_deref() else { return Ok(Some("this task names no worker".into())) };
    let query = transcript::Query {
        session: "current".into(), context: 0,
        pattern: format!("\"(timestamp|timestamp_us|created_at)\":\"?{}[\",}}]", cited.replace('.', "\\.").replace('+', "\\+")),
    };
    let mut problem = format!("{assignee}'s transcript is unavailable");
    for worker in crate::store::open_agent_store(root)?.list(None)?.iter().filter(|agent| agent.id == assignee || agent.name == assignee) {
        match transcript::excerpt(&MailboxHooks::APPLICATION, root, worker, &query) {
            Ok((_, records, _)) if records.lines().any(|record| stamped(record, cited)) => return Ok(None),
            Ok(_) => problem = format!("{assignee}'s recent transcript has no record at that time"),
            Err(_) => {}
        }
    }
    Ok(Some(problem))
}

/// When the round before the one being ruled on failed. Rounds are counted, not
/// commits: a repaired report or artifact is reviewed again at the same commit.
fn previous_round(root: &Path, task: &Task) -> anyhow::Result<Option<DateTime<Utc>>> {
    let returns = super::supervisor_returns(root, &task.id)?;
    let mut failed: Vec<_> = super::rejected_verdicts(root, &task.id)?.into_iter().map(|verdict| (verdict.created_at, false))
        .chain(returns.iter().filter(|(_, returned)| returned["rejection"] == true).map(|(at, returned)| (*at, returned["held"] == true)))
        .collect();
    failed.sort();
    if super::unrecorded_failure(root, task, "review")? { return Ok(failed.pop().map(|(at, _)| at)); }
    // The newest failure is this round. A return refused just before it, with
    // nothing sent back or allowed since, is the same round.
    let Some((newest, _)) = failed.pop() else { return Ok(None) };
    let moved: Vec<_> = super::task_events(root, &task.id)?.into_iter().filter(|event| event.metadata.as_ref().is_some_and(|data|
        data["reviewed_candidate"].is_string() || data["supervisor_return"].is_object() && data["supervisor_return"]["held"] != true))
        .map(|event| event.created_at).collect();
    Ok(failed.into_iter().rev().find(|(at, held)| !held || moved.iter().any(|moved| moved > at && *moved < newest)).map(|(at, _)| at))
}

/// Whether `cited` is the record's own time, not one its content mentions.
fn stamped(record: &str, cited: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(record).is_ok_and(|record| ["timestamp", "timestamp_us", "created_at"].iter()
        .any(|field| record[field].as_str() == Some(cited) || record[field].is_u64() && record[field].to_string() == cited))
}

/// Harnesses stamp records in RFC 3339; Grok also in Unix microseconds.
fn record_time(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) { return Some(at.with_timezone(&Utc)); }
    (text.len() == 16).then(|| DateTime::from_timestamp_micros(text.parse().ok()?)).flatten()
}

/// Words that only say a source was read or judged.
const ATTESTATION: &[&str] = &[
    "a", "about", "above", "acceptance", "all", "already", "am", "an", "and", "any", "are", "as", "at", "be", "been", "brief", "by",
    "careful", "carefully", "checked", "complete", "completely", "confirmed", "correct", "criteria", "delivery", "diff", "done", "each",
    "entire", "every", "everything", "examined", "fine", "for", "four", "from", "full", "fully", "good", "had", "has", "have", "i", "in",
    "inspected", "is", "issue", "issues", "it", "its", "looked", "looks", "me", "my", "no", "not", "nothing", "of", "ok", "okay", "on",
    "original", "our", "problem", "problems", "read", "reread", "review", "reviewed", "right", "saw", "seen", "so", "something", "source",
    "sources", "studied", "supervisor", "task", "that", "the", "their", "them", "there", "these", "they", "this", "thoroughly", "through",
    "to", "transcript", "understand", "understood", "verified", "was", "we", "well", "went", "were", "whole", "will", "with", "work",
    "worker", "works", "wrong",
];

/// At least three different words beyond saying that something was read.
fn specific(finding: &str) -> bool {
    finding.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| !word.is_empty() && !ATTESTATION.contains(word))
        .collect::<std::collections::BTreeSet<_>>().len() >= 3
}

/// The finding after the quote in `"<quote>": <finding>`. The quote may itself
/// hold `":`, as JSON does, so it ends wherever it holds in its source.
fn quoting(line: &str, holds: impl Fn(&str) -> bool) -> Option<&str> {
    let (_, rest) = line.split_once('"')?;
    rest.match_indices("\":").find(|(end, _)| holds(&rest[..*end])).map(|(end, _)| &rest[end + 2..])
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cites(quote: &str, source: &str) -> bool {
    let (quote, source) = (words(quote), words(source));
    !quote.is_empty() && (quote.chars().count() >= MIN_QUOTE && source.contains(&quote) || quote == source)
}
