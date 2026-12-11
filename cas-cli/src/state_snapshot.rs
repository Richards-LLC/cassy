use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::hooks::HookInput;
use crate::types::{AgentRole, AgentStatus, TaskStatus};

pub(crate) struct Snapshot {
    pub text: String,
    pub hash: String,
}

impl Snapshot {
    fn stamped_text(self) -> String {
        let clock = crate::mcp::tools::service::agent_search_system::message::operator_clock_at(chrono::Utc::now());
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

fn restated_stall(prompt: &str, age: chrono::Duration) -> bool {
    use crate::ui::factory::{SUPERVISOR_STALL_REFIRE_SECS, daemon::runtime::progress_watchdog::QUIET_SECS};
    [("supervisor_stalled", SUPERVISOR_STALL_REFIRE_SECS), ("progress_stalled", QUIET_SECS)]
        .into_iter()
        .any(|(kind, window)| prompt.starts_with(&format!("<worker-attention kind=\"{kind}\"")) && age.num_seconds() > window)
}

/// The supervisor's one-block state. It never shows the supervisor its own
/// context fill: it announced the figure instead of acting, and the daemon
/// clears it at the idle boundary (`supervisor_auto_clear`).
pub(crate) fn render(
    root: &Path,
    session: &str,
    recipient: &str,
) -> anyhow::Result<Snapshot> {
    let db = Connection::open_with_flags(root.join("cas.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(50))?;
    let queue = crate::store::open_prompt_queue_store(root)?;
    let tasks = crate::store::open_task_store_local(root)?;
    let all_tasks = tasks.list(None)?;
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let own = agents
        .iter()
        .find(|agent| agent.name == recipient && agent.factory_session.as_deref() == Some(session));
    let aliases = crate::harness_policy::inbox_aliases(recipient, true);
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
                || restated_stall(&row.prompt, chrono::Utc::now() - row.created_at)
                || crate::mcp::tools::core::task::block_hold::answered_blocker_alert(root, &row)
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

/// cas-7aca: the snapshot text a pane wake carries, or why it is unavailable.
pub(crate) fn for_pane(root: &Path, session: &str, recipient: &str) -> String {
    render(root, session, recipient).map_or_else(unavailable, Snapshot::stamped_text)
}

pub(crate) fn reset(root: &Path, input: &HookInput) -> Option<String> {
    if !enabled(input) {
        return None;
    }
    let recipient = std::env::var("CAS_AGENT_NAME").unwrap_or_default();
    let path = receipt_path(root, &input.session_id, &recipient);
    let _ = fs::remove_file(&path);
    fs::write(reset_path(root, &path), uuid::Uuid::new_v4().to_string())
        .context("reset_write")
        .err()
        .map(unavailable)
}

pub(crate) fn enabled(input: &HookInput) -> bool {
    crate::harness_policy::is_supervisor(input)
        && crate::harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Claude
        && crate::hooks::handlers::handlers_middle::factory_inbox::owns_factory_inbox(input)
}

pub(crate) fn surface(root: &Path, input: &HookInput) -> Option<String> {
    if !enabled(input) {
        return None;
    }
    surface_result(root, input).unwrap_or_else(|error| Some(unavailable(error)))
}

fn surface_result(root: &Path, input: &HookInput) -> anyhow::Result<Option<String>> {
    let recipient = std::env::var("CAS_AGENT_NAME").context("recipient")?;
    let session = std::env::var("CAS_FACTORY_SESSION").context("session")?;
    let snapshot = render(root, &session, &recipient).context("snapshot_render")?;
    let path = receipt_path(root, &input.session_id, &recipient);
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
    Ok(Some(snapshot.stamped_text()))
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
pub(crate) fn shown_whole(row: &cas_store::QueuedPrompt) -> bool {
    let session_brief = [
        crate::ui::factory::daemon::runtime::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
        crate::supervisor_auto_clear::SOURCE,
    ]
    .contains(&row.source.as_str());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox;
    use cas_store::QueueOrigin;

    fn input(event: &str) -> HookInput {
        serde_json::from_value(serde_json::json!({
            "session_id": "snapshot-session", "hook_event_name": event,
            "agent_role": "supervisor", "agent_id": "supervisor@snapshot-factory",
            "prompt": "continue", "cwd": "/tmp", "tool_name": "Bash"
        }))
        .unwrap()
    }

    fn env(root: &Path) -> crate::test_support::TestEnvGuard {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_ROOT", root);
        env.set("CAS_AGENT_NAME", "snapshot-supervisor");
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_FACTORY_SESSION", "snapshot-factory");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
        env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
        env
    }

    fn snapshot_part(text: &str) -> &str {
        let start = text.find("<cas-state>").expect("state block");
        &text[start..text[start..].find("</cas-state>").unwrap() + start + "</cas-state>".len()]
    }

    fn snapshot_fields(text: &str) -> &str {
        let mut lines = snapshot_part(text).splitn(3, '\n');
        let _ = lines.next();
        let stamp = lines.next().unwrap().trim_matches(['[', ']']);
        let (time, _) = stamp.rsplit_once(' ').unwrap();
        assert!(chrono::NaiveTime::parse_from_str(time, "%I:%M %p").is_ok());
        lines.next().unwrap()
    }

    #[test]
    fn claude_snapshot_is_bounded_shared_and_reset_after_start_compaction_clear() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        for n in 0..40 {
            queue
                .enqueue_with_session(
                    "worker",
                    "supervisor",
                    &crate::supervisor_message_wakes::attach_waking_kind(
                        &format!("{n} {}", "界".repeat(500)),
                        "ask",
                    ),
                    "snapshot-factory",
                )
                .unwrap();
        }
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut held =
            crate::types::Task::new("cas-snapshot-merge".into(), "conflict fixture".into());
        held.status = TaskStatus::AwaitingMerge;
        held.deliverables.merge_conflicted = true;
        tasks.add(&held).unwrap();
        let mut train =
            crate::types::Task::new("cas-snapshot-train".into(), "train fixture".into());
        train.task_type = crate::types::TaskType::Epic;
        train.labels.push("release-train".into());
        tasks.add(&train).unwrap();
        let mut worker = crate::types::Agent::new_with_role(
            "snapshot-worker-id".into(),
            "snapshot-worker".into(),
            AgentRole::Worker,
        );
        worker.factory_session = Some("snapshot-factory".into());
        worker.active_tasks = 1;
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&worker)
            .unwrap();
        let red = queue.enqueue_with_session("lifecycle-wake:ci-red-run:factory/snapshot:head", "supervisor",
            "<ci-red-run branch=\"factory/snapshot\" head_sha=\"abc\" run_id=\"42\">fixture</ci-red-run>", "snapshot-factory").unwrap();
        Connection::open(root.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
                params![
                    (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339(),
                    red
                ],
            )
            .unwrap();
        let reminder = crate::store::open_reminder_store(&root)
            .unwrap()
            .create_with_scope(
                "snapshot-supervisor",
                None,
                "watch merge",
                cas_store::ReminderTriggerType::Event,
                None,
                Some("task_completed"),
                Some(&serde_json::json!({"task_id":held.id})),
                0,
                Some("snapshot-factory"),
                None,
                false,
                None,
            )
            .unwrap();
        let transcript = temp.path().join("snapshot.jsonl");
        fs::write(&transcript, "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":125000}}}\n").unwrap();
        let mut prompt = input("UserPromptSubmit");
        prompt.transcript_path = Some(transcript.display().to_string());
        let first = surface_factory_inbox(Some(&root), &prompt).unwrap();
        let snapshot = snapshot_part(&first);
        assert!(snapshot.chars().count() <= 1000);
        assert!(snapshot.contains(&held.id));
        assert!(!snapshot.contains(&train.id));
        assert!(
            snapshot
                .lines()
                .find(|line| line.starts_with("ci:"))
                .unwrap()
                .contains(&format!("msg {red}"))
        );
        assert_eq!(
            snapshot
                .lines()
                .find(|line| line.starts_with("workers:"))
                .unwrap()
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>(),
            ["1", "0", "0", "0"]
        );
        assert_eq!(
            snapshot_fields(snapshot).lines().filter(|line| line.contains(':')).count(),
            6
        );
        let again = surface_factory_inbox(Some(&root), &prompt);
        assert!(!again.as_deref().unwrap_or("").contains("<cas-state>"));
        assert!(
            snapshot
                .lines()
                .find(|line| line.starts_with("next:"))
                .unwrap()
                .contains(&format!("reminder {reminder}"))
        );
        // The transcript above carries 225K of input, which the snapshot must not echo.
        assert!(!snapshot.lines().any(|line| line.starts_with("context:")));
        let mut tool = input("PostToolUse");
        tool.transcript_path = Some(transcript.display().to_string());
        assert!(
            !crate::hooks::turn_context::fallback_context(&root, &tool)
                .as_deref()
                .unwrap_or("")
                .contains("<cas-state>")
        );
        for source in ["startup", "compact", "clear"] {
            let start: HookInput = serde_json::from_value(serde_json::json!({
                "session_id": "snapshot-session", "hook_event_name": "SessionStart",
                "agent_role": "supervisor", "source": source
            }))
            .unwrap();
            crate::hooks::handle_session_start(&start, Some(&root)).unwrap();
            let fallback = crate::hooks::turn_context::fallback_context(&root, &tool).unwrap();
            assert_eq!(snapshot_fields(&fallback), snapshot_fields(snapshot));
            assert!(surface(&root, &tool).is_none());
        }
        let compact = input("PreCompact");
        crate::hooks::handle_pre_compact(&compact, Some(&root)).unwrap();
        assert_eq!(snapshot_fields(&surface(&root, &tool).unwrap()), snapshot_fields(snapshot));
        let child: HookInput = serde_json::from_value(serde_json::json!({
            "session_id":"snapshot-session", "agent_role":"supervisor", "agent_id":"child-hex"
        }))
        .unwrap();
        let old = OpenOptions::new()
            .write(true)
            .open(receipt_path(&root, &tool.session_id, "snapshot-supervisor"))
            .unwrap();
        old.try_lock_exclusive().unwrap();
        assert!(reset(&root, &tool).is_none());
        assert!(surface(&root, &child).is_none());
        assert!(surface(&root, &tool).is_some());
        let mut delivered =
            crate::types::Task::new("cas-snapshot-delivered".into(), "delivered fixture".into());
        delivered.branch = Some("factory/snapshot".into());
        delivered.deliverables.factory_branch_anchor = Some("abc".into());
        delivered.status = TaskStatus::Closed;
        delivered.closed_at = Some(chrono::Utc::now());
        tasks.add(&delivered).unwrap();
        let resolved = surface(&root, &tool).unwrap();
        assert!(
            !resolved
                .lines()
                .find(|line| line.starts_with("ci:"))
                .unwrap()
                .contains(&format!("msg {red}"))
        );
    }

    #[test]
    fn state_snapshot_errors_are_visible_and_failed_unlink_still_resets() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let hook = input("PostToolUse");
        assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
        assert!(surface(&root, &hook).is_none());
        let path = receipt_path(&root, &hook.session_id, "snapshot-supervisor");
        let previous = fs::read_to_string(&path).unwrap();
        let lock = OpenOptions::new().write(true).open(&path).unwrap();
        lock.try_lock_exclusive().unwrap();
        let error = crate::hooks::turn_context::fallback_context(&root, &hook).unwrap();
        assert!(error.contains("receipt_lock"));
        drop(lock);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(reset(&root, &hook).is_none());
        assert!(surface(&root, &hook).unwrap().contains("receipt_open"));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, &previous).unwrap();
        assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
        assert!(surface(&root, &hook).is_none());
        let current = fs::read_to_string(&path).unwrap();
        fs::write(&path, [0xff]).unwrap();
        assert!(surface(&root, &hook).unwrap().contains("receipt_read"));
        fs::write(&path, &current).unwrap();
        let marker = reset_path(&root, &path);
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        let compact = input("PreCompact");
        let output =
            serde_json::to_value(crate::hooks::handle_pre_compact(&compact, Some(&root)).unwrap())
                .unwrap();
        assert!(output.to_string().contains("reset_write"));
        assert!(surface(&root, &hook).unwrap().contains("reset_read"));
        fs::remove_dir(&marker).unwrap();
        assert!(surface(&root, &hook).unwrap().starts_with("<cas-state>"));
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut held =
            crate::types::Task::new("cas-invalid-merge-state".into(), "held merge".into());
        held.status = TaskStatus::AwaitingMerge;
        tasks.add(&held).unwrap();
        Connection::open(root.join("cas.db")).unwrap().execute("INSERT INTO task_execution_states(task_id,state,updated_at) VALUES (?1,'invalid-json',CURRENT_TIMESTAMP)", [&held.id]).unwrap();
        let snapshot = surface(&root, &hook).unwrap();
        let merge = snapshot
            .lines()
            .find(|line| line.starts_with("merge:"))
            .unwrap();
        assert!(merge.contains("merge_state_read"));
        assert!(merge.len() > "merge:".len());
        assert!(surface(&root, &hook).is_none());
        let db = root.join("cas.db");
        fs::rename(&db, root.join("cas.db.saved")).unwrap();
        assert!(surface(&root, &hook).unwrap().contains("snapshot_render"));
    }

    #[test]
    fn asks_survive_surfacing_until_reply_or_task_action_and_operator_blockers_stay_whole() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let ask = queue
            .enqueue_with_session(
                "worker",
                "supervisor",
                &crate::supervisor_message_wakes::attach_waking_kind("choose retry", "ask"),
                "snapshot-factory",
            )
            .unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut task =
            crate::types::Task::new("cas-snapshot-blocked".into(), "blocked fixture".into());
        task.status = TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        let blocker_body = "BLOCKER PAYLOAD: retain every byte";
        let blocker = crate::prompt_revalidation::attach_blocker_envelope(
            blocker_body,
            "worker",
            Some(&task.id),
        );
        let blocker_id = queue
            .enqueue_with_session("worker", "supervisor", &blocker, "snapshot-factory")
            .unwrap();
        let operator_body = "OPERATOR PAYLOAD: retain every byte";
        queue
            .enqueue_urgent_with_outcome(
                "phone",
                "supervisor",
                operator_body,
                Some("snapshot-factory"),
                None,
                None,
                false,
                Some(&QueueOrigin::PairedDevice {
                    device_id: "phone".into(),
                }),
            )
            .unwrap();
        let prompt = input("UserPromptSubmit");
        let before =
            render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert!(
            before.text.contains(&format!("msg {ask},")),
            "{}",
            before.text
        );
        assert!(
            before.text.contains(&format!("msg {blocker_id},")),
            "{}",
            before.text
        );
        let surfaced = surface_factory_inbox(Some(&root), &prompt).unwrap();
        assert!(surfaced.contains(operator_body));
        assert!(surfaced.contains(&blocker));
        assert!(surfaced.contains(&format!("(msg {ask})")));
        assert!(!surfaced.contains("choose retry"));
        let after =
            render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert_eq!(
            before.hash, after.hash,
            "a display receipt cannot answer an ask"
        );
        let reply = queue
            .enqueue_with_session("supervisor", "worker", "use retry=3", "snapshot-factory")
            .unwrap();
        queue
            .acknowledge_for_recipients(ask, &["supervisor".into()], Some(reply))
            .unwrap();
        let answered =
            render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert_ne!(answered.hash, before.hash);
        assert!(!answered.text.contains(&format!("msg {ask},")));
        task.status = TaskStatus::Blocked;
        tasks.update(&task).unwrap();
        task.status = TaskStatus::InProgress;
        tasks.update(&task).unwrap();
        let resumed =
            render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert_ne!(resumed.hash, answered.hash);
        assert!(resumed.text.lines().any(|line| line == "asks: none"));
        let stop: HookInput = serde_json::from_value(serde_json::json!({
            "session_id":"snapshot-session", "hook_event_name":"Stop", "agent_role":"supervisor", "stop_hook_active":true
        })).unwrap();
        let output = crate::hooks::handle_stop(&stop, Some(&root)).unwrap();
        assert!(output.system_message.is_none());
        assert!(resumed.text.lines().any(|line| line == "next: none"));
        let db = Connection::open(root.join("cas.db")).unwrap();
        let stalls = [6 * 60, 1].map(|minutes: i64| {
            let stall = crate::prompt_revalidation::attach_blocker_envelope(
                &format!("<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"{minutes}\">\nSupervisor actionable-idle for 10m.\n</worker-attention>"),
                "ready work", None,
            );
            let id = queue.enqueue_with_session("lifecycle-wake:worker-attention", "supervisor", &stall, "snapshot-factory").unwrap();
            db.execute("UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
                params![(chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339(), id]).unwrap();
            id
        });
        let stalled = render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert!(!stalled.text.contains(&format!("msg {},", stalls[0])), "{}", stalled.text);
        assert!(stalled.text.contains(&format!("msg {},", stalls[1])), "{}", stalled.text);
        crate::supervisor_notices::enqueue(
            &root,
            &crate::supervisor_notices::Recipient {
                id: "snapshot-supervisor-id".into(),
                name: "snapshot-supervisor".into(),
                session: Some("snapshot-factory".into()),
            },
            "blocker",
            "producer blocker notice",
            "snapshot-notice-blocker",
        )
        .unwrap();
        let notice: i64 = db.query_row("SELECT id FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' ORDER BY id DESC LIMIT 1", [], |row| row.get(0)).unwrap();
        let outstanding =
            render(&root, "snapshot-factory", "snapshot-supervisor").unwrap();
        assert!(
            outstanding.text.contains(&format!("msg {notice},")),
            "{}",
            outstanding.text
        );
        let notice_body = queue.queued_prompt(notice).unwrap().unwrap().prompt;
        assert!(
            surface_factory_inbox(Some(&root), &prompt)
                .unwrap()
                .contains(&notice_body)
        );
        let notice_reply = queue
            .enqueue_with_session(
                "snapshot-supervisor",
                "worker",
                "resolved",
                "snapshot-factory",
            )
            .unwrap();
        queue
            .acknowledge_for_recipients(notice, &["snapshot-supervisor".into()], Some(notice_reply))
            .unwrap();
        let mut sender = crate::types::Agent::new_with_role(
            "snapshot-supervisor-id".into(),
            "snapshot-supervisor".into(),
            AgentRole::Supervisor,
        );
        sender.factory_session = Some("snapshot-factory".into());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&sender)
            .unwrap();
        let mut worker = crate::types::Agent::new_with_role(
            "snapshot-worker-id".into(),
            "snapshot-worker".into(),
            AgentRole::Worker,
        );
        worker.factory_session = Some("snapshot-factory".into());
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&worker).unwrap();
        task.status = TaskStatus::Blocked;
        tasks.update(&task).unwrap();
        let supervisor_queue = crate::store::open_supervisor_queue_store(&root).unwrap();
        use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
            LifecycleTransition, emit_task_lifecycle_transition,
        };
        emit_task_lifecycle_transition(
            supervisor_queue.as_ref(),
            Some(queue.as_ref()),
            agents.as_ref(),
            &task.id,
            &task.title,
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            &worker.name,
            Some("fixture blocker"),
            LifecycleTransition::Blocked,
            &task.updated_at.to_rfc3339(),
        )
        .unwrap();
        let relay = queue
            .peek_all(30)
            .unwrap()
            .into_iter()
            .find(|row| cas_types::parse_lifecycle_envelope(&row.prompt).is_some())
            .unwrap();
        assert_eq!(relay.origin, Some(QueueOrigin::Daemon));
        let shown = surface_factory_inbox(Some(&root), &prompt).unwrap();
        assert!(shown.contains(&relay.prompt));
        assert!(
            render(&root, "snapshot-factory", "snapshot-supervisor")
                .unwrap()
                .text
                .contains(&format!("msg {},", relay.id))
        );
        queue
            .acknowledge_for_recipients(
                relay.id,
                &["snapshot-supervisor".into()],
                Some(notice_reply),
            )
            .unwrap();
        task.status = TaskStatus::InProgress;
        tasks.update(&task).unwrap();
        let peer = crate::cloud::peer_mailbox::PeerEnvelope {
            id: "cloud-ask-snapshot".into(),
            sender_name: "remote-peer".into(),
            sender_agent_id: "remote-peer-id".into(),
            machine: "other-machine".into(),
            session: Some("remote-session".into()),
            repo: "fixture-repo".into(),
            in_reply_to: None,
            kind: Some(crate::cloud::peer_mailbox::PeerMessageKind::Ask),
            scope: crate::cloud::peer_mailbox::PeerScope::Project,
            user: None,
        };
        let id = queue
            .enqueue_with_session(
                "peer:remote-peer@other-machine",
                "snapshot-supervisor",
                &crate::cloud::peer_mailbox::render_envelope(&peer),
                "snapshot-factory",
            )
            .unwrap();
        queue.ack(id).unwrap();
        assert!(
            render(&root, "snapshot-factory", "snapshot-supervisor")
                .unwrap()
                .text
                .contains(&format!("msg {id},"))
        );
        let message = crate::cloud::peer_mailbox::PeerSend {
            project_id: "fixture-project-id".into(),
            sender_agent_id: sender.id.clone(),
            recipient_agent_id: peer.sender_agent_id.clone(),
            body: "use retry=3".into(),
            summary: Some("retry answer".into()),
            in_reply_to: Some(peer.id.clone()),
            dedupe_key: "snapshot-peer-answer".into(),
            scope: crate::cloud::peer_mailbox::PeerScope::Project,
            recipient_project_id: None,
        };
        let outbox =
            crate::cloud::peer_mailbox::enqueue_notice(&root, message.clone(), &peer.sender_name)
                .unwrap();
        let payload: String = db
            .query_row(
                "SELECT payload FROM peer_message_outbox WHERE id=?1",
                [outbox],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<crate::cloud::peer_mailbox::PeerSend>(&payload).unwrap(),
            message
        );
        assert!(
            render(&root, "snapshot-factory", "snapshot-supervisor")
                .unwrap()
                .text
                .contains(&format!("msg {id},"))
        );
        let receipt = crate::cloud::peer_mailbox::SendReceipt {
            id: "cloud-answer-snapshot".into(),
            status: "queued".into(),
        };
        db.execute(
            "UPDATE peer_message_outbox SET state='sent', attempts=1, cloud_id=?2, last_error=NULL, next_attempt_at=?3 WHERE id=?1 AND state='pending'",
            params![outbox, receipt.id, chrono::Utc::now().timestamp() + 120],
        ).unwrap();
        assert!(
            !render(&root, "snapshot-factory", "snapshot-supervisor")
                .unwrap()
                .text
                .contains(&format!("msg {id},"))
        );

        // cas-b0e7a: the state line lists live facts only. An explicit ack
        // without a reply settles an ask; an ask on a live task stays.
        let state = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
        let ask_line = |text: &str| {
            text.lines()
                .find(|line| line.starts_with("asks:"))
                .unwrap()
                .to_string()
        };
        let enqueue_ask = |body: &str| {
            queue
                .enqueue_with_session(
                    "worker",
                    "supervisor",
                    &crate::supervisor_message_wakes::attach_waking_kind(body, "ask"),
                    "snapshot-factory",
                )
                .unwrap()
        };
        let acked_only = enqueue_ask("acked without a reply");
        let unanswered = enqueue_ask("nobody has answered this");
        let shown = ask_line(&state());
        assert!(shown.contains(&format!("msg {acked_only},")), "{shown}");
        assert!(shown.contains(&format!("msg {unanswered},")), "{shown}");
        queue
            .acknowledge_for_recipients(acked_only, &["supervisor".into()], None)
            .unwrap();
        let shown = ask_line(&state());
        assert!(!shown.contains(&format!("msg {acked_only},")), "{shown}");
        assert!(shown.contains(&format!("msg {unanswered},")), "{shown}");

        // A cancelled task emits no started/completed event, so only its
        // terminal status can settle the blocked relay about it.
        let emit_blocked = |fixture: &crate::types::Task| -> i64 {
            emit_task_lifecycle_transition(
                supervisor_queue.as_ref(),
                Some(queue.as_ref()),
                agents.as_ref(),
                &fixture.id,
                &fixture.title,
                TaskStatus::InProgress,
                TaskStatus::Blocked,
                &worker.name,
                Some("fixture blocker"),
                LifecycleTransition::Blocked,
                &fixture.updated_at.to_rfc3339(),
            )
            .unwrap();
            queue
                .peek_all(100)
                .unwrap()
                .into_iter()
                .find(|row| {
                    cas_types::parse_lifecycle_envelope(&row.prompt)
                        .is_some_and(|event| event.task_id == fixture.id)
                })
                .unwrap()
                .id
        };
        let mut cancelled =
            crate::types::Task::new("cas-snapshot-cancelled".into(), "cancelled fixture".into());
        cancelled.status = TaskStatus::Blocked;
        tasks.add(&cancelled).unwrap();
        let mut live = crate::types::Task::new("cas-snapshot-live".into(), "live fixture".into());
        live.status = TaskStatus::Blocked;
        tasks.add(&live).unwrap();
        let cancelled_relay = emit_blocked(&cancelled);
        let live_relay = emit_blocked(&live);
        let shown = ask_line(&state());
        for id in [unanswered, cancelled_relay, live_relay] {
            assert!(shown.contains(&format!("msg {id},")), "{shown}");
        }
        cancelled.status = TaskStatus::Cancelled;
        tasks.update(&cancelled).unwrap();
        let shown = ask_line(&state());
        assert!(
            !shown.contains(&format!("msg {cancelled_relay},")),
            "{shown}"
        );
        for id in [unanswered, live_relay] {
            assert!(shown.contains(&format!("msg {id},")), "{shown}");
        }

        // "Changes requested" holds only at the rejected tip; a re-park at a
        // new tip leaves the flag behind but not the merge row.
        let merge_line = |text: &str| {
            text.lines()
                .find(|line| line.starts_with("merge:"))
                .unwrap()
                .to_string()
        };
        let mut repaired =
            crate::types::Task::new("cas-snapshot-repair".into(), "repair fixture".into());
        repaired.status = TaskStatus::AwaitingMerge;
        repaired.deliverables.factory_branch_anchor = Some("rejected-tip".into());
        repaired.deliverables.premerge_repair = Some(cas_types::PremergeRepair {
            dispatch_id: "vd-fixture".into(),
            rejected_anchor: "rejected-tip".into(),
            repair_cycle: 1,
            acceptance: None,
        });
        tasks.add(&repaired).unwrap();
        assert!(merge_line(&state()).contains(&repaired.id));
        repaired.deliverables.factory_branch_anchor = Some("repaired-tip".into());
        tasks.update(&repaired).unwrap();
        assert!(!merge_line(&state()).contains(&repaired.id));
    }

    /// cas-582dd: the daemon types only a wake line for a peer supervisor's
    /// reply (untyped, daemon-admitted). The turn-start hook must still put
    /// the reply's body in front of the supervisor; it used to treat the wake
    /// line as the whole message, receipt the row, and drop the body.
    #[test]
    fn peer_answer_woken_by_its_wake_line_surfaces_its_body() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let body = "I set factory.supervisor_wake_input_budget = 500000 on soundwave";
        let prompt = format!(
            "<cas-peer-message v=\"1\" id=\"43a0bfeb\" from=\"agile-hawk-33\" from_agent=\"a1\" \
             machine=\"soundwave\" repo=\"cas-src\" in_reply_to=\"db4ae45a\" kind=\"answer\" scope=\"user\"/>\n\
             Supervisor agile-hawk-33@soundwave of another project of your account.\n\n{body}"
        );
        let id = match queue
            .enqueue_idempotent(
                "peer:agile-hawk-33@soundwave",
                "snapshot-supervisor",
                &prompt,
                Some("snapshot-factory"),
                Some("peer agile-hawk-33@soundwave: Done"),
                None,
                "peer:43a0bfeb",
                Some(&QueueOrigin::Daemon),
            )
            .unwrap()
        {
            cas_store::EnqueueIdempotentResult::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let row = queue.peek_all(10).unwrap().into_iter().find(|row| row.id == id).unwrap();
        let mut hook = input("UserPromptSubmit");
        hook.user_prompt = Some(wake_line(&row));
        let surfaced = surface_factory_inbox(Some(&root), &hook).unwrap_or_default();
        assert!(surfaced.contains(body), "{surfaced}");
    }

    #[test]
    fn an_automatic_merge_hold_stays_in_state_and_the_inbox_while_a_refusal_wakes() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let mut supervisor = crate::types::Agent::new_with_role(
            "snapshot-supervisor-id".into(),
            "snapshot-supervisor".into(),
            AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("snapshot-factory".into());
        crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
        let mut task = crate::types::Task::new("cas-held-merge".into(), "held merge fixture".into());
        task.status = TaskStatus::AwaitingMerge;
        crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
        let kinds = || -> Vec<Option<String>> {
            let db = Connection::open(root.join("cas.db")).unwrap();
            let mut statement = db
                .prepare("SELECT kind FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' ORDER BY id")
                .unwrap();
            let rows: Vec<Option<String>> = statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows
        };
        let publish = |detail: &str, no_action: bool| {
            crate::supervisor_notices::publish_merge_outcome(
                &root,
                Some("snapshot-supervisor"),
                detail,
                "cas-held-merge:tip:awaiting_merge",
                serde_json::json!({"task_id":"cas-held-merge","task_status":"awaiting_merge","no_action":no_action}),
            )
            .unwrap();
        };
        let hook = input("UserPromptSubmit");
        assert!(!snapshot_part(&surface_factory_inbox(Some(&root), &hook).unwrap()).contains(&task.id));

        publish("Merge held for factory/held; the merge continues automatically.", true);
        assert_eq!(kinds(), vec![Some("state".to_string())]);
        let polled = queue.poll_unseen_for_recipient("snapshot-supervisor", Some("snapshot-factory"), 10).unwrap();
        assert!(polled.iter().any(|row| row.prompt.contains("continues automatically")), "{polled:?}");
        let bar = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
        assert!(!bar().contains("held, continues automatically"), "no dispatch or retry stands behind the hold: {}", bar());
        let retry = root.join("merge-ci-retries").join("cas-held-merge.json");
        std::fs::create_dir_all(retry.parent().unwrap()).unwrap();
        std::fs::write(&retry, "{}").unwrap();
        assert!(bar().contains("cas-held-merge held, continues automatically"), "{}", bar());
        std::fs::remove_file(&retry).unwrap();
        assert!(!bar().contains("held, continues automatically"), "{}", bar());
        cas_store::create_verification_dispatch_bound(
            &root, &task.id, "snapshot-supervisor-id", "snapshot-supervisor-id",
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let held = surface_factory_inbox(Some(&root), &hook).unwrap();
        assert!(snapshot_part(&held).contains("cas-held-merge held, continues automatically"), "{held}");

        publish("Merge refused for factory/held; resolve the refusal.", false);
        assert_eq!(kinds(), vec![Some("state".to_string()), None]);
        let refused = surface_factory_inbox(Some(&root), &hook).unwrap();
        assert!(!snapshot_part(&refused).contains("held, continues automatically"), "{refused}");
    }

    #[test]
    fn an_unchanged_watchdog_repeat_shows_in_state_until_its_message_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let send = |target: &str, session: &str, text: &str| {
            queue.enqueue_with_session("worker", target, text, session).unwrap()
        };
        for n in 0..1001 {
            send("snapshot-supervisor", "snapshot-factory", &format!("earlier unread {n}"));
        }
        let older = send("snapshot-supervisor", "snapshot-factory", "please read");
        let newer = send("snapshot-supervisor", "snapshot-factory", "please read");
        let other_recipient = send("snapshot-worker", "snapshot-factory", "please read");
        let other_session = send("snapshot-supervisor", "other-factory", "please read");
        for (id, target, session) in [
            (older, "snapshot-supervisor", "snapshot-factory"),
            (newer, "snapshot-supervisor", "snapshot-factory"),
            (other_recipient, "snapshot-worker", "snapshot-factory"),
            (other_session, "snapshot-supervisor", "other-factory"),
        ] {
            queue
                .enqueue_idempotent(
                    "delivery-watchdog-unchanged",
                    target,
                    &format!("Delivery watchdog: message {id} is still unread."),
                    Some(session),
                    None,
                    None,
                    &format!("delivery-watchdog-unchanged:{id}"),
                    Some(&QueueOrigin::Daemon),
                )
                .unwrap();
        }
        let state = || render(&root, "snapshot-factory", "snapshot-supervisor").unwrap().text;
        let both = format!("watchdog: 2 unread, unchanged · oldest msg {older}");
        assert!(state().contains(&both), "{}", state());

        let read = |id: i64| {
            queue
                .poll_named_for_recipient("snapshot-supervisor", Some("snapshot-factory"), &[id])
                .unwrap()
        };
        assert_eq!(read(older).len(), 1);
        let one = format!("watchdog: 1 unread, unchanged · oldest msg {newer}");
        assert!(state().contains(&one), "{}", state());

        assert_eq!(read(newer).len(), 1);
        assert!(!state().contains("watchdog:"), "{}", state());
    }

    #[test]
    fn notice_wake_line_names_kind_and_task_within_the_cap() {
        let temp = tempfile::tempdir().unwrap();
        let _env = env(temp.path());
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let recipient = crate::supervisor_notices::Recipient {
            id: "snapshot-supervisor-id".into(),
            name: "snapshot-supervisor".into(),
            session: Some("snapshot-factory".into()),
        };
        let cases = [
            ("merge_outcome", "Task cas-59521 dispatch vdispatch-1: approved; the merge landed automatically.".to_string(), Some("cas-59521")),
            ("premerge_verification", "Task cas-b0e7a dispatch vdispatch-fc985b49d64414bca89fdb1269953a6a: supervisor_call. Resolve this verdict.".to_string(), Some("cas-b0e7a")),
            ("premerge_candidate_ready", format!("Candidate ready for cas-c8ed5 {}", "x".repeat(300)), Some("cas-c8ed5")),
            ("merge_outcome", "Merge refused for factory/zealous-finch-28 (receipt 6fbec103); task status now `closed`.".to_string(), None),
        ];
        for (index, (kind, detail, _)) in cases.iter().enumerate() {
            crate::supervisor_notices::enqueue(&root, &recipient, kind, detail, &format!("notice-wake-{index}")).unwrap();
        }
        let rows: Vec<_> = queue
            .peek_all(50)
            .unwrap()
            .into_iter()
            .filter(|row| row.source.starts_with("supervisor-notice:"))
            .collect();
        assert_eq!(rows.len(), cases.len());
        for (row, (kind, _, task)) in rows.iter().zip(&cases) {
            let line = wake_line(row);
            let head = match task {
                Some(task) => format!("wake: {kind} {task}"),
                None => format!("wake: {kind}"),
            };
            assert_eq!(line.split(" · ").next(), Some(head.as_str()), "{line}");
            assert!(line.chars().count() <= 120, "{line}");
            assert_eq!(
                crate::hooks::handlers::handlers_middle::factory_inbox::wake_line_id(&line),
                Some(row.id),
                "{line}"
            );
        }
    }
}
