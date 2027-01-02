use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use chrono::{DateTime, Utc};
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::qa_walk_progress::WorkerActivity;
use crate::types::{AgentRole, AgentStatus, Task, TaskStatus};
use cas_project::store;
use cas_runtime::harness_policy;

pub use host::{enabled, for_pane, render, reset, shown_whole, surface};

pub struct Snapshot {
    pub text: String,
    /// Ignores ages, so an unchanged state is not shown again each minute.
    pub hash: String,
    /// The asks, startable work and starts that did not happen.
    pub attention: String,
}

/// Drops words such as `5m`, `(<1m)` and `(2h)`.
fn without_ages(text: &str) -> String {
    let aged = |word: &str| {
        word.trim_matches(|c: char| !c.is_alphanumeric())
            .strip_suffix(['m', 'h', 'd'])
            .is_some_and(|age| !age.is_empty() && age.bytes().all(|byte| byte.is_ascii_digit()))
    };
    text.split_whitespace().filter(|word| !aged(word)).collect::<Vec<_>>().join(" ")
}

impl Snapshot {
    fn stamped_text(self, clock: &str) -> String {
        self.text.replacen("<cas-state>\n", &format!("<cas-state>\n[{clock}]\n"), 1)
    }
}

fn short(text: &str, cap: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(cap)
        .collect()
}

pub fn line(label: &str, rows: &[(String, String)], cap: usize) -> String {
    if rows.is_empty() {
        return format!("{label}: none");
    }
    let mut shown = Vec::new();
    for (index, (text, _)) in rows.iter().enumerate() {
        let mut candidate = shown.clone();
        candidate.push(short(text, 100));
        let tail = rows
            .get(index + 1)
            .map(|(_, handle)| format!(" · and {} more: {handle}", rows.len() - index - 1))
            .unwrap_or_default();
        let value = format!("{label}: {} · {}{tail}", rows.len(), candidate.join(" · "));
        if value.chars().count() > cap {
            break;
        }
        shown = candidate;
    }
    let tail = rows.get(shown.len()).map(|(_, handle)| {
        format!(
            "and {} more: {}",
            rows.len() - shown.len(),
            short(handle, 50)
        )
    });
    shown.extend(tail);
    format!("{label}: {} · {}", rows.len(), shown.join(" · "))
}

fn attribute<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    body.split_once('>')?
        .0
        .split_once(&format!(" {name}=\""))?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn table_exists(db: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}

fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let min = a.len().min(b.len());
    min >= 7
        && a.bytes().all(|byte| byte.is_ascii_hexdigit())
        && b.bytes().all(|byte| byte.is_ascii_hexdigit())
        && a[..min].eq_ignore_ascii_case(&b[..min])
}

fn parse_utc(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

fn task_on_branch(task: &crate::types::Task, branch: &str) -> bool {
    task.branch.as_deref() == Some(branch)
        || task.deliverables.parked_branch.as_deref() == Some(branch)
}

fn task_cycles(
    db: &Connection,
    task_id: &str,
) -> anyhow::Result<Vec<(Vec<String>, String, String, Option<String>)>> {
    let mut stmt = db.prepare(
        "SELECT anchors, created_at, updated_at, ended_at
         FROM delivery_cycles
         WHERE task_id=?1
         ORDER BY cycle ASC",
    )?;
    Ok(stmt
        .query_map([task_id], |r| {
            let raw_anchors: String = r.get(0)?;
            let anchors: Vec<String> = serde_json::from_str(&raw_anchors).unwrap_or_default();
            Ok((anchors, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn ci_superseded_by_task(
    db: &Connection,
    has_cycles: bool,
    task: &crate::types::Task,
    row: &cas_store::QueuedPrompt,
    head: &str,
) -> anyhow::Result<bool> {
    if task.is_terminal() {
        if !task.closed_at.is_some_and(|at| at > row.created_at) {
            return Ok(false);
        }
        if task
            .deliverables
            .factory_branch_anchor
            .as_deref()
            .is_some_and(|anchor| same_commit(anchor, head))
            || task
                .deliverables
                .historical_factory_branch_anchors
                .iter()
                .any(|old| same_commit(old, head))
        {
            return Ok(true);
        }
        if has_cycles {
            return Ok(task_cycles(db, &task.id)?
                .iter()
                .flat_map(|(anchors, ..)| anchors.iter())
                .any(|anchor| same_commit(anchor, head)));
        }
        return Ok(false);
    }
    let current_anchor = task
        .deliverables
        .factory_branch_anchor
        .as_deref()
        .map(str::trim)
        .filter(|anchor| !anchor.is_empty());
    if current_anchor.is_some_and(|anchor| same_commit(anchor, head)) {
        return Ok(false);
    }
    if current_anchor.is_some()
        && task
            .deliverables
            .historical_factory_branch_anchors
            .iter()
            .any(|old| same_commit(old, head))
    {
        return Ok(true);
    }
    if has_cycles {
        let cycles = task_cycles(db, &task.id)?;
        if !cycles.is_empty() {
            let latest_cycle =
                cycles
                    .iter()
                    .rev()
                    .find_map(|(anchors, created_at, updated_at, ended_at)| {
                        let latest = anchors
                            .last()
                            .map(|anchor| anchor.trim())
                            .filter(|anchor| !anchor.is_empty())?;
                        Some((
                            latest,
                            created_at.as_str(),
                            updated_at.as_str(),
                            ended_at.is_some(),
                        ))
                    });
            if let Some((latest, created_at, updated_at, ended)) = latest_cycle
                && !same_commit(latest, head)
            {
                let head_was_earlier = cycles
                    .iter()
                    .flat_map(|(anchors, ..)| anchors.iter())
                    .any(|anchor| same_commit(anchor, head));
                if head_was_earlier {
                    return Ok(true);
                }
                let anchor_at = if ended {
                    parse_utc(created_at)
                } else {
                    parse_utc(updated_at)
                };
                if anchor_at.is_some_and(|at| at > row.created_at) {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    Ok(current_anchor.is_some() && task.updated_at > row.created_at)
}

fn changes_requested(
    db: &Connection,
    has_dispatches: bool,
    has_verifications: bool,
    has_events: bool,
    task: &crate::types::Task,
) -> anyhow::Result<bool> {
    let Some(repair) = task.deliverables.premerge_repair.as_ref() else {
        return Ok(false);
    };
    if task.deliverables.delivery_cycle > repair.repair_cycle {
        return Ok(false);
    }
    let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref() else {
        return Ok(false);
    };
    if !same_commit(anchor, &repair.rejected_anchor) {
        return Ok(false);
    }
    if task
        .deliverables
        .premerge_approval
        .as_ref()
        .is_some_and(|approval| {
            approval.dispatch_id != repair.dispatch_id
                && same_commit(&approval.approved_anchor, anchor)
                && (task.deliverables.delivery_cycle == 0
                    || approval.delivery_cycle == task.deliverables.delivery_cycle)
        })
    {
        return Ok(false);
    }
    if !has_dispatches {
        return Ok(true);
    }
    let latest: Option<(String, String)> = db
        .query_row(
            "SELECT id, state FROM verification_dispatches
             WHERE task_id=?1
             ORDER BY julianday(requested_at) DESC, requested_at DESC, rowid DESC
             LIMIT 1",
            [&task.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((latest_id, latest_state)) = latest else {
        return Ok(true);
    };
    if latest_id != repair.dispatch_id {
        let supersedes = latest_state != "invalidated"
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM verification_dispatches WHERE id=?1 AND task_id=?2)",
                params![&repair.dispatch_id, &task.id],
                |row| row.get::<_, bool>(0),
            )?;
        if supersedes {
            if matches!(latest_state.as_str(), "pending" | "claimed" | "timed_out") {
                return Ok(false);
            }
            if !has_verifications {
                return Ok(false);
            }
            let verdict: Option<String> = db
                .query_row(
                    "SELECT status FROM verifications
                     WHERE dispatch_id=?1
                     ORDER BY julianday(created_at) DESC, created_at DESC, rowid DESC
                     LIMIT 1",
                    [&latest_id],
                    |row| row.get(0),
                )
                .optional()?;
            return Ok(verdict.as_deref() == Some("rejected"));
        }
    } else if has_events && cas_store::premerge_repair_amended_with_conn(db, &task.id, repair)? {
        return Ok(false);
    }
    Ok(true)
}

fn ci_resolved(
    db: &Connection,
    row: &cas_store::QueuedPrompt,
    branch: &str,
    run: u64,
) -> anyhow::Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM reminders r, json_each(r.fired_event,'$.data.runs') run
         WHERE r.status='fired' AND r.trigger_event='ci_completed' AND r.fired_at>?1
           AND json_extract(r.fired_event,'$.event_type')='ci_completed'
           AND json_extract(r.fired_event,'$.data.outcome')='success'
           AND json_extract(run.value,'$.head_branch')=?2
           AND json_extract(run.value,'$.name')='CI'
           AND json_extract(run.value,'$.event') IN ('push','merge_group')
           AND json_extract(run.value,'$.status')='completed'
           AND json_extract(run.value,'$.conclusion')='success'
           AND (json_extract(run.value,'$.id')>?3 OR (json_extract(run.value,'$.id')=?3 AND json_extract(run.value,'$.attempt')>1)))",
        params![row.created_at.to_rfc3339(), branch, i64::try_from(run)?], |r| r.get(0),
    )?)
}

fn merge_held_automatically(
    db: &Connection,
    has_dispatches: bool,
    root: &Path,
    task: &str,
) -> anyhow::Result<bool> {
    let noticed = db
        .query_row(
            "SELECT json_extract(payload,'$.kind'),
                    COALESCE(json_extract(payload,'$.context.no_action'),0),
                    CASE WHEN json_type(payload,'$.context.reason')='text'
                         THEN json_extract(payload,'$.context.reason') END
             FROM supervisor_queue
             WHERE event_type='supervisor_notice' AND json_valid(payload)
               AND json_extract(payload,'$.kind') IN ('merge_outcome','premerge_verification')
               AND json_extract(payload,'$.context.task_id')=?1
             ORDER BY id DESC LIMIT 1",
            [task],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
        .is_some_and(|(kind, no_action, reason)| match kind.as_deref() {
            Some("merge_outcome") => no_action,
            Some("premerge_verification") => reason
                .as_deref()
                .is_some_and(crate::supervisor_notices::hold_continues_automatically),
            _ => false,
        });
    if !noticed {
        return Ok(false);
    }
    if crate::factory_ci_retry::is_armed(root, task) {
        return Ok(true);
    }
    if !has_dispatches {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM verification_dispatches WHERE task_id=?1 AND state IN ('pending','claimed'))",
        [task], |row| row.get(0),
    )?)
}

fn restated_stall(prompt: &str, age: chrono::Duration, windows: &[(&str, i64)]) -> bool {
    windows.iter().any(|(kind, window)| {
        prompt.starts_with(&format!("<worker-attention kind=\"{kind}\""))
            && age.num_seconds() > *window
    })
}

// The factory name can be reused on restart. Scope both approvals and their
// observed start times to this launch, across the pane and hook processes.
fn approved_path(root: &Path, session: &str) -> anyhow::Result<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Launch {
        created_at: String,
    }
    anyhow::ensure!(crate::factory_session_scope::valid_session_name(session), "invalid factory session");
    let metadata = cas_runtime::factory_session::metadata_path(session);
    let launch = match cas_runtime::config::read_cached_text(&metadata) {
        Ok(text) => serde_json::from_str::<Launch>(&text)?.created_at,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(receipt_path(root, session, &launch).with_extension("approved"))
}

// A fresh staff_ready call can arrive while a snapshot is being rendered.
// Serialize the read/modify/write and only replace the file on transitions.
fn update_map<V: serde::Serialize + serde::de::DeserializeOwned, T>(
    path: &Path,
    update: impl FnOnce(&mut BTreeMap<String, V>) -> T,
) -> anyhow::Result<T> {
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true)
        .open(format!("{}.lock", path.display()))?;
    lock.lock_exclusive()?;
    let previous = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error.into()),
    };
    let mut approved = serde_json::from_str(&previous)?;
    let result = update(&mut approved);
    let next = serde_json::to_string(&approved)?;
    if next != previous {
        cas_runtime::fs_stamp::atomic_write(path, &next)?;
    }
    Ok(result)
}

/// Every ID in a validated call is held, refused or dispatched. Each outcome
/// interrupts its wait, even if the next snapshot sees free capacity again.
pub fn record_approved(root: &Path, session: &str, task_ids: &[String]) -> anyhow::Result<()> {
    let path = approved_path(root, session)?;
    update_map(&path, |approved: &mut BTreeMap<String, Option<DateTime<Utc>>>| {
        for id in task_ids {
            approved.insert(id.clone(), None);
        }
        // Other batches share the same slots and holds. Retain only clocks
        // still eligible under the same selection used by the next snapshot.
        if approved.values().any(Option::is_some) {
            let ids = approved.keys().cloned().collect::<Vec<_>>();
            let plan = crate::start_advice::local_plan(root, &ids).unwrap_or_default();
            for (id, since) in approved {
                if !plan.start.iter().any(|(ready, _)| ready == id) {
                    *since = None;
                }
            }
        }
    })?;
    clear_refusals(&path.with_extension("refused"), task_ids)
}

/// A lane or account can still fail after planning. A snapshot cannot retry
/// the requested recipe, so only a new staffing request can reopen its wait.
pub fn record_spawn_refusal(root: &Path, session: &str, id: &str, reason: &str) -> anyhow::Result<()> {
    let path = approved_path(root, session)?;
    update_map(&path, |approved: &mut BTreeMap<String, Option<DateTime<Utc>>>| {
        approved.remove(id);
    })?;
    update_map(&path.with_extension("refused"), |refused| {
        refused.insert(id.to_owned(), short(reason, 160));
    })
}

pub fn clear_spawn_refusal(root: &Path, session: &str, id: &str) -> anyhow::Result<()> {
    clear_refusals(&approved_path(root, session)?.with_extension("refused"), &[id.to_owned()])
}

fn clear_refusals(path: &Path, ids: &[String]) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    update_map(path, |refused: &mut BTreeMap<String, String>| refused.retain(|id, _| !ids.contains(id)))
}

/// Refusals about the branch a worker would be cut from. The daemon raises them
/// while provisioning; the enqueue check can repeat them without a launch.
const BASE_REFUSALS: [&str; 9] = [
    "SPAWN BASE ", "SPAWN_TARGET_STALE", "EPIC BASE ", "EPIC BRANCH ", "epic branch ",
    "spawn refused:", "Repository has no commits", "spawn base '", "previously published '",
];

/// Key for the newest request ID an operator cleared; no refusal is this text.
const CLEARED_THROUGH: &str = "";

/// The refusal itself. The daemon stores it after the worker, project and CAS
/// paths: `resolving spawn context for '<worker>' (...): <refusal>; <cleanup>`.
fn base_refusal(text: &str) -> Option<&str> {
    BASE_REFUSALS.iter()
        .flat_map(|prefix| text.match_indices(prefix).map(|(at, _)| at))
        .filter(|at| *at == 0 || text[..*at].ends_with(": "))
        .min()
        .map(|at| &text[at..])
}

pub fn is_base_refusal(text: &str) -> bool {
    base_refusal(text).is_some()
}

/// Git errors, commits and counts vary between identical base refusals, so the
/// cause is the text before them. Any other refusal must match exactly.
fn refusal_cause(text: &str) -> &str {
    let Some(text) = base_refusal(text) else { return text };
    let end = [" failed", " because ", " (", ";", "\n"].iter().filter_map(|mark| text.find(mark)).min();
    &text[..end.unwrap_or(text.len())]
}

fn refusal_history_path(root: &Path, session: &str) -> anyhow::Result<PathBuf> {
    Ok(approved_path(root, session)?.with_extension("refusals"))
}

/// Base refusals the daemon recorded after the operator last cleared them.
fn provisioning_refusals(root: &Path, session: &str, cleared: i64) -> anyhow::Result<BTreeMap<String, i64>> {
    let mut causes = BTreeMap::new();
    for row in store::open_spawn_queue_store(root)?.recent_spawn_lifecycle(session, 200)? {
        if row.id > cleared
            && row.state == cas_store::SpawnLifecycleState::Failed
            && let Some(detail) = row.detail.filter(|detail| is_base_refusal(detail))
        {
            *causes.entry(refusal_cause(&detail).to_owned()).or_default() += 1;
        }
    }
    Ok(causes)
}

/// Whether provisioning refused one base twice, so the next request must prove
/// its own base is usable before it is queued.
pub fn base_refused_twice(root: &Path, session: &str) -> anyhow::Result<bool> {
    let history: BTreeMap<String, i64> = match fs::read_to_string(refusal_history_path(root, session)?) {
        Ok(text) => serde_json::from_str(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    let cleared = history.get(CLEARED_THROUGH).copied().unwrap_or(0);
    Ok(provisioning_refusals(root, session, cleared)?.values().any(|times| *times >= 2))
}

/// Count a refused request, returning how often this session met its cause.
pub fn note_refusal(root: &Path, session: &str, reason: &str) -> anyhow::Result<i64> {
    let cause = refusal_cause(reason);
    let (refused, cleared) = update_map(&refusal_history_path(root, session)?, |history: &mut BTreeMap<String, i64>| {
        let times = history.entry(cause.to_owned()).or_default();
        *times += 1;
        (*times, history.get(CLEARED_THROUGH).copied().unwrap_or(0))
    })?;
    let provisioned = provisioning_refusals(root, session, cleared)?;
    Ok(refused + provisioned.get(cause).copied().unwrap_or(0))
}

/// The operator chose to try again: forget every refusal so far.
pub fn clear_refusal_history(root: &Path, session: &str) -> anyhow::Result<()> {
    let newest = store::open_spawn_queue_store(root)?
        .recent_spawn_lifecycle(session, 1)?.first().map_or(0, |row| row.id);
    update_map(&refusal_history_path(root, session)?, |history: &mut BTreeMap<String, i64>| {
        history.clear();
        history.insert(CLEARED_THROUGH.to_owned(), newest);
    })
}

/// Requested starts that produced no worker: refused, or queued and then failed.
fn failed_starts(root: &Path, session: &str, tasks: &[Task]) -> anyhow::Result<Vec<(String, String)>> {
    let waiting = |id: &str| {
        tasks.iter().any(|task| {
            task.id == id && task.assignee.is_none() && matches!(task.status, TaskStatus::Open | TaskStatus::Blocked)
        })
    };
    let path = approved_path(root, session)?.with_extension("refused");
    let mut refused: BTreeMap<String, String> = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error.into()),
    };
    refused.values_mut().for_each(|reason| *reason = format!("refused: {reason}"));
    // Newest first: only a task's latest request says how its start went.
    let mut latest = std::collections::BTreeSet::new();
    for row in store::open_spawn_queue_store(root)?.recent_spawn_lifecycle(session, 50)? {
        let Some(id) = row.task_id else { continue };
        if !latest.insert(id.clone()) {
            continue;
        }
        match row.state {
            cas_store::SpawnLifecycleState::Failed => {
                let detail = row.detail.unwrap_or_else(|| "no reason recorded".into());
                refused.entry(id).or_insert_with(|| format!("failed: {detail}"));
            }
            cas_store::SpawnLifecycleState::Registered => {}
            // A start is under way; a refused duplicate says nothing of it.
            _ => drop(refused.remove(&id)),
        }
    }
    Ok(refused
        .into_iter()
        .filter(|(id, _)| waiting(id))
        .map(|(id, why)| (format!("{id} {why}"), id))
        .collect())
}

/// Approved work and why it has not started. The `key`s leave out ages and host
/// readings, so an unchanged wait hashes the same.
#[derive(Default)]
struct ApprovedWait {
    ready: String,
    ready_key: String,
    held: Vec<HeldStart>,
}

struct HeldStart {
    id: String,
    text: String,
    key: String,
}

impl ApprovedWait {
    fn ready(mut ids: Vec<String>, oldest: Option<(DateTime<Utc>, String)>, now: DateTime<Utc>, seen: &str) -> Self {
        let Some((since, id)) = oldest else { return Self::default() };
        let minutes = (now - since).num_minutes();
        let count = ids.len();
        ids.sort();
        Self {
            ready: format!("{count} approved ready with capacity{seen} · oldest {id} {minutes}m · run staff_ready"),
            ready_key: format!("approved ready: {}", ids.join(" ")),
            held: Vec::new(),
        }
    }
}

/// The ready clocks the last full snapshot saved. Runs no planner and writes nothing.
fn stored_approved_wait(
    root: &Path,
    session: &str,
    tasks: &[Task],
    registered: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<ApprovedWait>> {
    let approved: BTreeMap<String, Option<DateTime<Utc>>> = match fs::read_to_string(approved_path(root, session)?) {
        Ok(text) => serde_json::from_str(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let ready: Vec<_> = approved
        .into_iter()
        .filter_map(|(id, since)| Some((since?, id)))
        .filter(|(since, _)| *since <= now && registered.is_none_or(|launch| *since >= launch))
        .filter(|(_, id)| {
            tasks.iter().any(|task| task.id == *id && !task.is_terminal() && task.assignee.is_none())
        })
        .collect();
    let ids = ready.iter().map(|(_, id)| id.clone()).collect();
    Ok(Some(ApprovedWait::ready(ids, ready.into_iter().min(), now, " at the last check")))
}

/// Count only uninterrupted observations of a free slot and the same
/// eligible task. Cached turn advice can include unrelated or stale work.
fn approved_wait(
    root: &Path,
    session: &str,
    store: &dyn cas_store::TaskStore,
    tasks: &[Task],
    registered: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<ApprovedWait>> {
    let path = approved_path(root, session)?;
    if !path.exists() {
        return Ok(None);
    }
    update_map(&path, |approved: &mut BTreeMap<String, Option<DateTime<Utc>>>| {
        let mut ids = Vec::new();
        for task in tasks {
            if task.is_terminal() {
                approved.remove(&task.id);
            } else if task.assignee.is_none() && approved.contains_key(&task.id) {
                ids.push(task.id.clone());
            }
        }
        // `tasks` lacks rows the board hides.
        ids.extend(approved.keys().filter(|id| {
            !tasks.iter().any(|task| task.id == **id)
                && store.get(id).is_ok_and(|task| !task.is_terminal() && task.assignee.is_none())
        }).cloned());
        let previous = std::mem::take(approved);
        approved.extend(previous.keys().cloned().map(|id| (id, None)));
        if ids.is_empty() {
            return None;
        }
        let plan = crate::start_advice::staffing_plan_for_turn(root, store, tasks, &ids)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "approved staffing plan unavailable");
                Default::default()
            });
        let held = plan.waits.into_iter()
            .filter(|(_, on, _)| !matches!(on.as_str(), "assignment" | "capacity"))
            .map(|(id, on, why)| {
                let text = format!("{id} held: {on}: {why}");
                let key = if on == "host" { format!("{id} held: {on}") } else { text.clone() };
                HeldStart { id, text, key }
            })
            .collect();
        let ids = plan.start.iter().map(|(id, _)| id.clone()).collect();
        let oldest = plan.start.into_iter().map(|(id, _)| {
            let since = previous[&id]
                .filter(|since| *since <= now && registered.is_none_or(|launch| *since >= launch))
                .unwrap_or(now);
            approved.insert(id.clone(), Some(since));
            (since, id)
        }).min();
        // An active approved set supersedes the general backlog, including
        // when no approved task can start and cached advice still names one.
        Some(ApprovedWait { held, ..ApprovedWait::ready(ids, oldest, now, "") })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reads {
    Live,
    /// Stores only: no Git, process or quota read.
    Stored,
}

/// The supervisor's one-block state. It never shows the supervisor its own
/// context fill: it announced the figure instead of acting, and the daemon
/// clears it at the idle boundary (`supervisor_auto_clear`).
fn render_snapshot(
    reads: Reads,
    root: &Path,
    session: &str,
    recipient: &str,
    now: DateTime<Utc>,
    stall_windows: &[(&str, i64)],
    answered_blocker: fn(&Path, &cas_store::QueuedPrompt) -> bool,
    quota_summary: impl FnOnce(&Path) -> Option<String>,
) -> anyhow::Result<Snapshot> {
    let db = Connection::open_with_flags(root.join("cas.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(50))?;
    let queue = store::open_prompt_queue_store(root)?;
    let tasks = store::open_task_store_local(root)?;
    let all_tasks = tasks.list(None)?;
    let agents = store::open_agent_store(root)?.list(None)?;
    let own = agents
        .iter()
        .find(|agent| agent.name == recipient && agent.factory_session.as_deref() == Some(session));
    let aliases = harness_policy::inbox_aliases(recipient, true);
    let has_outbox = table_exists(&db, "peer_message_outbox")?;
    let has_notices = table_exists(&db, "supervisor_queue")?;
    let has_dispatches = table_exists(&db, "verification_dispatches")?;
    let has_verifications = table_exists(&db, "verifications")?;
    let has_events = table_exists(&db, "events")?;
    let has_cycles = table_exists(&db, "delivery_cycles")?;
    let has_reminders = table_exists(&db, "reminders")?;
    let mut asks = Vec::new();
    let mut ci = Vec::new();
    struct RedRun {
        row: cas_store::QueuedPrompt,
        envelope: cas_types::CiRedRunEnvelope,
        head: String,
        run: u64,
        handle: String,
    }
    let mut red_runs = Vec::new();
    let mut query = db.prepare(
        r#"SELECT q.id FROM prompt_queue q
         WHERE (q.factory_session=?1 OR q.factory_session IS NULL)
           AND (q.target=?2 OR q.target='supervisor')
           AND COALESCE(q.kind, '') NOT IN ('state', 'delete')
           AND COALESCE(q.kind, '') NOT LIKE 'state:%'
           AND (q.kind IN ('ask','blocker','agent_msg:ask','peer_message:ask','notice:blocker','worker_status:blocked','lifecycle_relay:task_blocked') OR instr(q.prompt,'<cas-message-kind kind="ask"/>')>0
             OR instr(q.prompt,'<cas-blocker ')>0 OR instr(q.prompt,'<cas-peer-message')>0
             OR instr(q.prompt,'<cas-supervisor-notice kind="blocker"')>0 OR instr(q.prompt,'task_blocked')>0 OR instr(q.prompt,'<ci-red-run ')>0 OR instr(q.prompt,'<cas-supervisor-notice kind="train_ci_red"')>0)
         ORDER BY q.created_at,q.id"#)?;
    for id in query.query_map(params![session, recipient], |row| row.get::<_, i64>(0))? {
        let Some(row) = queue.queued_prompt(id?)? else {
            continue;
        };
        let blocker = crate::prompt_revalidation::parse_blocker_envelope(&row.prompt);
        let lifecycle = cas_types::parse_lifecycle_envelope(&row.prompt);
        let blocked_task = blocker
            .as_ref()
            .and_then(|b| b.task_id.as_deref())
            .or_else(|| {
                lifecycle
                    .as_ref()
                    .filter(|e| e.transition.as_deref() == Some("task_blocked"))
                    .map(|e| e.task_id.as_str())
            });
        let peer = crate::cloud::peer_mailbox::parse_envelope(&row.prompt);
        if let Some(peer) = &peer && has_outbox && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM peer_message_outbox WHERE sender_name=?1 AND state='sent'
               AND json_valid(payload) AND json_extract(payload,'$.in_reply_to')=?2
               AND json_extract(payload,'$.recipient_agent_id')=?3)",
            params![recipient, peer.id, peer.sender_agent_id], |row| row.get::<_, bool>(0))?
        { continue; }
        let peer_ask = peer.is_some_and(|peer| {
            matches!(
                peer.kind,
                Some(
                    crate::cloud::peer_mailbox::PeerMessageKind::Ask
                        | crate::cloud::peer_mailbox::PeerMessageKind::Blocker
                )
            )
        });
        let handle = format!("msg {}", row.id);
        if matches!(
            row.kind.as_deref(),
            Some(
                "ask"
                    | "blocker"
                    | "agent_msg:ask"
                    | "peer_message:ask"
                    | "notice:blocker"
                    | "worker_status:blocked"
                    | "lifecycle_relay:task_blocked"
            )
        ) || crate::supervisor_message_wakes::is_ask(&row.prompt)
            || row
                .prompt
                .starts_with("<cas-supervisor-notice kind=\"blocker\"")
            || blocker.is_some()
            || blocked_task.is_some()
            || peer_ask
        {
            let acked: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM prompt_queue_recipient_ack WHERE prompt_id=?1 AND recipient IN (?2,'supervisor'))",
                params![row.id, recipient], |answer| answer.get(0),
            )?;
            let resolved = if let Some(task_id) = blocked_task {
                let terminal = all_tasks
                    .iter()
                    .any(|task| task.id == task_id && task.is_terminal());
                let transitioned: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE entity_type='task' AND entity_id=?1 AND event_type IN ('task_started','task_completed') AND created_at>?2)",
                    params![task_id, row.created_at.to_rfc3339()], |event| event.get(0),
                )?;
                terminal
                    || (transitioned
                        && all_tasks
                            .iter()
                            .any(|task| task.id == task_id && task.status != TaskStatus::Blocked))
            } else {
                false
            };
            if acked
                || resolved
                || restated_stall(&row.prompt, now - row.created_at, stall_windows)
                || answered_blocker(root, &row)
            {
                continue;
            }
            let age = (now - row.created_at).num_minutes().max(0);
            let summary = row.summary.as_deref().unwrap_or("question/blocker");
            asks.push((
                format!(
                    "{} {} ({handle}, {age}m)",
                    short(&row.source, 24),
                    short(summary, 35)
                ),
                handle,
            ));
        } else if let Some(red) = cas_types::parse_ci_red_run_envelope(&row.prompt) {
            let head = attribute(&row.prompt, "head_sha")
                .unwrap_or_default()
                .to_string();
            let run = attribute(&row.prompt, "run_id")
                .unwrap_or_default()
                .parse::<u64>()?;
            red_runs.push(RedRun {
                row,
                envelope: red,
                head,
                run,
                handle,
            });
        }
    }

    for (index, item) in red_runs.iter().enumerate() {
        let superseded_by_newer_run = red_runs.iter().enumerate().any(|(other_index, other)| {
            other_index != index
                && other.envelope.branch == item.envelope.branch
                && (item.envelope.task_id.is_none()
                    || other.envelope.task_id.is_none()
                    || other.envelope.task_id == item.envelope.task_id)
                && (other.run > item.run
                    || (other.run == item.run
                        && other.row.id > item.row.id
                        && !same_commit(&other.head, &item.head)))
        });
        if superseded_by_newer_run {
            continue;
        }
        let owned_by_active_task = all_tasks.iter().any(|task| {
            !task.is_terminal()
                && item
                    .envelope
                    .task_id
                    .as_deref()
                    .is_none_or(|id| id == task.id)
                && task_on_branch(task, &item.envelope.branch)
                && task
                    .deliverables
                    .factory_branch_anchor
                    .as_deref()
                    .is_some_and(|anchor| same_commit(anchor, &item.head))
        });
        let superseded_by_task = if owned_by_active_task {
            false
        } else {
            all_tasks
                .iter()
                .try_fold(false, |found, task| -> anyhow::Result<bool> {
                    if found
                        || !item
                            .envelope
                            .task_id
                            .as_deref()
                            .is_none_or(|id| id == task.id)
                        || !task_on_branch(task, &item.envelope.branch)
                    {
                        return Ok(found);
                    }
                    ci_superseded_by_task(&db, has_cycles, task, &item.row, &item.head)
                })?
        };
        if !superseded_by_task
            && !(has_reminders && ci_resolved(&db, &item.row, &item.envelope.branch, item.run)?)
        {
            ci.push((
                format!("{} ({})", short(&item.envelope.branch, 45), item.handle),
                item.handle.clone(),
            ));
        }
    }

    let mut merge = Vec::new();
    let mut merge_error = None;
    for task in all_tasks.iter().filter(|task| !task.is_terminal()) {
        let repair_active =
            changes_requested(&db, has_dispatches, has_verifications, has_events, task)?;
        if task.status != TaskStatus::AwaitingMerge && !repair_active {
            continue;
        }
        let state = match tasks.get_execution_state(&task.id) {
            Ok(state) => state.unwrap_or_default(),
            Err(error) => {
                merge_error = Some(format!(
                    "merge_state_read: {}",
                    short(&error.to_string(), 75)
                ));
                continue;
            }
        };
        let held = cas_types::TaskMergeHold::recorded(&state)
            .filter(|hold| hold.covers(task, now));
        let held_automatically = has_notices
            && task.status == TaskStatus::AwaitingMerge
            && merge_held_automatically(&db, has_dispatches, root, &task.id)?;
        let reason = if task.deliverables.merge_conflicted {
            Some("conflict")
        } else if repair_active {
            Some("changes requested")
        } else {
            held.as_ref().map(|hold| hold.reason.as_str())
            .or_else(|| held_automatically.then_some("held, continues automatically"))
        };
        if let Some(reason) = reason {
            merge.push((
                format!("{} {}", task.id, short(reason, 48)),
                task.id.clone(),
            ));
        }
    }
    let stall_secs = crate::config::Config::load(root).unwrap_or_default().factory().stall_threshold_secs as i64;
    let mut executing = 0;
    let mut idle = 0;
    let mut blocked = 0;
    let mut stalled = 0;
    for agent in agents.iter().filter(|agent| {
        agent.role == AgentRole::Worker
            && agent.factory_session.as_deref() == Some(session)
            && agent.status != AgentStatus::Shutdown
    }) {
        let observed = match reads {
            Reads::Live => crate::host::host().worker_activity(
                root,
                agent,
                now,
                cas_factory::agent_stall_threshold_secs(agent, stall_secs),
            ),
            Reads::Stored => WorkerActivity::AwaitingFirstPrompt,
        };
        let has_blocked_task = || all_tasks.iter().any(|task| {
            task.status == TaskStatus::Blocked
                && cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
        });
        // The registry row answers only when nothing was observed.
        match observed {
            WorkerActivity::Stalled => stalled += 1,
            WorkerActivity::AwaitingFirstPrompt if agent.status == AgentStatus::Stale => stalled += 1,
            _ if has_blocked_task() => blocked += 1,
            WorkerActivity::Executing => executing += 1,
            WorkerActivity::WaitingForInput => idle += 1,
            WorkerActivity::AwaitingFirstPrompt if agent.active_tasks > 0 => executing += 1,
            WorkerActivity::AwaitingFirstPrompt => idle += 1,
        }
    }
    let mut not_started: Vec<HeldStart> = failed_starts(root, session, &all_tasks)
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "failed starts unavailable");
            Vec::new()
        })
        .into_iter()
        .map(|(text, id)| HeldStart { id, key: text.clone(), text })
        .collect();
    let registered = own.map(|agent| agent.registered_at);
    let approved = match reads {
        Reads::Live => approved_wait(root, session, tasks.as_ref(), &all_tasks, registered, now),
        Reads::Stored => stored_approved_wait(root, session, &all_tasks, registered, now),
    }
    .unwrap_or_else(|error| {
        tracing::debug!(%error, "approved wait unavailable");
        None
    });
    let (start, start_key) = match approved {
        Some(wait) => {
            not_started.retain(|old| !wait.held.iter().any(|held| held.id == old.id));
            not_started.extend(wait.held);
            (wait.ready, wait.ready_key)
        }
        None if reads == Reads::Live => {
            let names = crate::start_advice::for_turn(root, session, tasks.as_ref(), &all_tasks);
            let offer = if names.is_empty() { names } else { format!("can start now: {names}") };
            (offer.clone(), offer)
        }
        None => Default::default(),
    };
    let start = if start.is_empty() { start } else { format!("\n{}", short(&start, 260)) };
    let not_started_keys: Vec<_> = not_started.iter().map(|row| row.key.clone()).collect();
    let not_started: Vec<_> = not_started.into_iter().map(|row| (row.text, row.id)).collect();
    let not_started = if not_started.is_empty() {
        String::new()
    } else {
        format!("\n{}", line("not started", &not_started, 240))
    };
    let train: Vec<(String, String)> = Vec::new();
    let reminders = crate::store::open_reminder_store(root)?.list_all_pending()?;
    let mut reminders: Vec<_> = reminders
        .into_iter()
        .filter(|reminder| {
            reminder.session_id.as_deref() == Some(session)
                && (aliases.iter().any(|alias| reminder.target_id == *alias)
                    || own.is_some_and(|agent| reminder.target_id == agent.id))
        })
        .collect();
    reminders.sort_by_key(|reminder| {
        (
            reminder.trigger_at.is_none(),
            reminder.trigger_at,
            reminder.id,
        )
    });
    let next: Vec<_> = reminders
        .first()
        .map(|reminder| {
            let when = reminder
                .trigger_at
                .map(|at| format!("in {}m", (at - now).num_minutes().max(0)))
                .or_else(|| reminder.trigger_event.clone())
                .unwrap_or_default();
            (
                format!(
                    "{when} {} (reminder {})",
                    short(&reminder.message, 35),
                    reminder.id
                ),
                format!("reminder {}", reminder.id),
            )
        })
        .into_iter()
        .collect();
    let (unread, oldest): (i64, Option<i64>) = db.query_row(
        "SELECT COUNT(*), MIN(o.id) FROM prompt_queue q
         JOIN prompt_queue o
           ON o.id = CAST(substr(q.dedupe_key, length('delivery-watchdog-unchanged:') + 1) AS INTEGER)
         WHERE q.source='delivery-watchdog-unchanged' AND q.processed_at IS NULL
           AND q.factory_session=?1 AND q.target IN (?2,'supervisor')
           AND (o.highest_stage IS NULL OR o.highest_stage NOT IN ('dropped','suppressed','abandoned'))
           AND (o.acked_at IS NULL OR o.acked_via IS NULL OR o.acked_via <> 'explicit_ack')
           AND NOT EXISTS (SELECT 1 FROM prompt_queue_recipient_seen s
                           WHERE s.prompt_id=o.id AND s.recipient IN (?2,'supervisor')
                             AND s.source IS NOT 'transport_delivered')
           AND NOT EXISTS (SELECT 1 FROM prompt_queue_recipient_ack a
                           WHERE a.prompt_id=o.id AND a.recipient IN (?2,'supervisor'))",
        params![session, recipient],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let quota = quota_summary(root).unwrap_or_default();
    let handles = |rows: &[(String, String)]| rows.iter().map(|(_, handle)| handle.clone()).collect::<Vec<_>>();
    // Whole rows, since an age decides how many fit on a displayed line. A
    // worker starting or ending a turn is no news, so those counts stay out.
    let state = serde_json::json!({
        "asks": handles(&asks),
        "merge": merge,
        "merge_error": merge_error,
        "ci": handles(&ci),
        "next": handles(&next),
        "start": start_key,
        "not_started": not_started_keys,
        "workers": [blocked, stalled],
        "quota": without_ages(&quota),
        "watchdog": [Some(unread), oldest],
    });
    let hash = format!("{:x}", Sha256::digest(state.to_string().as_bytes()));
    let quota = if quota.is_empty() { quota } else { format!("\n{}", short(&format!("quota: {quota}"), 100)) };
    let watchdog = oldest
        .map(|oldest| format!("\nwatchdog: {unread} unread, unchanged · oldest msg {oldest}"))
        .unwrap_or_default();
    let asks = line("asks", &asks, 240);
    let attention = format!("{asks}{start}{not_started}");
    let text = format!(
        "<cas-state>\n{}\n{}\n{}\nworkers: {executing} executing · {idle} idle · {blocked} blocked · {stalled} stalled{start}{not_started}\n{}\n{}{quota}{watchdog}\n</cas-state>",
        asks,
        merge_error
            .map(|error| format!("merge: unavailable ({error})"))
            .unwrap_or_else(|| line("merge", &merge, 150)),
        line("ci", &ci, 120),
        line("train", &train, 95),
        line("next", &next, 125)
    );
    Ok(Snapshot { text, hash, attention })
}

pub fn receipt_path(root: &Path, session: &str, recipient: &str) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(format!("{session}\0{recipient}").as_bytes())
    );
    root.join("state-snapshot").join(key)
}

pub fn reset_path(root: &Path, receipt: &Path) -> PathBuf {
    root.join(format!(
        "state-snapshot-reset-{}",
        receipt.file_name().unwrap().to_string_lossy()
    ))
}

fn unavailable(error: anyhow::Error) -> String {
    format!("state: unavailable ({})", short(&error.to_string(), 140))
}

fn reset_receipt(root: &Path, session_id: &str, recipient: &str) -> Option<String> {
    let path = receipt_path(root, session_id, recipient);
    let _ = fs::remove_file(&path);
    fs::write(reset_path(root, &path), uuid::Uuid::new_v4().to_string())
        .context("reset_write")
        .err()
        .map(unavailable)
}

fn surface_result(
    root: &Path,
    session_id: &str,
    render: fn(&Path, &str, &str) -> anyhow::Result<Snapshot>,
    clock: fn() -> String,
) -> anyhow::Result<Option<String>> {
    let recipient = std::env::var("CAS_AGENT_NAME").context("recipient")?;
    let session = std::env::var("CAS_FACTORY_SESSION").context("session")?;
    let snapshot = render(root, &session, &recipient).context("snapshot_render")?;
    let path = receipt_path(root, session_id, &recipient);
    let generation = match fs::read_to_string(reset_path(root, &path)) {
        Ok(generation) => generation,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).context("reset_read"),
    };
    let receipt = format!("{}\n{generation}", snapshot.hash);
    fs::create_dir_all(path.parent().unwrap()).context("receipt_dir")?;
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .context("receipt_open")?;
    file.try_lock_exclusive().context("receipt_lock")?;
    let mut previous = String::new();
    (&mut file)
        .take(256)
        .read_to_string(&mut previous)
        .context("receipt_read")?;
    if previous == receipt {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0)).context("receipt_seek")?;
    file.write_all(receipt.as_bytes())
        .context("receipt_write")?;
    file.set_len(receipt.len() as u64)
        .context("receipt_truncate")?;
    Ok(Some(snapshot.stamped_text(&clock())))
}

pub fn blocker(row: &cas_store::QueuedPrompt) -> bool {
    matches!(
        row.kind.as_deref(),
        Some(
            "blocker" | "notice:blocker" | "peer_message:blocker" | "worker_status:blocked" | "lifecycle_relay:task_blocked"
        )
    ) || crate::prompt_revalidation::parse_blocker_envelope(&row.prompt).is_some()
        || row
            .prompt
            .starts_with("<cas-supervisor-notice kind=\"blocker\"")
        || cas_types::parse_lifecycle_envelope(&row.prompt)
            .is_some_and(|event| event.new_status == cas_types::TaskStatus::Blocked)
        || crate::cloud::peer_mailbox::parse_envelope(&row.prompt).is_some_and(|peer| {
            peer.kind == Some(crate::cloud::peer_mailbox::PeerMessageKind::Blocker)
        })
}

/// cas-7aca: rows a supervisor pane always receives whole, with provenance:
/// urgent control payloads, CAS's session briefs (startup, context clear and
/// resume), the operator's own messages, anything CAS cannot attribute to
/// itself or a registered agent, and blockers.
fn is_shown_whole(row: &cas_store::QueuedPrompt, session_brief_sources: &[&str]) -> bool {
    let session_brief = session_brief_sources.contains(&row.source.as_str());
    row.urgent
        || row.operator.is_some()
        || match &row.origin {
            Some(cas_store::QueueOrigin::Daemon) => session_brief,
            Some(cas_store::QueueOrigin::RegisteredAgent { .. }) => false,
            _ => true,
        }
        || blocker(row)
}

/// cas-7aca: the one-line wake (at most 120 chars) that replaces a row's body
/// in a supervisor pane; the body stays readable by its handle.
pub fn wake_line(row: &cas_store::QueuedPrompt) -> String {
    if row.origin == Some(cas_store::QueueOrigin::Daemon)
        && let Some(event) = cas_types::parse_lifecycle_envelope(&row.prompt)
        && let Some(kind @ ("task_started" | "task_closed")) = event.transition.as_deref()
    {
        return format!("wake: {kind} for {} (msg {}) · state below", short(&event.task_id, 35), row.id);
    }
    if row.origin == Some(cas_store::QueueOrigin::Daemon)
        && let Some((kind, detail)) = crate::supervisor_notices::parse_notice(&row.prompt)
    {
        return notice_wake_line(kind, detail, row.id);
    }
    if row.origin == Some(cas_store::QueueOrigin::Daemon) && row.source == "director" {
        return director_wake_line(&row.prompt, row.id);
    }
    let worker_action = crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt);
    let kind = match row.kind.as_deref() {
        Some(kind) => kind.split_once(":[").map_or(kind, |(kind, _)| kind),
        None if worker_action.is_some() => "status",
        None if crate::supervisor_message_wakes::is_ask(&row.prompt) => "ask",
        None => "message",
    };
    format!(
        "wake: {} from {} (msg {}) · state below",
        short(kind, 25),
        short(&row.source, 35),
        row.id
    )
}

fn notice_wake_line(kind: &str, detail: &str, id: i64) -> String {
    let (task, outcome) = if kind == "advisory_verification" {
        let (task, verdict) = advisory_verdict(detail);
        (task, verdict.unwrap_or_else(|| format!("run inbox_poll notification_id={id}")))
    } else {
        let outcome = detail.strip_prefix("Task ").and_then(|rest| rest.split_once(": ")).map_or(detail, |(_, outcome)| outcome);
        let end = [". ", "; "].into_iter().filter_map(|stop| outcome.find(stop)).min().unwrap_or(outcome.len());
        (crate::prompt_revalidation::first_task_id_token(detail), outcome[..end].trim_end_matches('.').to_string())
    };
    let head = match &task {
        Some(task) => format!("wake: {} {}", short(kind, 25), short(task, 35)),
        None => format!("wake: {}", short(kind, 25)),
    };
    let tail = format!(" (msg {id}) · state below");
    let room = 120usize.saturating_sub(head.chars().count() + tail.chars().count() + 3);
    let clause = short(&outcome, room);
    if clause.is_empty() {
        format!("{head}{tail}")
    } else {
        format!("{head} · {clause}{tail}")
    }
}

fn advisory_verdict(detail: &str) -> (Option<String>, Option<String>) {
    let header = detail.lines().next().unwrap_or_default();
    let Some((task, rest)) = header.strip_prefix("Advisory review for ").and_then(|rest| rest.split_once(" (")) else {
        return (None, None);
    };
    let verdict = rest.split_once("): ").map(|(_, status)| status).filter(|status| {
        status.parse::<cas_types::VerificationStatus>().is_ok_and(|known| known.to_string() == *status)
    });
    (crate::prompt_revalidation::first_task_id_token(task), verdict.map(str::to_string))
}

/// The hook omits a body whose wake was typed, so the wake itself says what to do: a detached
/// job's exit status, then the notice's next action or, without one, its first statement.
fn director_wake_line(prompt: &str, id: i64) -> String {
    let job = prompt
        .strip_prefix("Detached job ")
        .and_then(|rest| rest.split_once(") with ")?.1.split_once(". Log: "))
        .map(|(status, _)| format!("{} · ", short(status, 25)))
        .unwrap_or_default();
    let action = prompt
        .lines()
        .find_map(|line| line.strip_prefix("Next action: "))
        .or_else(|| {
            prompt.lines().find(|line| {
                !["Detached job ", "liveness: ", "OWNERSHIP: "].iter().any(|skip| line.starts_with(skip))
                    && !line.trim().is_empty()
            })
        })
        .unwrap_or_default();
    let head = format!("wake: director · {job}");
    let tail = format!(" (msg {id}) · state below");
    let room = 120usize.saturating_sub(head.chars().count() + tail.chars().count());
    format!("{head}{}{tail}", short(action.trim_end_matches('.'), room))
}

pub fn fired_reminder(row: &cas_store::QueuedPrompt) -> bool {
    row.origin == Some(cas_store::QueueOrigin::Daemon)
        && cas_store::parse_reminder_delivery_id(&row.prompt).is_some()
}

/// The hook's compact rendering: typed wakes become their wake line; legacy
/// untyped mail keeps its body.
pub fn wake(row: &cas_store::QueuedPrompt) -> Option<String> {
    if matches!(
        row.origin,
        Some(cas_store::QueueOrigin::PairedDevice { .. })
    ) || blocker(row)
        || fired_reminder(row)
    {
        return None;
    }
    if row.kind.is_none()
        && !crate::supervisor_message_wakes::is_ask(&row.prompt)
        && crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt).is_none()
    {
        return None;
    }
    Some(wake_line(row))
}

/// Minimum cadence between repeated supervisor forward-motion wakes.
///
/// The configurable silence threshold controls when an episode first becomes
/// actionable; once it does, repeated wakes stay capped at one per ten minutes
/// so a silent supervisor is nudged without producing a notification storm.
pub const SUPERVISOR_STALL_REFIRE_SECS: i64 = 10 * 60;

/// How long unchanged progress goes before the watchdog first says so.
pub const PROGRESS_QUIET_SECS: i64 = 45 * 60;

/// Stall notices and the seconds after which each restates itself.
const STALL_WINDOWS: &[(&str, i64)] = &[
    ("supervisor_stalled", SUPERVISOR_STALL_REFIRE_SECS),
    ("progress_stalled", PROGRESS_QUIET_SECS),
];

/// Wire the snapshot and wake decisions to the hook, daemon and MCP services.
pub mod host {
    use super::{
        Path, Reads, STALL_WINDOWS, Snapshot, harness_policy, is_shown_whole, render_snapshot, reset_receipt,
        surface_result, unavailable,
    };
    use crate::factory_build_routing::Application;
    use crate::job_thread_store;
    use crate::supervisor_auto_clear;
    use crate::supervisor_message_wakes::{self, RowBatchFacts, SelectionServices};
    use cas_core::hooks::HookInput;
    use cas_store::QueuedPrompt;
    use cas_types::Agent;
    use chrono::{DateTime, Utc};
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    pub trait SnapshotHooks {
        fn owns_factory_inbox(&self, input: &HookInput) -> bool;
        /// The worker transcript a wake report reads token usage from.
        fn wake_transcript_path(&self, root: &Path, agent: &Agent) -> Option<std::path::PathBuf>;
    }

    pub fn render(root: &Path, session: &str, recipient: &str) -> anyhow::Result<Snapshot> {
        render_at(root, session, recipient, Utc::now())
    }

    pub fn render_at(root: &Path, session: &str, recipient: &str, now: DateTime<Utc>) -> anyhow::Result<Snapshot> {
        render_snapshot(
            Reads::Live,
            root,
            session,
            recipient,
            now,
            STALL_WINDOWS,
            cas_factory_ops::answered_blocker::answered_blocker_alert,
            |root| {
                crate::provider_quota::read_for_root(Some(root), true)
                    .format_compact_summary(now)
            },
        )
    }

    /// The attention lines from stored state alone, for a fast status poll.
    pub fn stored_attention(root: &Path, session: &str, recipient: &str) -> anyhow::Result<String> {
        render_snapshot(
            Reads::Stored,
            root,
            session,
            recipient,
            Utc::now(),
            STALL_WINDOWS,
            cas_factory_ops::answered_blocker::answered_blocker_alert,
            |_| None,
        )
        .map(|snapshot| snapshot.attention)
    }

    /// cas-7aca: the snapshot text a pane wake carries, or why it is unavailable.
    pub fn for_pane(root: &Path, session: &str, recipient: &str) -> String {
        super::render(root, session, recipient).map_or_else(unavailable, |snapshot| {
            snapshot.stamped_text(&crate::mail_text::operator_clock_at(Utc::now()))
        })
    }

    pub fn enabled(input: &HookInput) -> bool {
        harness_policy::is_supervisor(input)
            && harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Claude
            && Application.owns_factory_inbox(input)
    }

    pub fn reset(root: &Path, input: &HookInput) -> Option<String> {
        if !enabled(input) {
            return None;
        }
        let recipient = std::env::var("CAS_AGENT_NAME").unwrap_or_default();
        reset_receipt(root, &input.session_id, &recipient)
    }

    pub fn surface(root: &Path, input: &HookInput) -> Option<String> {
        if !enabled(input) {
            return None;
        }
        surface_result(
            root,
            &input.session_id,
            super::render,
            || crate::mail_text::operator_clock_at(Utc::now()),
        )
        .unwrap_or_else(|error| Some(unavailable(error)))
    }

    pub fn shown_whole(row: &QueuedPrompt) -> bool {
        is_shown_whole(
            row,
            &[crate::mail_text::SUPERVISOR_STARTUP_SOURCE, supervisor_auto_clear::SOURCE],
        )
    }

    pub fn wake_db(cas: &Path) -> anyhow::Result<Arc<Mutex<Connection>>> {
        job_thread_store::job_thread_store(
            "supervisor_message_wakes",
            cas,
            supervisor_message_wakes::open_ledger,
        )
    }

    pub fn record_wake(
        cas: &Path,
        lead: i64,
        recipient: &str,
        senders: &[String],
        created_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        supervisor_message_wakes::record_in(
            wake_db(cas)?.as_ref(),
            lead,
            recipient,
            senders,
            created_at,
            now,
        )
    }

    pub fn record_wake_started(
        cas: &Path,
        lead: i64,
        recipient: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        supervisor_message_wakes::record_started_in(wake_db(cas)?.as_ref(), lead, recipient, at)
    }

    pub fn schedule_wakes<F: RowBatchFacts>(
        cas: &Path,
        session: &str,
        supervisor: &str,
        agents: &[Agent],
        rows: &mut Vec<QueuedPrompt>,
        facts: &mut HashMap<i64, F>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        supervisor_message_wakes::schedule_selection(
            cas,
            session,
            supervisor,
            agents,
            rows,
            facts,
            now,
            &SelectionServices {
                open_queue: job_thread_store::job_thread_prompt_queue,
                open_ledger: wake_db,
                is_peer_copy: |prompt| crate::mail_text::parse_peer_copy(prompt).is_some(),
            },
        )
    }

    pub fn retain_wake_senders(
        senders: &mut Vec<String>,
        lead: &QueuedPrompt,
        passengers: &[QueuedPrompt],
        supervisor: &str,
        agents: &[Agent],
    ) {
        supervisor_message_wakes::filter_batch_senders(
            senders,
            lead,
            passengers,
            supervisor,
            agents,
            |prompt| crate::mail_text::parse_peer_copy(prompt).is_some(),
        );
    }

    pub fn report_wakes(cas: &Path, recipient: &str) -> anyhow::Result<String> {
        supervisor_message_wakes::collect_report(
            cas,
            recipient,
            wake_db(cas)?,
            |root, agent| Application.wake_transcript_path(root, agent),
            crate::mail_text::wake_named_ids,
        )
    }
}
