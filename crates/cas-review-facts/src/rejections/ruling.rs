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
        } else if finding.split(' ').count() < 3 || findings.contains(&finding) {
            missing.push(format!("{source}: say what you found there"));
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
    let earlier = match candidate(root, task)? {
        Some(Candidate::Record { id, dispatch, .. }) => super::rejected_verdicts(root, &task.id)?.into_iter()
            .filter(|verdict| verdict.id != id && verdict.dispatch_id != dispatch).map(|verdict| verdict.created_at).max(),
        commit => super::rejected_heads(root, &task.id)?.into_iter()
            .filter(|(_, rejected)| rejected.as_deref().is_some_and(|head| commit.as_ref().is_none_or(|commit| commit.id() != head)))
            .map(|(at, _)| at).max(),
    };
    if Some(at) <= earlier { return Ok(Some("that record is older than the previous rejection".into())); }
    let Some(assignee) = task.assignee.as_deref() else { return Ok(Some("this task names no worker".into())) };
    let query = transcript::Query {
        session: "current".into(), context: 0,
        pattern: format!("[:\"]{}[\",}}]", cited.replace('.', "\\.").replace('+', "\\+")),
    };
    let mut problem = format!("{assignee}'s transcript is unavailable");
    for worker in crate::store::open_agent_store(root)?.list(None)?.iter().filter(|agent| agent.id == assignee || agent.name == assignee) {
        match transcript::excerpt(&MailboxHooks::APPLICATION, root, worker, &query) {
            Ok((_, record, _)) if !record.is_empty() => return Ok(None),
            Ok(_) => problem = format!("{assignee}'s recent transcript has no record at that time"),
            Err(_) => {}
        }
    }
    Ok(Some(problem))
}

/// Harnesses stamp records in RFC 3339, or in Unix seconds or milliseconds.
fn record_time(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) { return Some(at.with_timezone(&Utc)); }
    let number = text.parse::<i64>().ok()?;
    match text.len() {
        10 => DateTime::from_timestamp(number, 0),
        13 => DateTime::from_timestamp_millis(number),
        _ => None,
    }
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
