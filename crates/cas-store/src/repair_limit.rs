//! The limit on failed review rounds. Three since the last approval stop a
//! task: its next repair or review starts only on the operator's own message
//! about that task. The count comes from recorded verdicts and returns, so no
//! wording, session or assignee changes it.

use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, StoreError};

pub const MAX_FAILED_ROUNDS: usize = 3;

/// A task at the limit. `operator` is the message that allows its next round.
#[derive(Debug, Clone)]
pub struct RepairLimit {
    pub rejection_id: Option<String>,
    pub count: u64,
    pub failed_at: DateTime<Utc>,
    pub operator: Option<i64>,
}

/// The task's limit once it is reached. `failing` adds a failed review nobody
/// has recorded yet, and `reason` may cite the operator like a decision note.
pub fn repair_limit(cas_dir: &Path, task_id: &str, failing: bool, reason: &str) -> Result<Option<RepairLimit>> {
    let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
    let conn = crate::shared_db::lock_connection(&conn)?;
    repair_limit_with_conn(&conn, task_id, failing, reason)
}

/// Refuse the write that would start another round of a stopped task.
pub(crate) fn admit_round_with_conn(conn: &Connection, task_id: &str, reason: &str) -> Result<()> {
    match repair_limit_with_conn(conn, task_id, false, reason)? {
        Some(RepairLimit { rejection_id, count, operator: None, .. }) =>
            Err(StoreError::RepeatReviewRequired { task_id: task_id.to_owned(), rejection_id, count }),
        _ => Ok(()),
    }
}

fn repair_limit_with_conn(conn: &Connection, task_id: &str, failing: bool, reason: &str) -> Result<Option<RepairLimit>> {
    let mut verdicts: Vec<(String, String, DateTime<Utc>)> = Vec::new();
    if conn.table_exists(None, "verifications")? {
        let mut query = conn.prepare_cached(
            "SELECT id, status, created_at FROM verifications WHERE task_id = ?1 AND status IN ('approved', 'rejected')")?;
        for row in query.query_map([task_id], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?)))? {
            let (id, status, at) = row?;
            verdicts.push((id, status, time(&at)?));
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
    let approved = verdicts.iter().filter(|(_, status, _)| status == "approved").map(|(.., at)| *at).max();
    let rejected = || verdicts.iter().filter(|(_, status, at)| status == "rejected" && Some(*at) > approved);
    // A refused return and the verdict later recorded for it are one round. No
    // new version is taken up until a ruling or a return, so neither lies between.
    let moved_on = |event: &serde_json::Value| (event["supervisor_return"].is_object() && event["supervisor_return"]["held"] != true)
        || [&event["supervisor_decision"], &event["owner_decision"]].iter().any(|note| note.as_str().is_some_and(|note|
            note.lines().any(|line| line.trim().to_ascii_lowercase().starts_with("approach:"))));
    let recorded = |held: DateTime<Utc>| rejected().any(|(.., verdict)| *verdict > held
        && !events.iter().any(|(at, event)| *at > held && at < verdict && moved_on(event)));
    let failures: Vec<_> = rejected().map(|(.., at)| *at)
        .chain(events.iter().filter(|(at, event)| event["supervisor_return"]["rejection"] == true && Some(*at) > approved
            && !(event["supervisor_return"]["held"] == true && recorded(*at))).map(|(at, _)| *at))
        .collect();
    let count = failures.len() + usize::from(failing);
    if count < MAX_FAILED_ROUNDS { return Ok(None); }
    let newest = failures.iter().max().copied();
    let returns = || events.iter().filter(|(_, event)| event["supervisor_return"].is_object() && event["supervisor_return"]["held"] != true);
    // The return that used the operator's message started the round it allows.
    let started = returns().filter(|(at, _)| !failing && Some(*at) >= newest)
        .find_map(|(_, event)| event["supervisor_return"]["operator"].as_i64());
    let mut since = newest;
    if failing {
        // An unrecorded failure is newer than the version it judged.
        since = since.max(returns().map(|(at, _)| *at).max());
        if let Some(at) = conn.query_row(
            "SELECT requested_at FROM verification_dispatches WHERE task_id = ?1 ORDER BY requested_at DESC LIMIT 1",
            [task_id], |row| row.get::<_, String>(0)).optional()? { since = since.max(Some(time(&at)?)); }
    }
    let decisions = events.iter().filter(|(at, _)| Some(*at) > since)
        .flat_map(|(_, event)| [&event["supervisor_decision"], &event["owner_decision"]]).filter_map(|note| note.as_str());
    let mut operator = started;
    for id in decisions.chain([reason]).flat_map(cited_messages) {
        if operator.is_none() && operator_allows(conn, id, task_id, since)? { operator = Some(id); }
    }
    Ok(Some(RepairLimit {
        rejection_id: rejected().max_by_key(|(.., at)| *at).map(|(id, ..)| id.clone()),
        count: count as u64, failed_at: newest.unwrap_or_else(Utc::now), operator,
    }))
}

/// The messages a ruling cites: a line `approach: <ruling> operator #<message id>`.
fn cited_messages(text: &str) -> Vec<i64> {
    text.lines().filter_map(|line| {
        let line = line.trim().to_ascii_lowercase();
        let (_, id) = line.strip_prefix("approach:")?.rsplit_once("operator #")?;
        id.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    }).collect()
}

/// Whether message `id` is the operator's own, sent through Commander from a
/// paired device after `since`, and names this task or answers a message that does.
fn operator_allows(conn: &Connection, id: i64, task_id: &str, since: Option<DateTime<Utc>>) -> Result<bool> {
    if !conn.table_exists(None, "prompt_queue")? { return Ok(false); }
    let row: Option<(String, String, Option<String>)> = conn.query_row(
        "SELECT q.created_at, q.prompt, (SELECT asked.prompt FROM prompt_queue asked WHERE asked.id =
                CASE WHEN json_valid(q.attribution_json) THEN json_extract(q.attribution_json, '$.in_reply_to') END)
         FROM prompt_queue q WHERE q.id = ?1 AND q.source LIKE 'commander:%' AND q.operator_verified = 1
           AND q.origin_kind = 'paired_device' AND q.operator_device_id <> '' AND q.origin_agent_id = q.operator_device_id",
        params![id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let Some((at, words, asked)) = row else { return Ok(false) };
    let names = |text: &str| text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|word| word.eq_ignore_ascii_case(task_id));
    Ok(Some(time(&at)?) > since && (names(&words) || asked.as_deref().is_some_and(names)))
}

fn time(text: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).map(|at| at.with_timezone(&Utc))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").map(|at| at.and_utc()))
        .map_err(|error| StoreError::Parse(format!("invalid review history timestamp {text}: {error}")))
}
