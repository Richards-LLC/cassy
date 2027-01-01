//! The limit on failed review rounds. Three since the last approval stop a
//! task: its next repair or review starts only on the operator's own message
//! about that task. The count comes from recorded verdicts and returns, so no
//! wording, session or assignee changes it.

use std::path::Path;

use chrono::{DateTime, Utc};
use cas_types::Verification;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Result, StoreError};

const MAX_FAILED_ROUNDS: usize = 3;

/// Opens the line of a rejection's summary that says the idea itself fails.
pub const APPROACH_FAILED: &str = "Approach doesn't stand: ";

/// Whether the newest of these rejections rules out keeping the approach: its
/// review says the idea fails, or a blocking finding came back word for word.
/// Any other rejection is a new finding.
pub fn approach_failed(rejected: &[Verification]) -> bool {
    let Some(newest) = rejected.iter().max_by_key(|verdict| verdict.created_at) else { return false };
    let blocking = |verdict: &Verification| verdict.issues.iter().filter(|issue| verdict.is_blocking_issue(issue))
        .map(|issue| (issue.file.clone(), issue.category.clone(), issue.problem.trim().to_owned())).collect::<Vec<_>>();
    let found = blocking(newest);
    newest.summary.lines().any(|line| line.starts_with(APPROACH_FAILED))
        || rejected.iter().filter(|verdict| verdict.id != newest.id).flat_map(blocking).any(|earlier| found.contains(&earlier))
}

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
    let mut verdicts: Vec<(String, String, DateTime<Utc>, Option<String>)> = Vec::new();
    if conn.table_exists(None, "verifications")? {
        let mut query = conn.prepare_cached(
            "SELECT v.id, v.status, v.created_at, d.repository_proof FROM verifications v
             LEFT JOIN verification_dispatches d ON d.id = v.dispatch_id
             WHERE v.task_id = ?1 AND v.status IN ('approved', 'rejected')")?;
        for row in query.query_map([task_id], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?)))? {
            let (id, status, at, proof) = row?;
            verdicts.push((id, status, time(&at)?, proof));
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
    let approved = verdicts.iter().filter(|(_, status, ..)| status == "approved").map(|(_, _, at, _)| *at).max();
    let rejected = || verdicts.iter().filter(|(_, status, at, _)| status == "rejected" && Some(*at) > approved);
    let failed: Vec<_> = events.iter().filter(|(at, event)| event["supervisor_return"]["rejection"] == true && Some(*at) > approved).collect();
    let returns = || events.iter().filter(|(_, event)| event["supervisor_return"].is_object() && event["supervisor_return"]["held"] != true);
    let ruled = |event: &serde_json::Value| [&event["supervisor_decision"], &event["owner_decision"]].iter().any(|note| note.as_str()
        .is_some_and(|note| note.lines().any(|line| line.trim().to_ascii_lowercase().starts_with("approach:"))));
    // A refused return and the verdict later recorded for that version are one
    // round, at the time of the return. No new version is taken up before a
    // ruling, so only after one does the verdict have to name the same head.
    let recounts = |at: DateTime<Utc>, proof: Option<&str>| failed.iter().any(|(held, event)| {
        let event = &event["supervisor_return"];
        event["held"] == true && *held < at && !returns().any(|(returned, _)| returned > held && *returned < at)
            && (event["head"].as_str().is_some_and(|head| proof.is_some_and(|proof| proof.contains(head)))
                || !events.iter().any(|(noted, note)| noted > held && *noted < at && ruled(note)))
    });
    let failures: Vec<_> = failed.iter().map(|(at, _)| *at)
        .chain(rejected().filter(|(_, _, at, proof)| !recounts(*at, proof.as_deref())).map(|(_, _, at, _)| *at)).collect();
    let count = failures.len() + usize::from(failing);
    if count < MAX_FAILED_ROUNDS { return Ok(None); }
    let newest = failures.iter().max().copied();
    // A failure nobody has recorded always stops first: no answer can be older than its question.
    let mut operator = None;
    if !failing {
        // The return that used the operator's message started the round it allows.
        operator = returns().filter(|(at, _)| Some(*at) >= newest)
            .find_map(|(_, event)| event["supervisor_return"]["operator"].as_i64());
        let decisions = events.iter().filter(|(at, _)| Some(*at) > newest)
            .flat_map(|(_, event)| [&event["supervisor_decision"], &event["owner_decision"]]).filter_map(|note| note.as_str());
        let keep_refused = || -> Result<bool> {
            let judged = rejected().map(|(id, ..)| crate::verification_store::get_verification_with_conn(conn, id))
                .filter_map(Result::transpose).collect::<Result<Vec<_>>>()?;
            Ok(judged.iter().any(|verdict| Some(verdict.created_at) >= newest) && approach_failed(&judged))
        };
        for (id, changes) in decisions.chain([reason]).flat_map(cited_messages) {
            if operator.is_none() && (changes || !keep_refused()?) && operator_allows(conn, id, task_id, newest)? { operator = Some(id); }
        }
    }
    Ok(Some(RepairLimit {
        rejection_id: rejected().max_by_key(|(_, _, at, _)| *at).map(|(id, ..)| id.clone()),
        count: count as u64, failed_at: newest.unwrap_or_else(Utc::now), operator,
    }))
}

/// The messages a ruling cites: a line `approach: <ruling> operator #<message id>`,
/// each with whether that ruling changes the approach.
fn cited_messages(text: &str) -> Vec<(i64, bool)> {
    text.lines().filter_map(|line| {
        let line = line.trim().to_ascii_lowercase();
        let (ruling, id) = line.strip_prefix("approach:")?.rsplit_once("operator #")?;
        let word = ruling.split(|c: char| !c.is_ascii_alphabetic()).find(|word| !word.is_empty());
        Some((message_id(id)?, matches!(word, Some("simplify" | "drop"))))
    }).collect()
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

pub fn accept_rejection_with_conn(conn: &Connection, dispatch_id: &str, summary: &str) -> Result<bool> {
    let Some(verdict) = crate::get_verification_for_dispatch_with_conn(conn, dispatch_id)?.filter(|verdict| verdict.is_rejected()) else { return Ok(false) };
    let task_id = verdict.task_id.to_ascii_lowercase();
    for id in summary.lines().filter_map(|line| message_id(line.trim().strip_prefix("operator #")?)) {
        let Some((words, _)) = operator_message(conn, id, Some(verdict.created_at))? else { continue };
        let named = named_tasks(&words, &task_id);
        if says(&words, "merge it") && named.iter().all(|id| *id == task_id) {
            return Ok(conn.execute(
                "UPDATE verification_dispatches SET state='pending', resolved_at=NULL WHERE id=?1 AND state='resolved'
                   AND id=(SELECT id FROM verification_dispatches WHERE task_id=?2 ORDER BY requested_at DESC, id DESC LIMIT 1)
                   AND EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND status='awaiting_merge')",
                params![dispatch_id, verdict.task_id])? == 1);
        }
    }
    Ok(false)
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
