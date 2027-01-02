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
    /// One entry per recorded failed round, oldest first.
    pub rejected_heads: Vec<(DateTime<Utc>, Option<String>)>,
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
        Ok(Self::read(cas_dir, task_id, failing, reason)?.filter(|rounds| rounds.count >= 2))
    }

    pub fn rejected_heads(cas_dir: &Path, task_id: &str) -> Result<Vec<(DateTime<Utc>, Option<String>)>> {
        Ok(Self::read(cas_dir, task_id, false, "")?.map(|rounds| rounds.rejected_heads).unwrap_or_default())
    }

    /// The head under review in the task's latest dispatch, as its verdict will record it.
    pub fn dispatched_head(cas_dir: &Path, task_id: &str) -> Result<Option<String>> {
        let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
        let conn = crate::shared_db::lock_connection(&conn)?;
        if !conn.table_exists(None, "verification_dispatches")? { return Ok(None); }
        let latest: Option<(String, Option<String>)> = conn.query_row(
            "SELECT id, repository_proof FROM verification_dispatches WHERE task_id = ?1
             ORDER BY requested_at DESC, id DESC LIMIT 1", [task_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        Ok(latest.and_then(|(id, proof)| reviewed_head(&conn, Some(&id), proof.as_deref())))
    }

    pub fn review_scope_path(root: &Path, dispatch: &str) -> std::path::PathBuf {
        root.join("verification-scopes").join(format!("{dispatch}.json"))
    }

    fn read(cas_dir: &Path, task_id: &str, failing: bool, reason: &str) -> Result<Option<Self>> {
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

// The store sits below the runtime config crate. Read just the project key
// from the database's own directory, including pre-TOML projects.
pub(crate) fn advisory_only(conn: &Connection) -> Result<bool> {
    let Some(root) = conn.path().and_then(|path| Path::new(path).parent()) else { return Ok(true) };
    #[derive(Default, serde::Deserialize)]
    struct Project { verification: Option<Review> }
    #[derive(Default, serde::Deserialize)]
    struct Review { advisory_only: Option<bool> }

    for name in ["config.toml", "config.yaml"] {
        let source = match std::fs::read_to_string(root.join(name)) {
            Ok(source) => source,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let config: Project = if name == "config.toml" {
            toml::from_str(&source).map_err(|e| StoreError::Parse(e.to_string()))?
        } else {
            serde_yaml::from_str(&source).map_err(|e| StoreError::Parse(e.to_string()))?
        };
        if let Some(review) = config.verification { return Ok(review.advisory_only.unwrap_or(true)); }
    }
    Ok(true)
}

// A pre-merge scope identifies the source even when the repository proof
// describes a synthetic integration commit.
fn reviewed_head(conn: &Connection, dispatch: Option<&str>, proof: Option<&str>) -> Option<String> {
    if let Some(root) = conn.path().and_then(|path| Path::new(path).parent())
        && let Some(dispatch) = dispatch
        && let Ok(bytes) = std::fs::read(RepairLimit::review_scope_path(root, dispatch))
        && let Ok(scope) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(head) = scope["head"].as_str().filter(|s| !s.is_empty())
    { return Some(head.to_owned()); }
    let proof: cas_types::RepositoryProofBoundary = serde_json::from_str(proof?).ok()?;
    proof.peer_premerge.map(|peer| peer.receipt.source_sha)
        .or_else(|| proof.anchor_commits.last().cloned())
        .or(Some(proof.head_commit)).filter(|head| !head.is_empty())
}

fn repair_limit_with_conn(conn: &Connection, task_id: &str, failing: bool, reason: &str) -> Result<Option<RepairLimit>> {
    if advisory_only(conn)? { return Ok(None); }
    let mut verdicts = Vec::new();
    if conn.table_exists(None, "verifications")? {
        let mut query = conn.prepare_cached(
            "SELECT v.id, v.status, v.created_at, d.repository_proof, v.status_detail, v.dispatch_id FROM verifications v
             LEFT JOIN verification_dispatches d ON d.id = v.dispatch_id
             WHERE v.task_id = ?1 AND v.status IN ('approved', 'rejected')")?;
        for row in query.query_map([task_id], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, Option<String>>(5)?,
        )))? {
            let (id, status, at, proof, detail, dispatch) = row?;
            let head = reviewed_head(conn, dispatch.as_deref(), proof.as_deref());
            verdicts.push((id, status, time(&at)?, head, cas_types::Verification::rejection_from_detail(detail.as_deref())));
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
    let mut failed: Vec<_> = events.iter().filter(|(at, event)| event["supervisor_return"]["rejection"] == true && Some(*at) > approved).collect();
    let returns = || events.iter().filter(|(_, event)| event["supervisor_return"].is_object() && event["supervisor_return"]["held"] != true);
    // A held outside review and its verdict are one round in either order.
    // Pair exact identities before task-only records, once per verdict.
    failed.sort_by_key(|(at, event)| (event["supervisor_return"]["head"].as_str().is_none(), *at));
    let mut unmatched: Vec<_> = rejected().map(|(_, _, at, head, _)| (*at, head.clone())).collect();
    let mut rejected_heads = Vec::new();
    for (at, event) in failed {
        let review = &event["supervisor_return"];
        let head = review["head"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        if review["held"] == true
            && let Some((index, _)) = unmatched.iter().enumerate()
                .filter(|(_, (time, candidate))| {
                    (candidate.is_none() || head.is_none() || candidate == &head)
                        && !returns().any(|(returned, _)| returned > at.min(time) && returned < at.max(time))
                })
                .min_by_key(|(_, (time, candidate))| (head.is_some() && candidate.is_none(), (*time - *at).abs()))
        {
            let (time, candidate) = unmatched.remove(index);
            rejected_heads.push((time.max(*at), head.or(candidate)));
        } else {
            rejected_heads.push((*at, head));
        }
    }
    rejected_heads.extend(unmatched);
    rejected_heads.sort_by_key(|(at, _)| *at);
    let count = rejected_heads.len() + usize::from(failing);
    if count == 0 { return Ok(None); }
    let newest = rejected_heads.last().map(|(at, _)| *at);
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
        count: count as u64, failed_at: newest.unwrap_or_else(Utc::now), rejected_heads, operator, repeated_blocker, negative_approach,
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
