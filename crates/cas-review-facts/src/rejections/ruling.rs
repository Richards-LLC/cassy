//! What a supervisor read before ruling on a twice-rejected delivery: the
//! brief, the worker's transcript, the rejected diff and the task. Each
//! citation is looked up in its source, so a claim to have read it is not enough.

use std::path::Path;

use cas_observe::harness_observation::row_time;
use cas_types::Task;
use chrono::{DateTime, Utc};
use rmcp::ErrorData as McpError;
use serde_json::Value;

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
    let delivered = match candidate(root, task)? {
        Some(Candidate::Commit(head)) => delivery(root, task, &head),
        _ => None,
    };
    let asked = format!("{}\n{}\n{}\n{}", task.title, task.description, task.design, task.acceptance_criteria);
    let failed = rejection(root, task, ruling)?;
    let mut missing = Vec::new();
    let mut findings = Vec::new();

    let why = ruling.lines().rev().find_map(|line| {
        let line = line.trim();
        line.get(..9).filter(|start| start.eq_ignore_ascii_case("approach:"))?;
        line[9..].trim_start().split_once(' ').map(|(_, why)| why)
    }).unwrap_or_default();
    match naming(why, |quote| cites(quote, &failed)) {
        None => missing.push("approach: quote what the newest rejection found, then say what corrects it".into()),
        Some(correction) => {
            let names_change = match &delivered {
                Some(delivery) => correction.split_whitespace().any(|word| delivery.paths.iter()
                    .any(|path| path == word.trim_matches(['(', ')', ',', ';', ':', '`', '"']).trim_end_matches('.'))),
                None => quotes(&correction).any(|quote| cites(quote, &asked)),
            };
            if !names_change { missing.push(format!("approach: name the {} the correction changes", if delivered.is_some() { "delivered path" } else { "task words, in quotes," })); }
        }
    }

    let mut check = |source: &str, cited: Result<(&str, &str), String>, details: &dyn Fn(&str) -> bool, more: bool| {
        let (citation, finding) = match cited { Ok(cited) => cited, Err(problem) => { missing.push(format!("{source}: {problem}")); return; } };
        let found = if more { naming(finding, |quote| details(quote) && !overlaps(quote, citation)) } else { Some(words(finding)).filter(|text| !text.is_empty()) };
        match found {
            Some(found) if !findings.contains(&found) => findings.push(found),
            _ => missing.push(format!("{source}: in the finding, quote a further detail of this source and say what it shows")),
        }
    };

    let written = |text: String| if text.trim().is_empty() { task.title.clone() } else { text };
    for (source, text) in [
        ("brief", written(format!("{}\n{}", task.description, task.design))),
        ("task", written(task.acceptance_criteria.clone())),
    ] {
        let cited = quoting(cited(source), |quote| cites(quote, &text)).ok_or_else(|| "quote its own words".to_owned());
        let more = cited.as_ref().is_ok_and(|(citation, _)| has_more(&text, citation));
        check(source, cited, &|quote| cites(quote, &text), more);
    }

    let line = cited("diff");
    let (version, path) = line.split('"').next().unwrap_or_default().trim().split_once(' ')
        .unwrap_or((line.split(' ').next().unwrap_or_default(), ""));
    let mut changed = String::new();
    // A whole changed line is enough, however short it is.
    let in_change = |quote: &str, changed: &str| cites(quote, changed) || changed.lines().any(|line| !quote.trim().is_empty() && words(line) == words(quote));
    let cited_diff = match candidate(root, task)? {
        None => Err("this task has no recorded candidate".into()),
        Some(Candidate::Commit(head)) if version.len() < 7 || !head.starts_with(version) => Err(format!("cite the rejected candidate {head}")),
        Some(Candidate::Commit(head)) => match &delivered {
            None => Err(format!("Git can't read the delivery at {head}")),
            Some(delivery) => {
                changed = delivery.changed_lines(path.trim()).unwrap_or_default();
                quoting(line, |quote| in_change(quote, &changed)).ok_or_else(|| "quote a line this candidate changes, with its path".into())
            }
        },
        Some(Candidate::Record { id, .. }) if version != id => Err(format!("nothing changed in Git; cite the rejected record {id}")),
        Some(Candidate::Record { text, .. }) => {
            changed = text;
            quoting(line, |quote| cites(quote, &changed)).ok_or_else(|| "quote that record's own words".into())
        }
    };
    let more = cited_diff.as_ref().is_ok_and(|(citation, _)| has_more(&changed, citation));
    check("diff", cited_diff, &|quote| in_change(quote, &changed), more);

    let (at, finding) = cited("transcript").split_once(": ").unwrap_or_default();
    let records = worker_records(root, task, at.trim())?;
    let public = format!("{asked}\n{changed}");
    let paths = delivered.as_ref().map(|delivery| delivery.paths.as_slice()).unwrap_or_default();
    let shared = |quote: &str| (paths.iter().any(|path| path == quote) || cites(quote, &public))
        && records.as_ref().is_ok_and(|records| records.iter().any(|record| holds(record, &words(quote))));
    match &records {
        Ok(_) if naming(finding, shared).is_none() => missing.push("transcript: in the finding, quote a path or words this record shares with the delivery or the task, and say what the worker did; keep its other words private".into()),
        _ => check("transcript", records.as_ref().map(|_| ("", finding)).map_err(Clone::clone), &shared, true),
    }
    Ok(missing)
}

/// What the newest failed round found. A round nobody recorded yet is described
/// by the ruling itself, in the lines that cite nothing.
fn rejection(root: &Path, task: &Task, ruling: &str) -> anyhow::Result<String> {
    let described = |text: &str| text.lines().filter(|line| {
        let line = line.trim();
        !line.get(..9).is_some_and(|start| start.eq_ignore_ascii_case("approach:"))
            && !["brief ", "task ", "diff ", "transcript "].iter().any(|source| line.starts_with(source))
    }).collect::<Vec<_>>().join("\n");
    if super::unrecorded_failure(root, task, "review")? { return Ok(described(ruling)); }
    let verdicts = super::rejected_verdicts(root, &task.id)?.into_iter().map(|verdict| (verdict.created_at,
        std::iter::once(verdict.summary).chain(verdict.issues.into_iter().map(|issue| issue.problem)).collect::<Vec<_>>().join("\n")));
    let returns = super::supervisor_returns(root, &task.id)?.into_iter().filter(|(_, returned)| returned["rejection"] == true)
        .map(|(at, returned)| (at, described(returned["reason"].as_str().unwrap_or_default())));
    Ok(verdicts.chain(returns).max_by_key(|(at, _)| *at).map(|(_, text)| text).unwrap_or_default())
}

/// What `text` says beside a quote that holds in its source.
fn naming(text: &str, holds: impl Fn(&str) -> bool) -> Option<String> {
    let quote = quotes(text).find(|quote| holds(quote))?;
    let rest = words(&text.replacen(&format!("\"{quote}\""), " ", 1));
    rest.contains(char::is_alphanumeric).then_some(rest)
}

fn overlaps(quote: &str, citation: &str) -> bool {
    let (quote, citation) = (words(quote), words(citation));
    !citation.is_empty() && (citation.contains(&quote) || quote.contains(&citation))
}

/// Whether a source says anything beyond what was cited from it.
fn has_more(source: &str, citation: &str) -> bool {
    let (source, citation) = (words(source), words(citation));
    source.split(citation.as_str()).any(|rest| rest.trim().chars().count() >= MIN_QUOTE)
}

pub(super) fn delivery(root: &Path, task: &Task, head: &str) -> Option<cas_workflow::delivery_identity::DeliveryIdentity> {
    let (repo, target) = cas_workflow::factory_delivery_wake::task_context(root, &task.id).ok()?;
    let start = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    cas_workflow::delivery_identity::DeliveryIdentity::measure(&repo, head, &target, start)
}

/// The worker's own records stamped `cited`, read in place, or why there are
/// none that cover the rejected version.
fn worker_records(root: &Path, task: &Task, cited: &str) -> anyhow::Result<Result<Vec<Value>, String>> {
    if cited.is_empty() { return Ok(Err("cite the timestamp of one of the worker's records".into())); }
    let Some(assignee) = task.assignee.as_deref() else { return Ok(Err("this task names no worker".into())) };
    let previous = previous_round(root, task)?;
    let literal: String = cited.chars().flat_map(|c| (!c.is_alphanumeric()).then_some('\\').into_iter().chain([c])).collect();
    let query = transcript::Query { session: "current".into(), context: 0, pattern: format!("\"({})\":\"?{literal}[\",}}]", STAMPS.join("|")) };
    let mut problem = format!("{assignee}'s transcript is unavailable");
    for worker in crate::store::open_agent_store(root)?.list(None)?.iter().filter(|agent| agent.id == assignee || agent.name == assignee) {
        let Ok((_, text, _)) = transcript::excerpt(&MailboxHooks::APPLICATION, root, worker, &query) else { continue };
        let dated: Vec<_> = text.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|record| STAMPS.iter().any(|field| record[field].as_str() == Some(cited) || record[field].is_i64() && record[field].to_string() == cited))
            .filter_map(|record| Some((row_time(&record)?, record))).collect();
        if dated.is_empty() { problem = format!("{assignee}'s recent transcript has no record at that time"); continue; }
        let current: Vec<_> = dated.into_iter().filter(|(at, _)| Some(*at) > previous).map(|(_, record)| record).collect();
        if !current.is_empty() { return Ok(Ok(current)); }
        problem = "that record is older than the previous rejection".into();
    }
    Ok(Err(problem))
}

/// Where a harness stamps a record with its own time.
const STAMPS: [&str; 4] = ["timestamp", "timestamp_us", "created_at", "ts"];

fn holds(record: &Value, quote: &str) -> bool {
    match record {
        Value::String(text) => words(text).contains(quote),
        Value::Array(items) => items.iter().any(|item| holds(item, quote)),
        Value::Object(fields) => fields.values().any(|field| holds(field, quote)),
        _ => false,
    }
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

/// Every stretch of `text` between two quotation marks; a quote may hold more.
fn quotes(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('"').flat_map(move |(start, _)| text[start + 1..].match_indices('"').map(move |(end, _)| &text[start + 1..][..end]))
}

/// The quote and the finding in `"<quote>": <finding>`. The quote may itself
/// hold `":`, as JSON does, so it ends wherever it holds in its source.
fn quoting(line: &str, holds: impl Fn(&str) -> bool) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once('"')?;
    rest.match_indices("\":").find(|(end, _)| holds(&rest[..*end])).map(|(end, _)| (&rest[..end], &rest[end + 2..]))
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cites(quote: &str, source: &str) -> bool {
    let (quote, source) = (words(quote), words(source));
    !quote.is_empty() && (quote.chars().count() >= MIN_QUOTE && source.contains(&quote) || quote == source)
}
