use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::types::{AgentRole, AgentStatus, TaskStatus};
use cas_project::store;
use cas_runtime::harness_policy;

pub(crate) use host::{enabled, for_pane, render, reset, shown_whole, surface};

pub(crate) struct Snapshot {
    pub text: String,
    pub hash: String,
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

fn line(label: &str, rows: &[(String, String)], cap: usize) -> String {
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

fn delivery_closed(
    task: &crate::types::Task,
    row: &cas_store::QueuedPrompt,
    branch: &str,
    head: &str,
) -> bool {
    task.is_terminal()
        && task.branch.as_deref() == Some(branch)
        && task.deliverables.factory_branch_anchor.as_deref() == Some(head)
        && task.closed_at.is_some_and(|at| at > row.created_at)
}


/// The repair flag outlives a re-park; it is live only while the delivery
/// still sits at the tip that review rejected.
fn changes_requested(task: &crate::types::Task) -> bool {
    task.deliverables.premerge_repair.as_ref().is_some_and(|repair| {
        task.deliverables.factory_branch_anchor.as_deref() == Some(repair.rejected_anchor.as_str())
    })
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


fn merge_held_automatically(db: &Connection, root: &Path, task: &str) -> anyhow::Result<bool> {
    let noticed = db
        .query_row(
            "SELECT COALESCE(json_extract(payload,'$.context.no_action'),0) FROM supervisor_queue
             WHERE event_type='supervisor_notice' AND json_valid(payload)
               AND json_extract(payload,'$.kind')='merge_outcome'
               AND json_extract(payload,'$.context.task_id')=?1
             ORDER BY id DESC LIMIT 1",
            [task],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if !noticed {
        return Ok(false);
    }
    if crate::factory_ci_retry::is_armed(root, task) {
        return Ok(true);
    }
    let dispatch_table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='verification_dispatches')",
        [], |row| row.get(0),
    )?;
    if !dispatch_table {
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

/// The supervisor's one-block state. It never shows the supervisor its own
/// context fill: it announced the figure instead of acting, and the daemon
/// clears it at the idle boundary (`supervisor_auto_clear`).
fn render_snapshot(
    root: &Path,
    session: &str,
    recipient: &str,
    stall_windows: &[(&str, i64)],
    answered_blocker: fn(&Path, &cas_store::QueuedPrompt) -> bool,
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
    let has_outbox: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='peer_message_outbox')", [], |row| row.get(0))?;
    let mut asks = Vec::new();
    let mut ci = Vec::new();
    let mut query = db.prepare(
        r#"SELECT q.id FROM prompt_queue q
         WHERE (q.factory_session=?1 OR q.factory_session IS NULL)
           AND (q.target=?2 OR q.target='supervisor')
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
                || restated_stall(&row.prompt, chrono::Utc::now() - row.created_at, stall_windows)
                || answered_blocker(root, &row)
            {
                continue;
            }
            let age = (chrono::Utc::now() - row.created_at).num_minutes().max(0);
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
            let head = attribute(&row.prompt, "head_sha").unwrap_or_default();
            let run = attribute(&row.prompt, "run_id")
                .unwrap_or_default()
                .parse::<u64>()?;
            let closed = all_tasks.iter().any(|task| {
                red.task_id.as_deref().is_none_or(|id| id == task.id)
                    && delivery_closed(task, &row, &red.branch, head)
            });
            if !closed && !ci_resolved(&db, &row, &red.branch, run)? {
                ci.push((format!("{} ({handle})", short(&red.branch, 45)), handle));
            }
        }
    }

    let has_notices: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='supervisor_queue')", [], |row| row.get(0))?;
    let mut merge = Vec::new();
    let mut merge_error = None;
    for task in all_tasks.iter().filter(|task| {
        !task.is_terminal()
            && (task.status == TaskStatus::AwaitingMerge || changes_requested(task))
    }) {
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
        let held = state.get("merge_hold").filter(|hold| !hold.is_null());
        let held_automatically = has_notices && task.status == TaskStatus::AwaitingMerge && merge_held_automatically(&db, root, &task.id)?;
        let reason = if task.deliverables.merge_conflicted {
            Some("conflict")
        } else if changes_requested(task) {
            Some("changes requested")
        } else {
            held.filter(|hold| {
                hold["until"]
                    .as_str()
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_none_or(|at| at > chrono::Utc::now())
            })
            .and_then(|hold| hold["reason"].as_str())
            .or_else(|| held_automatically.then_some("held, continues automatically"))
        };
        if let Some(reason) = reason {
            merge.push((
                format!("{} {}", task.id, short(reason, 48)),
                task.id.clone(),
            ));
        }
    }
    let mut executing = 0;
    let mut idle = 0;
    let mut blocked = 0;
    let mut stalled = 0;
    for agent in agents.iter().filter(|agent| {
        agent.role == AgentRole::Worker
            && agent.factory_session.as_deref() == Some(session)
            && agent.status != AgentStatus::Shutdown
    }) {
        if agent.status == AgentStatus::Stale {
            stalled += 1;
        } else if all_tasks.iter().any(|task| {
            task.status == TaskStatus::Blocked
                && task
                    .assignee
                    .as_deref()
                    .is_some_and(|owner| owner == agent.name || owner == agent.id)
        }) {
            blocked += 1;
        } else if agent.active_tasks > 0 {
            executing += 1;
        } else {
            idle += 1;
        }
    }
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
                .map(|at| format!("in {}m", (at - chrono::Utc::now()).num_minutes().max(0)))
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
    let watchdog = oldest
        .map(|oldest| format!("\nwatchdog: {unread} unread, unchanged · oldest msg {oldest}"))
        .unwrap_or_default();
    let text = format!(
        "<cas-state>\n{}\n{}\n{}\nworkers: {executing} executing · {idle} idle · {blocked} blocked · {stalled} stalled\n{}\n{}{watchdog}\n</cas-state>",
        line("asks", &asks, 240),
        merge_error
            .map(|error| format!("merge: unavailable ({error})"))
            .unwrap_or_else(|| line("merge", &merge, 150)),
        line("ci", &ci, 120),
        line("train", &train, 95),
        line("next", &next, 125)
    );
    let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
    Ok(Snapshot { text, hash })
}

fn receipt_path(root: &Path, session: &str, recipient: &str) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(format!("{session}\0{recipient}").as_bytes())
    );
    root.join("state-snapshot").join(key)
}

fn reset_path(root: &Path, receipt: &Path) -> PathBuf {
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

pub(crate) fn blocker(row: &cas_store::QueuedPrompt) -> bool {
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
pub(crate) fn wake_line(row: &cas_store::QueuedPrompt) -> String {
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
    let task = crate::prompt_revalidation::first_task_id_token(detail);
    let head = match &task {
        Some(task) => format!("wake: {} {}", short(kind, 25), short(task, 35)),
        None => format!("wake: {}", short(kind, 25)),
    };
    let tail = format!(" (msg {id}) · state below");
    let outcome = detail.strip_prefix("Task ").and_then(|rest| rest.split_once(": ")).map_or(detail, |(_, outcome)| outcome);
    let end = [". ", "; "].into_iter().filter_map(|stop| outcome.find(stop)).min().unwrap_or(outcome.len());
    let room = 120usize.saturating_sub(head.chars().count() + tail.chars().count() + 3);
    let clause = short(outcome[..end].trim_end_matches('.'), room);
    if clause.is_empty() {
        format!("{head}{tail}")
    } else {
        format!("{head} · {clause}{tail}")
    }
}

pub(crate) fn fired_reminder(row: &cas_store::QueuedPrompt) -> bool {
    row.origin == Some(cas_store::QueueOrigin::Daemon)
        && cas_store::parse_reminder_delivery_id(&row.prompt).is_some()
}

/// The hook's compact rendering: typed wakes become their wake line; legacy
/// untyped mail keeps its body.
pub(crate) fn wake(row: &cas_store::QueuedPrompt) -> Option<String> {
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

/// Wire the snapshot and wake decisions to the hook, daemon and MCP services.
pub(crate) mod host {
    use super::{
        Path, Snapshot, harness_policy, is_shown_whole, render_snapshot, reset_receipt,
        surface_result, unavailable,
    };
    use crate::hooks::handlers::handlers_middle::factory_inbox::{
        owns_factory_inbox, wake_named_ids,
    };
    use crate::mcp::tools::core::task::block_hold::answered_blocker_alert;
    use crate::mcp::tools::service::{
        agent_search_system::message::{operator_clock_at, parse_peer_copy},
        factory_ops::worker_transcript_path_for_agent,
    };
    use crate::supervisor_auto_clear;
    use crate::supervisor_message_wakes::{self, BatchFacts, SelectionServices};
    use crate::ui::factory::{
        SUPERVISOR_STALL_REFIRE_SECS,
        daemon::runtime::{
            progress_watchdog::QUIET_SECS,
            prompt_queue_jobs::{job_thread_prompt_queue, job_thread_store},
            queue_and_events::{RowFacts, SUPERVISOR_STARTUP_SOURCE},
        },
    };
    use cas_core::hooks::HookInput;
    use cas_store::QueuedPrompt;
    use cas_types::Agent;
    use chrono::{DateTime, Utc};
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    pub(crate) fn render(root: &Path, session: &str, recipient: &str) -> anyhow::Result<Snapshot> {
        render_snapshot(
            root,
            session,
            recipient,
            &[
                ("supervisor_stalled", SUPERVISOR_STALL_REFIRE_SECS),
                ("progress_stalled", QUIET_SECS),
            ],
            answered_blocker_alert,
        )
    }

    fn clock() -> String {
        operator_clock_at(Utc::now())
    }

    /// cas-7aca: the snapshot text a pane wake carries, or why it is unavailable.
    pub(crate) fn for_pane(root: &Path, session: &str, recipient: &str) -> String {
        super::render(root, session, recipient)
            .map_or_else(unavailable, |snapshot| snapshot.stamped_text(&clock()))
    }

    pub(crate) fn enabled(input: &HookInput) -> bool {
        harness_policy::is_supervisor(input)
            && harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Claude
            && owns_factory_inbox(input)
    }

    pub(crate) fn reset(root: &Path, input: &HookInput) -> Option<String> {
        if !enabled(input) {
            return None;
        }
        let recipient = std::env::var("CAS_AGENT_NAME").unwrap_or_default();
        reset_receipt(root, &input.session_id, &recipient)
    }

    pub(crate) fn surface(root: &Path, input: &HookInput) -> Option<String> {
        if !enabled(input) {
            return None;
        }
        surface_result(root, &input.session_id, super::render, clock)
            .unwrap_or_else(|error| Some(unavailable(error)))
    }

    pub(crate) fn shown_whole(row: &QueuedPrompt) -> bool {
        is_shown_whole(
            row,
            &[SUPERVISOR_STARTUP_SOURCE, supervisor_auto_clear::SOURCE],
        )
    }

    fn is_peer_copy(prompt: &str) -> bool {
        parse_peer_copy(prompt).is_some()
    }

    pub(crate) fn wake_db(cas: &Path) -> anyhow::Result<Arc<Mutex<Connection>>> {
        job_thread_store(
            "supervisor_message_wakes",
            cas,
            supervisor_message_wakes::open_ledger,
        )
    }

    pub(crate) fn record_wake(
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

    pub(crate) fn record_wake_started(
        cas: &Path,
        lead: i64,
        recipient: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        supervisor_message_wakes::record_started_in(wake_db(cas)?.as_ref(), lead, recipient, at)
    }

    impl BatchFacts for HashMap<i64, RowFacts> {
        fn can_batch(&self, id: i64) -> bool {
            self.get(&id).is_some_and(|fact| {
                fact.assignment_stale.is_none()
                    && fact.deferred_inbox.is_none()
                    && fact.lifecycle_task.is_none()
                    && fact.merge_request.is_none()
            })
        }

        fn set_senders(&mut self, id: i64, senders: Vec<String>) {
            self.entry(id).or_default().message_senders = senders;
        }

        fn set_batch(&mut self, id: i64, passengers: Vec<QueuedPrompt>, senders: Vec<String>) {
            let fact = self.get_mut(&id).unwrap();
            fact.message_batch = passengers;
            fact.message_senders = senders;
        }
    }

    pub(crate) fn schedule_wakes(
        cas: &Path,
        session: &str,
        supervisor: &str,
        agents: &[Agent],
        rows: &mut Vec<QueuedPrompt>,
        facts: &mut HashMap<i64, RowFacts>,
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
                open_queue: job_thread_prompt_queue,
                open_ledger: wake_db,
                is_peer_copy,
            },
        )
    }

    pub(crate) fn retain_wake_senders(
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
            is_peer_copy,
        );
    }

    pub(crate) fn report_wakes(cas: &Path, recipient: &str) -> anyhow::Result<String> {
        supervisor_message_wakes::collect_report(
            cas,
            recipient,
            wake_db(cas)?,
            worker_transcript_path_for_agent,
            wake_named_ids,
        )
    }
}

#[cfg(test)]
#[path = "../tests/supervisor_state/state_snapshot.rs"]
mod tests;
