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
pub(super) fn candidate(root: &Path, task: &Task) -> anyhow::Result<Option<String>> {
    Ok(match &task.deliverables.factory_branch_anchor {
        Some(head) => Some(head.clone()),
        None => super::rejected_heads(root, &task.id)?.into_iter().filter_map(|(_, head)| head).next_back(),
    })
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
        let (_, quote, finding) = quoted(cited(source));
        check(source, finding, (!cites(quote, &text)).then(|| "quote its own words".into()));
    }

    let (version, quote, finding) = quoted(cited("diff"));
    let (commit, path) = version.trim().split_once(' ').unwrap_or_default();
    check("diff", finding, match candidate(root, task)? {
        None => Some("this task has no recorded candidate".into()),
        Some(head) if commit.len() < 7 || !head.starts_with(commit) => Some(format!("cite the rejected candidate {head}")),
        Some(head) => match delivery(root, task, &head) {
            None => Some(format!("Git can't read the delivery at {head}")),
            Some(delivery) => (!delivery.changed_lines(path.trim()).is_some_and(|lines| cites(quote, &lines)))
                .then(|| "quote a line this candidate changes, with its path".into()),
        },
    });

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
    let head = candidate(root, task)?;
    let earlier = super::rejected_heads(root, &task.id)?.into_iter()
        .filter(|(_, rejected)| rejected.is_some() && *rejected != head).map(|(at, _)| at).max();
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

/// `<before> "<quote>": <finding>`.
fn quoted(line: &str) -> (&str, &str, &str) {
    line.split_once('"').and_then(|(before, rest)| {
        let (quote, finding) = rest.split_once("\":")?;
        Some((before, quote, finding))
    }).unwrap_or_default()
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cites(quote: &str, source: &str) -> bool {
    let (quote, source) = (words(quote), words(source));
    !quote.is_empty() && (quote.chars().count() >= MIN_QUOTE && source.contains(&quote) || quote == source)
}
