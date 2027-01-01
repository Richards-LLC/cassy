//! The limit on failed review rounds. Three since the last approval stop a
//! task: its next repair or review starts only on the operator's own message
//! about that task. The count comes from recorded verdicts and returns, so no
//! wording, session or assignee changes it.

use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, StoreError};

const MAX_FAILED_ROUNDS: usize = 3;

/// A task at the limit. `operator` is the message that allows its next round.
#[derive(Debug, Clone)]
pub struct RepairLimit {
    pub rejection_id: Option<String>,
    pub count: u64,
    pub failed_at: DateTime<Utc>,
    pub operator: Option<i64>,
    pub repeated_blocker: bool,
    pub negative_approach: bool,
}

/// The task's limit once it is reached. `failing` adds a failed review nobody
/// has recorded yet, and `reason` may cite the operator like a decision note.
pub fn repair_limit(cas_dir: &Path, task_id: &str, failing: bool, reason: &str) -> Result<Option<RepairLimit>> {
    Ok(RepairLimit::review_rounds(cas_dir, task_id, failing, reason)?.filter(RepairLimit::requires_operator))
}

impl RepairLimit {
    /// Both holds use the same count, including returns later covered by a verdict.
    pub fn review_rounds(cas_dir: &Path, task_id: &str, failing: bool, reason: &str) -> Result<Option<Self>> {
        let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
        let conn = crate::shared_db::lock_connection(&conn)?;
        repair_limit_with_conn(&conn, task_id, failing, reason)
    }

    pub fn requires_operator(&self) -> bool {
        self.count >= MAX_FAILED_ROUNDS as u64
    }
}

/// Refuse the write that would start another round of a stopped task.
pub(crate) fn admit_round_with_conn(conn: &Connection, task_id: &str, reason: &str) -> Result<()> {
    match repair_limit_with_conn(conn, task_id, false, reason)?.filter(RepairLimit::requires_operator) {
        Some(RepairLimit { rejection_id, count, operator: None, .. }) =>
            Err(StoreError::RepeatReviewRequired { task_id: task_id.to_owned(), rejection_id, count }),
        _ => Ok(()),
    }
}

fn repair_limit_with_conn(conn: &Connection, task_id: &str, failing: bool, reason: &str) -> Result<Option<RepairLimit>> {
    let mut verdicts = Vec::new();
    if conn.table_exists(None, "verifications")? {
        let mut query = conn.prepare_cached(
            "SELECT v.id, v.status, v.created_at, d.repository_proof, v.status_detail FROM verifications v
             LEFT JOIN verification_dispatches d ON d.id = v.dispatch_id
             WHERE v.task_id = ?1 AND v.status IN ('approved', 'rejected')")?;
        for row in query.query_map([task_id], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?,
        )))? {
            let (id, status, at, proof, detail) = row?;
            verdicts.push((id, status, time(&at)?, proof, cas_types::Verification::rejection_from_detail(detail.as_deref())));
        }
    }
    let mut events: Vec<(DateTime<Utc>, serde_json::Value)> = Vec::new();
    if conn.table_exists(None, "events")? {
        let mut query = conn.prepare_cached(
            "SELECT created_at, metadata FROM events WHERE entity_type = 'task' AND entity_id = ?1
             AND event_type = 'task_note_added' AND metadata IS NOT NULL")?;
        for row in query.query_map([task_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
            let (at, metadata) = row?;
            if let Ok(metadata) = serde_json::from_str(&metadata) { events.push((time(&at)?, metadata)); }
        }
    }
    let approved = verdicts.iter().filter(|(_, status, ..)| status == "approved").map(|(_, _, at, ..)| *at).max();
    let rejected = || verdicts.iter().filter(|(_, status, at, ..)| status == "rejected" && Some(*at) > approved);
    let failed: Vec<_> = events.iter().filter(|(at, event)| event["supervisor_return"]["rejection"] == true && Some(*at) > approved).collect();
    let returns = || events.iter().filter(|(_, event)| event["supervisor_return"].is_object() && event["supervisor_return"]["held"] != true);
    // Pair a held outside review with its first verdict. A decision note can
    // be refused. Only a completed return or a different delivery separates them.
    let mut covered = std::collections::HashSet::new();
    for (held, event) in &failed {
        let review = &event["supervisor_return"];
        if review["held"] != true { continue; }
        let Some((id, _, at, proof, _)) = rejected().filter(|(_, _, at, ..)| at > held)
            .min_by_key(|(_, _, at, ..)| *at) else { continue };
        if returns().any(|(returned, _)| returned > held && returned < at) { continue; }
        if let (Some(head), Some(proof)) = (review["head"].as_str(), proof)
            && !proof.contains(head) { continue; }
        covered.insert(id);
    }
    let failures: Vec<_> = failed.iter().map(|(at, _)| *at)
        .chain(rejected().filter(|(id, ..)| !covered.contains(id)).map(|(_, _, at, ..)| *at)).collect();
    let count = failures.len() + usize::from(failing);
    if count < 2 { return Ok(None); }
    let newest = failures.iter().max().copied();
    let negative_approach = rejected().any(|(.., facts)| facts.stands == Some(false));
    let mut seen = std::collections::HashMap::new();
    let repeated_blocker = rejected().any(|(id, .., facts)| facts.blockers.iter().flatten()
        .any(|key| seen.insert(key, id).is_some_and(|previous| previous != id)));

    // A failure nobody has recorded always stops first: no answer can be older than its question.
    let mut operator = None;
    if count >= MAX_FAILED_ROUNDS && !failing {
        // The return that used the operator's message started the round it allows.
        operator = returns().filter(|(at, _)| Some(*at) >= newest)
            .find_map(|(_, event)| event["supervisor_return"]["operator"].as_i64());
        let decision = events.iter().filter(|(at, _)| Some(*at) > newest)
            .filter_map(|(at, event)| {
                let note = event["supervisor_decision"].as_str().or(event["owner_decision"].as_str())?;
                Some((*at, ruling_line(note)?))
            }).max_by_key(|(at, _)| *at);
        if operator.is_none()
            && let Some(line) = ruling_line(reason).or_else(|| decision.map(|(_, line)| line))
            && let Some((ruling, message)) = line.rsplit_once("operator #")
            && (ruling.starts_with("simplify ") || ruling.starts_with("keep ") && !negative_approach && !repeated_blocker)
            && let Some(id) = message_id(message)
            && operator_allows(conn, id, task_id, newest)?
        { operator = Some(id); }
    }
    Ok(Some(RepairLimit {
        rejection_id: rejected().max_by_key(|(_, _, at, ..)| *at).map(|(id, ..)| id.clone()),
        count: count as u64, failed_at: newest.unwrap_or_else(Utc::now), operator, repeated_blocker, negative_approach,
    }))
}

fn ruling_line(text: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let line = line.trim().to_ascii_lowercase();
        let ruling = line.strip_prefix("approach:")?.trim_start();
        matches!(ruling.split_whitespace().next()?, "keep" | "simplify" | "drop").then(|| ruling.to_owned())
    })
}

fn message_id(text: &str) -> Option<i64> {
    text.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Whether message `id` is the operator's own, sent through Commander from a
/// paired device after `since`, and says "one more round" about this task: it
/// names the task, or answers a message that names this task and no other.
fn operator_allows(conn: &Connection, id: i64, task_id: &str, since: Option<DateTime<Utc>>) -> Result<bool> {
    let Some((words, asked)) = operator_message(conn, id, since)? else { return Ok(false) };
    let task_id = task_id.to_ascii_lowercase();
    let only = |text: &str| { let named = named_tasks(text, &task_id); named.len() == 1 && named.contains(&task_id) };
    let named = named_tasks(&words, &task_id);
    Ok(says(&words, "one more round")
        && (named.contains(&task_id) || named.is_empty() && asked.as_deref().is_some_and(only)))
}

pub const ACCEPT_WARNINGS: &str = "accept warnings:";

pub fn accept_rejection_with_conn(conn: &Connection, dispatch_id: &str, summary: &str) -> Result<bool> {
    let Some(verdict) = crate::get_verification_for_dispatch_with_conn(conn, dispatch_id)?.filter(|verdict| verdict.is_rejected()) else { return Ok(false) };
    let task_id = verdict.task_id.to_ascii_lowercase();
    let mut accepted = verdict.rejects_on_warnings_only() && summary.lines()
        .any(|line| line.trim().strip_prefix(ACCEPT_WARNINGS).is_some_and(|reason| !reason.trim().is_empty()));
    for id in summary.lines().filter_map(|line| message_id(line.trim().strip_prefix("operator #")?)) {
        if accepted { break; }
        let Some((words, _)) = operator_message(conn, id, Some(verdict.created_at))? else { continue };
        accepted = says(&words, "merge it") && named_tasks(&words, &task_id).iter().all(|id| *id == task_id);
    }
    Ok(accepted && conn.execute(
        "UPDATE verification_dispatches SET state='pending', resolved_at=NULL WHERE id=?1 AND state='resolved'
           AND id=(SELECT id FROM verification_dispatches WHERE task_id=?2 ORDER BY requested_at DESC, id DESC LIMIT 1)
           AND EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND status='awaiting_merge')",
        params![dispatch_id, verdict.task_id])? == 1)
}

fn operator_message(conn: &Connection, id: i64, since: Option<DateTime<Utc>>) -> Result<Option<(String, Option<String>)>> {
    if !conn.table_exists(None, "prompt_queue")? { return Ok(None); }
    let row: Option<(String, String, Option<String>)> = conn.query_row(
        "SELECT q.created_at, COALESCE(json_extract(q.reply, '$.reply_text'), q.prompt),
                (SELECT asked.prompt FROM prompt_queue asked WHERE asked.id = json_extract(q.reply, '$.in_reply_to'))
         FROM (SELECT *, CASE WHEN json_valid(attribution_json) THEN attribution_json END AS reply FROM prompt_queue) q
         WHERE q.id = ?1 AND q.source LIKE 'commander:%' AND q.operator_verified = 1
           AND q.origin_kind = 'paired_device' AND q.operator_device_id <> '' AND q.origin_agent_id = q.operator_device_id",
        params![id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let Some((at, words, asked)) = row else { return Ok(None) };
    Ok((Some(time(&at)?) > since).then(|| (words.to_ascii_lowercase(), asked)))
}

fn says(words: &str, phrase: &str) -> bool {
    words.replace('’', "'").lines().any(|line| {
        let line = line.trim_start();
        line.strip_prefix("yes").unwrap_or(line).trim_start_matches([' ', ',', '.', ':', '!']).strip_prefix(phrase)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric()) && !rest.contains("n't")
                && !rest.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| matches!(word, "no" | "not" | "never")))
    })
}

fn named_tasks(text: &str, task_id: &str) -> std::collections::BTreeSet<String> {
    text.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|word| word.eq_ignore_ascii_case(task_id) || word.strip_prefix("cas-").is_some_and(|id|
            id.chars().any(|c| c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_alphanumeric())))
        .map(str::to_owned).collect()
}

fn time(text: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).map(|at| at.with_timezone(&Utc))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").map(|at| at.and_utc()))
        .map_err(|error| StoreError::Parse(format!("invalid review history timestamp {text}: {error}")))
}
