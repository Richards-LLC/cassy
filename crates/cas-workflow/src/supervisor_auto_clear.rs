//! Clear a supervisor at an idle boundary under live context pressure. Claude
//! compacts by itself, so its supervisors clear only on a hard context-limit
//! error; [`save_handoff_before_compaction`] saves the same handoff first.
//! GH #1665: cumulative cached re-reads are billing, not prompt occupancy.
//! The latest call's input is compared with `factory.supervisor_context_budget_percent`
//! (default 80) of the model window (Codex rollouts, Grok's `signals.json`, agy's declared
//! model windows; Claude's statusline input, see [`record_harness_window`]). See
//! [`context_budget`] for the optional `factory.supervisor_wake_input_budget` ceiling. A turn at or above
//! [`NEAR_BUDGET_PERCENT`] of that budget clears too: a supervisor that stops
//! just short of the line would otherwise sleep there until something pushes it over.
//!
//! The steps run only when a turn has just ended, no newer turn has started,
//! and nothing is in flight (see [`idle_blockers`]). It is never mid-release.
//!
//! Cassy saves a handoff memory from the session-end lane snapshot
//! (cas-790e): owned epics and tasks, task decision notes (operator approvals
//! first), pending asks, and workers. It writes the full JSON receipt before restarting the pane.
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use cas_store::{PromptQueueStore, QueueOrigin};
use cas_types::{Agent, Entry, EntryType};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::supervisor_continuity::{
    active_objective, clip_text, compact_directions, compact_operator_asks, compact_task_fields,
    encode_bounded_receipt, is_operator_approval, prune_inactive_workers_and_tasks,
};
use crate::worker_lifecycle::Application;

pub trait AutoClearHooks {
    fn worker_states(&self, root: &Path, store: &dyn cas_store::AgentStore, session: Option<&str>, now: DateTime<Utc>)
        -> Result<Vec<(String, &'static str)>, String>;
}

/// A recorded supervisor turn's latest-call occupancy, as auto-clear reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextOccupancy {
    pub input_tokens: u64,
    /// The model's context window, when the harness reports one.
    pub model_context_window: Option<u64>,
}

pub const SOURCE: &str = "supervisor-auto-clear";
/// Maximum time auto-clear defers while an operator ask is unanswered before
/// clearing anyway with the open asks preserved in the handoff receipt.
pub const MAX_OPERATOR_ASK_DEFERRAL_SECS: i64 = 15 * 60;
const ROLE: &str = "supervisor";
/// A turn read back from an old transcript is history, not a wake.
const FRESH_MINUTES: i64 = 30;
const SECTION_CHARS: usize = 1_400;
const RECEIPT_ROWS: usize = 100;
/// Idle and lifecycle notices this old are history; they collapse to one count.
const STALE_NOTICE_MINUTES: i64 = 60;
const STALE_NOTICE_KINDS: [&str; 2] = ["worker_idle", "task_lifecycle"];

fn is_stale_notice(row: &Value) -> bool {
    STALE_NOTICE_KINDS.contains(&row["kind"].as_str().unwrap_or_default())
        && row["age_minutes"].as_i64().is_some_and(|age| age >= STALE_NOTICE_MINUTES)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Phase {
    /// Over budget, waiting for an idle boundary.
    Deferred,
    #[serde(alias = "awaiting_judgement")]
    HandoffSaved,
    #[serde(alias = "clear_queued")]
    RestartQueued { queued_at: DateTime<Utc> },
}

#[derive(Debug, Serialize, Deserialize)]
struct State {
    agent_id: String,
    harness_session: String,
    trigger_tokens: u64,
    /// Old cumulative-budget state must not cause a clear after upgrading.
    #[serde(default)]
    latest_call: bool,
    budget: u64,
    triggered_at: DateTime<Utc>,
    #[serde(default)]
    ask_deferred_since: Option<DateTime<Utc>>,
    #[serde(default)]
    hard_limit: bool,
    #[serde(default)]
    blockers: Vec<String>,
    phase: Phase,
}

/// One newly recorded supervisor turn, as the scanner saw it.
pub struct TurnEnd<'a> {
    pub agent: &'a Agent,
    pub cli: cas_mux::SupervisorCli,
    pub factory_session: &'a str,
    pub harness_session: &'a str,
    pub usage: Option<ContextOccupancy>,
    pub hard_limit: bool,
    pub at: DateTime<Utc>,
    /// A newer turn had already started when the scan stopped reading.
    pub mid_turn: bool,
}

fn state_path(root: &Path, agent_id: &str) -> PathBuf {
    let safe: String = agent_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    root.join(SOURCE).join(format!("{safe}.json"))
}

fn load(root: &Path, agent_id: &str) -> anyhow::Result<Option<State>> {
    match std::fs::read(state_path(root, agent_id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save(root: &Path, state: &State) -> anyhow::Result<()> {
    let path = state_path(root, &state.agent_id);
    let dir = path.parent().context("state path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let temporary = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(temporary.as_file(), state)?;
    temporary.persist(&path)?;
    Ok(())
}

fn clear_state(root: &Path, agent_id: &str) {
    let _ = std::fs::remove_file(state_path(root, agent_id));
}

/// cas-27e3: Claude transcripts carry no context window, so the per-call cap
/// (default 1,000,000) stood in for a 1M window and Claude compacted at ~967k
/// first. Claude's statusline input reports the window; it is kept per session.
fn window_path(root: &Path, harness_session: &str) -> PathBuf {
    let safe: String = harness_session
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    root.join(SOURCE).join("windows").join(safe)
}

/// Best effort: a read-only store only loses the window, not the statusline.
pub fn record_harness_window(root: &Path, harness_session: &str, window: u64) {
    if harness_window(root, harness_session) == Some(window) {
        return;
    }
    let path = window_path(root, harness_session);
    if let Some(dir) = path.parent() && std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::write(path, window.to_string());
    }
}

pub fn harness_window(root: &Path, harness_session: &str) -> Option<u64> {
    std::fs::read_to_string(window_path(root, harness_session)).ok()?.trim().parse().ok()
}

/// GH #2922: `percent` of a known window, so one setting gives ~410K on a
/// 512K model and 800K on a 1M one. An explicit `cap` stays a ceiling and is
/// the budget when the window is unknown; unset, an unknown window uses
/// `DEFAULT_SUPERVISOR_WAKE_INPUT_BUDGET` (300,000).
pub fn context_budget(cap: Option<u64>, percent: u8, window: Option<u64>) -> u64 {
    match window.filter(|window| *window > 0) {
        Some(window) => {
            let share = window.saturating_mul(u64::from(percent)) / 100;
            cap.map_or(share, |cap| cap.min(share))
        }
        None => cap.unwrap_or(crate::config::DEFAULT_SUPERVISOR_WAKE_INPUT_BUDGET),
    }
}

/// A turn at or above this share of the budget is "near" it and clears at the
/// idle boundary like an over-budget one.
const NEAR_BUDGET_PERCENT: u64 = 90;

fn clear_floor(budget: u64) -> u64 {
    budget.saturating_mul(NEAR_BUDGET_PERCENT) / 100
}

fn tokens(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

struct IdleBlockers {
    hard: Vec<String>,
    operator_asks: Vec<String>,
    snapshot: Option<cas_store::SupervisorLaneSnapshot>,
}

fn has_held_lock(dir: &Path, suffix: Option<&str>) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(ext) = suffix
            && !path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(ext))
        {
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else { continue };
        if matches!(fs2::FileExt::try_lock_exclusive(&file), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock) {
            return true;
        }
        let _ = fs2::FileExt::unlock(&file);
    }
    false
}

/// Why this is not an idle boundary. Hard blockers (active merge/release locks,
/// running turn) never time out; unanswered operator asks defer within
/// [`MAX_OPERATOR_ASK_DEFERRAL_SECS`].
fn idle_blockers(
    root: &Path,
    queue: &dyn PromptQueueStore,
    agent: &Agent,
    factory_session: &str,
    hard_limit: bool,
) -> IdleBlockers {
    let mut hard = Vec::new();
    if has_held_lock(&root.join("locks").join("delivery-target"), None) {
        hard.push("a worktree_merge holds a delivery-target lock".to_string());
    }
    if has_held_lock(&root.join("release-reconcile"), Some(".lock")) {
        hard.push("a release reconciliation is in flight".to_string());
    }
    if hard_limit {
        return IdleBlockers { hard, operator_asks: Vec::new(), snapshot: None };
    }
    let mut operator_asks = Vec::new();
    match crate::store::open_reminder_store(root).and_then(|store| Ok(store.list_pending(&agent.id)?)) {
        Ok(reminders) => {
            for reminder in reminders {
                if let Some(ask) = reminder.trigger_filter.as_ref().and_then(|f| f.get("operator_ask")) {
                    operator_asks.push(format!("operator ask #{ask} is unanswered"));
                }
            }
        }
        Err(error) => operator_asks.push(format!("reminders unreadable: {error}")),
    }
    match queue.peek_for_targets(&["supervisor", &agent.name], Some(factory_session), 50) {
        Ok(rows) => {
            if rows.iter().any(|row| matches!(row.origin, Some(QueueOrigin::PairedDevice { .. }))) {
                operator_asks.push("an operator message is waiting for the supervisor".to_string());
            }
        }
        Err(error) => operator_asks.push(format!("queue unreadable: {error}")),
    }
    let mut snapshot = None;
    match cas_store::SqliteAgentStore::open(root)
        .and_then(|store| store.supervisor_lane_snapshot(&agent.id, "automatic context clear"))
    {
        Ok(Some(lane)) => {
            for ask in &lane.operator_asks {
                if ask["answered_at"].is_null() {
                    let id = ask["id"].as_i64().map(|id| format!("#{id}")).unwrap_or_else(|| "open".into());
                    operator_asks.push(format!("unanswered operator ask {id}"));
                }
            }
            snapshot = Some(lane);
        }
        Ok(None) => {}
        Err(error) => operator_asks.push(format!("operator asks unreadable: {error}")),
    }
    IdleBlockers { hard, operator_asks, snapshot }
}

fn section(out: &mut String, label: &str, lines: &[String]) {
    out.push_str(&format!("{label} ({}):\n", lines.len()));
    let mut used = 0;
    for (index, line) in lines.iter().enumerate() {
        if used + line.len() > SECTION_CHARS {
            out.push_str(&format!("- {} more in the receipt\n", lines.len() - index));
            break;
        }
        used += line.len();
        out.push_str(line);
    }
    if lines.is_empty() {
        out.push_str("- none\n");
    }
}

/// Keep auto-clear receipts bounded without changing retirement/recovery evidence.
/// Returns how many stale idle/lifecycle notices were pending; they sort after
/// live rows so truncation drops them first.
fn compact_snapshot(snapshot: &mut cas_store::SupervisorLaneSnapshot, now: DateTime<Utc>) -> usize {
    prune_inactive_workers_and_tasks(snapshot);
    for task in &mut snapshot.tasks {
        compact_task_fields(task);
    }
    compact_operator_asks(&mut snapshot.operator_asks);
    compact_directions(&mut snapshot.directions);
    for row in &mut snapshot.pending {
        let payload: Value = row["payload"].as_str()
            .and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
        let filter: Value = row["trigger_filter"].as_str()
            .and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
        let actor = ["actor", "agent_name", "worker_name", "source"].into_iter()
            .find_map(|key| payload[key].as_str()).or_else(|| row["source"].as_str()).unwrap_or("supervisor");
        let kind = row["kind"].as_str().or_else(|| row["event_type"].as_str())
            .or_else(|| row["trigger_type"].as_str()).unwrap_or("message");
        let task = payload["task_id"].as_str().or_else(|| row["task_id"].as_str())
            .or_else(|| filter["task_id"].as_str()).unwrap_or("none");
        let created = row["created_at"].as_str().and_then(|raw| {
            DateTime::parse_from_rfc3339(raw).map(|at| at.with_timezone(&Utc)).ok()
                .or_else(|| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").ok().map(|at| at.and_utc()))
        });
        let age_minutes = created.map(|at| (now - at).num_minutes().max(0));
        let summary = [payload.get("message"), row.get("prompt"), row.get("message")].into_iter()
            .flatten().find_map(Value::as_str).filter(|text| !text.trim_start().starts_with(['{', '[']))
            .map(|text| clip_text(text, 100)).unwrap_or_default();
        let summary = if row["delivery"] == "uncertain" {
            "Commander delivery uncertain. Check the receipt. Do not replay.".into()
        } else {
            summary
        };
        *row = serde_json::json!({"id":row["id"], "actor":clip_text(actor, 60), "kind":clip_text(kind, 60),
            "task_id":clip_text(task, 80), "age_minutes":age_minutes, "summary":summary});
    }
    let stale_notices = snapshot.pending.iter().filter(|row| is_stale_notice(row)).count();
    snapshot.pending.sort_by_key(is_stale_notice);
    snapshot.tasks.sort_by_key(|task| task["status"].as_str() != Some("awaiting_merge"));
    let omitted = [snapshot.tasks.len().saturating_sub(RECEIPT_ROWS),
        snapshot.workers.len().saturating_sub(RECEIPT_ROWS), snapshot.pending.len().saturating_sub(RECEIPT_ROWS)];
    snapshot.tasks.truncate(RECEIPT_ROWS);
    snapshot.workers.truncate(RECEIPT_ROWS);
    snapshot.pending.truncate(RECEIPT_ROWS);
    if omitted.iter().any(|count| *count > 0) {
        snapshot.reason.push_str(&format!("; additional tasks/workers/pending in stores: {}/{}/{}", omitted[0], omitted[1], omitted[2]));
    }
    stale_notices
}

/// Report each worker's execution liveness as `worker_status` does, instead of
/// the registry row's status.
fn annotate_liveness(root: &Path, agent: &Agent, snapshot: &mut cas_store::SupervisorLaneSnapshot) {
    let rows = crate::store::open_agent_store(root).map_err(|e| e.to_string()).and_then(|store| {
        Application.worker_states(root, store.as_ref(), agent.factory_session.as_deref(), Utc::now())
    });
    let Ok(rows) = rows else { return };
    for worker in &mut snapshot.workers {
        if let Some((_, state)) = rows.iter().find(|(name, _)| worker["name"].as_str() == Some(name.as_str())) {
            worker["liveness"] = Value::String((*state).into());
        }
    }
}

/// Render the lane snapshot. Open operator asks and approvals come first so a
/// truncated injection keeps them.
fn render(snapshot: &cas_store::SupervisorLaneSnapshot, at: DateTime<Utc>, pressure: &str, receipt: &Path, stale_notices: usize) -> String {
    let field = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_string();
    let unanswered_asks: Vec<String> = snapshot
        .operator_asks
        .iter()
        .filter(|ask| ask["answered_at"].is_null())
        .map(|ask| {
            let id = ask["id"].as_i64().map(|id| format!("#{id}")).unwrap_or_else(|| "open".into());
            let caution = match ask["status"].as_str() {
                Some("uncertain") => "Delivery uncertain. Do not replay. ",
                Some("surfaced") => "Received, completion unknown. Verify before acting. Do not replay. ",
                _ => "",
            };
            format!("- {id}: {caution}{}\n", clip_text(ask["ask"].as_str().unwrap_or_default(), 140))
        })
        .collect();
    // Compacted notes hold only decisions; the stable sort puts operator approvals first.
    let mut decisions: Vec<(bool, String)> = snapshot.tasks.iter()
        .flat_map(|task| field(task, "notes").lines()
            .map(|line| (!is_operator_approval(line), format!("- {}: {}\n", field(task, "id"), clip_text(line, 320))))
            .collect::<Vec<_>>())
        .collect();
    decisions.sort_by_key(|(other, _)| *other);
    let decisions: Vec<String> = decisions.into_iter().map(|(_, line)| line).collect();
    let collapsed = (stale_notices > 0).then(|| format!(
        "- {stale_notices} {} notices older than {STALE_NOTICE_MINUTES}m collapsed; rows in the receipt\n",
        STALE_NOTICE_KINDS.join("/"),
    ));
    let pending: Vec<String> = collapsed.into_iter().chain(snapshot
        .pending
        .iter()
        .filter(|row| !is_stale_notice(row))
        .map(|row| {
            let age = row["age_minutes"].as_i64().map(|age| format!("{age}m")).unwrap_or_else(|| "unknown".into());
            format!("- #{} {}: {}; task {}; age {}; {}\n", row["id"],
                field(row, "actor"), field(row, "kind"), field(row, "task_id"), age, field(row, "summary"))
        }))
        .collect();
    let tasks: Vec<String> = snapshot
        .tasks
        .iter()
        .map(|task| {
            let mut line = format!("- {} [{}] {}", field(task, "id"), field(task, "status"), clip_text(&field(task, "title"), 90));
            if !field(task, "assignee").is_empty() {
                line.push_str(&format!("; assignee {}", field(task, "assignee")));
            }
            if let Some(branch) = task["deliverables"]["parked_branch"].as_str() {
                line.push_str(&format!("; parked {branch}"));
            }
            line.push('\n');
            line
        })
        .collect();
    let workers: Vec<String> = snapshot
        .workers
        .iter()
        .map(|worker| {
            let liveness = worker["liveness"].as_str().map(str::to_string)
                .unwrap_or_else(|| format!("registry {}", field(worker, "status")));
            format!("- {}: {liveness}\n", field(worker, "name"))
        })
        .collect();
    let mut out = format!(
        "Lane snapshot at {}. {pressure}\n\
         Snapshot: {}\nHandoff receipt: {}\n",
        cas_runtime::fs_stamp::eastern_time(at),
        snapshot.reason,
        receipt.display(),
    );
    out.push_str(&active_objective(&snapshot.operator_asks));
    if !unanswered_asks.is_empty() {
        section(&mut out, "Open operator asks (unanswered)", &unanswered_asks);
    }
    section(&mut out, "Task decisions, operator approvals first", &decisions);
    section(&mut out, "Pending operator decisions, peer asks and reminders", &pending);
    section(&mut out, "Owned epics and tasks", &tasks);
    section(&mut out, "Workers (liveness as worker_status reports it)", &workers);
    out
}

fn add_handoff(root: &Path, title: &str, content: String, agent: &Agent) -> anyhow::Result<()> {
    use cas_core::memory::handoff;
    let store = crate::store::open_store(root)?;
    let mut entry = Entry::new(store.generate_id()?, content);
    entry.entry_type = EntryType::Context;
    entry.title = Some(title.to_string());
    entry.tags = vec![handoff::HANDOFF_TAG.into(), format!("{}{ROLE}", handoff::ROLE_TAG_PREFIX), SOURCE.into()];
    entry.session_id = Some(agent.id.clone());
    handoff::HandoffLineage::for_agent(agent).stamp(&mut entry);
    store.add(&entry)?;
    let now = Utc::now();
    for previous in handoff::handoffs_superseded_by(&store.list()?, &entry.id, ROLE) {
        let mut previous = previous.clone();
        handoff::mark_superseded(&mut previous, &entry.id, now);
        store.update(&previous)?;
    }
    Ok(())
}

fn save_handoff(
    root: &Path,
    agent: &Agent,
    event: &str,
    at: DateTime<Utc>,
    pressure: &str,
    snapshot: Option<cas_store::SupervisorLaneSnapshot>,
) -> anyhow::Result<()> {
    let mut snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => cas_store::SqliteAgentStore::open(root)?
            .supervisor_lane_snapshot(&agent.id, event)?
            .context("supervisor row missing")?,
    };
    let stale_notices = compact_snapshot(&mut snapshot, Utc::now());
    annotate_liveness(root, agent, &mut snapshot);
    let dir = root.join("supervisor-handoffs");
    std::fs::create_dir_all(&dir)?;
    let receipt = dir.join(format!("auto-clear-{}-{}.json", agent.name, at.timestamp()));
    let encoded = encode_bounded_receipt(&mut snapshot)?;
    std::fs::write(&receipt, encoded)?;
    let title = format!(
        "Supervisor handoff before {event} ({}, {})",
        agent.name,
        cas_runtime::fs_stamp::eastern_time(at)
    );
    add_handoff(root, &title, render(&snapshot, at, pressure, &receipt, stale_notices), agent)
}

/// cas-36ded6aa: the PreCompact hook saves a supervisor's handoff before Claude
/// replaces its context. Other roles have none.
pub fn save_handoff_before_compaction(root: &Path, harness_session: &str) -> anyhow::Result<()> {
    let agents = crate::store::open_agent_store(root)?;
    let agent = match agents.get(harness_session) {
        Ok(agent) => Some(agent),
        Err(_) => agents.get_by_cc_session_id(harness_session)?,
    };
    match agent.filter(|agent| agent.role == cas_types::AgentRole::Supervisor) {
        Some(agent) => save_handoff(root, &agent, "compaction", Utc::now(), "Claude is compacting this session.", None),
        None => Ok(()),
    }
}

/// Advance the state machine for one newly recorded supervisor turn.
pub fn on_turn_end(root: &Path, queue: &dyn PromptQueueStore, turn: &TurnEnd<'_>) -> anyhow::Result<bool> {
    let now = Utc::now();
    let mut state = load(root, &turn.agent.id)?;
    if state.as_ref().is_some_and(|s| {
        !s.latest_call || s.harness_session != turn.harness_session
            || matches!(s.phase, Phase::RestartQueued { queued_at }
                if now - queued_at > Duration::seconds(crate::factory_daemon_health::SUPERVISOR_RESTART_REQUEST_TTL_SECS))
    }) {
        // A different session or a legacy cumulative trigger cannot clear this one.
        clear_state(root, &turn.agent.id);
        state = None;
    }
    let mut state = match state {
        Some(state) => state,
        None => {
            if !matches!(
                turn.cli,
                cas_mux::SupervisorCli::Claude
                    | cas_mux::SupervisorCli::Codex
                    | cas_mux::SupervisorCli::Grok
                    | cas_mux::SupervisorCli::Agy
            ) {
                return Ok(false);
            }
            let factory = crate::config::Config::load(root)?.factory();
            let cap = factory.supervisor_wake_input_budget;
            if cap == Some(0) || now - turn.at > Duration::minutes(FRESH_MINUTES) {
                return Ok(false);
            }
            let (trigger_tokens, window) = turn
                .usage
                .map(|usage| (usage.input_tokens, usage.model_context_window))
                .unwrap_or_default();
            let window = window.filter(|window| *window > 0)
                .or_else(|| harness_window(root, turn.harness_session));
            let budget = context_budget(cap, factory.supervisor_context_budget_percent(), window);
            if !turn.hard_limit
                && (turn.cli == cas_mux::SupervisorCli::Claude || trigger_tokens < clear_floor(budget))
            {
                return Ok(false);
            }
            State {
                agent_id: turn.agent.id.clone(),
                harness_session: turn.harness_session.to_string(),
                trigger_tokens,
                latest_call: true,
                budget,
                triggered_at: turn.at,
                ask_deferred_since: None,
                hard_limit: turn.hard_limit,
                blockers: Vec::new(),
                phase: Phase::Deferred,
            }
        }
    };
    if matches!(state.phase, Phase::RestartQueued { .. }) {
        return Ok(false);
    }
    state.hard_limit |= turn.hard_limit;
    let previous_ask_deferred_since = state.ask_deferred_since;
    let mut blockers = idle_blockers(root, queue, turn.agent, turn.factory_session, state.hard_limit);
    if turn.mid_turn {
        blockers.hard.insert(0, "a newer supervisor turn is running".to_string());
    }
    let ask_deferral_expired = if !blockers.operator_asks.is_empty() {
        let since = *state.ask_deferred_since.get_or_insert(now);
        now - since >= Duration::seconds(MAX_OPERATOR_ASK_DEFERRAL_SECS)
    } else {
        false
    };
    let mut active = blockers.hard;
    if !ask_deferral_expired {
        active.extend(blockers.operator_asks.iter().cloned());
    }
    if !active.is_empty() {
        if state.blockers != active || state.ask_deferred_since != previous_ask_deferred_since {
            tracing::info!(target: "cas::coordination", stage = "supervisor_auto_clear_deferred",
                agent = %turn.agent.name, blockers = %active.join("; "), "automatic context clear waits for an idle boundary");
            state.blockers = active;
            save(root, &state)?;
        }
        return Ok(true);
    }
    if ask_deferral_expired {
        let deferred_secs = state.ask_deferred_since.map_or(0, |since| (now - since).num_seconds().max(0));
        tracing::info!(
            target: "cas::coordination",
            stage = "supervisor_auto_clear_deferral_expired",
            agent = %turn.agent.name,
            deferred_secs,
            deferred_blockers = %blockers.operator_asks.join("; "),
            "operator ask deferral limit reached; proceeding with automatic context clear"
        );
    }
    if matches!(state.phase, Phase::Deferred) {
        let pressure = format!("Last observed input: {}; budget: {}.", tokens(state.trigger_tokens), tokens(state.budget));
        save_handoff(root, turn.agent, "automatic context clear", state.triggered_at, &pressure, blockers.snapshot)?;
        state.phase = Phase::HandoffSaved;
        save(root, &state)?;
    }
    crate::factory_daemon_health::request_supervisor_restart(root, turn.factory_session, SOURCE)?;
    state.phase = Phase::RestartQueued { queued_at: now };
    save(root, &state)?;
    tracing::info!(target: "cas::coordination", stage = "supervisor_auto_clear_queued",
        agent = %turn.agent.name, trigger_tokens = state.trigger_tokens, "automatic supervisor restart queued");
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{compact_snapshot, context_budget, render};
    use chrono::Utc;
    use serde_json::json;
    use std::path::Path;

    /// cas-7d06: a worker respawned under the name of an older shutdown row
    /// keeps its task while a worker with no live row loses it; decisions
    /// without "operator" survive beside an older operator approval, which
    /// the handoff lists first.
    #[test]
    fn compaction_keeps_respawned_workers_tasks_and_recent_decisions() {
        let notes = [
            "[2026-12-15 09:00] ✅ DECISION Operator approved: ship once green",
            "[2026-12-15 10:00] ✅ DECISION oldest worker decision",
            "[2026-12-15 10:05] 📝 PROGRESS preview build running",
            "[2026-12-15 11:00] ✅ DECISION no changelog: tests only",
            "[2026-12-15 12:00] ✅ DECISION Daniel approved the preview",
            "[2026-12-15 13:00] ✅ DECISION operator approved the preview deploy",
        ];
        let mut snapshot: cas_store::SupervisorLaneSnapshot = serde_json::from_value(json!({
            "id": "h", "agent_id": "sup", "name": "heron", "reason": "automatic context clear",
            "registered_at": "2026-12-15T00:00:00Z", "pending": [],
            "operator_asks": [
                {"ask": "Ship the release", "answered_at": "2026-12-15T00:01:00Z", "status": "in_progress",
                 "next_step": "Check progress on cas-respawned with owl"},
                {"ask": "Old question", "answered_at": "2026-12-15T00:02:00Z", "status": "answered"}
            ],
            "tasks": [
                {"id": "cas-respawned", "status": "in_progress", "assignee": "owl", "title": "t", "notes": notes.join("\n")},
                {"id": "cas-orphaned", "status": "in_progress", "assignee": "otter", "title": "t"},
            ],
            "workers": [
                {"id": "w-old", "name": "owl", "status": "shutdown"},
                {"id": "w-new", "name": "owl", "status": "active"},
                {"id": "w-gone", "name": "otter", "status": "shutdown"},
            ],
        })).unwrap();
        compact_snapshot(&mut snapshot, Utc::now());
        let tasks: Vec<_> = snapshot.tasks.iter().map(|task| task["id"].clone()).collect();
        assert_eq!(tasks, [json!("cas-respawned")], "the dead worker's task is pruned, the respawned one's kept");
        assert_eq!(snapshot.workers.len(), 1);
        let kept = [notes[0], notes[3], notes[4], notes[5]];
        assert_eq!(snapshot.tasks[0]["notes"].as_str(), Some(kept.join("\n").as_str()));

        let content = render(&snapshot, Utc::now(), "", Path::new("receipt.json"), 0);
        assert!(content.contains("Active objective (reply sent) — Ship the release"));
        assert!(content.contains("Check progress on cas-respawned with owl"));
        assert!(!content.contains("Old question") && !content.contains("Open operator asks"));
        let listed: Vec<&str> = content.lines().filter_map(|line| line.strip_prefix("- cas-respawned: ")).collect();
        assert_eq!(listed, [notes[0], notes[5], notes[3], notes[4]], "{content}");
    }

    /// GH #2922: one percentage scales across 512K and 1M windows; an explicit
    /// cap (even 300,000) stays a ceiling and is the unknown-window budget.
    #[test]
    fn context_budget_scales_by_percent_under_an_explicit_ceiling() {
        for (cap, percent, window, budget) in [
            (None, 80, Some(512_000), 409_600),
            (None, 80, Some(1_000_000), 800_000),
            (None, 50, Some(1_000_000), 500_000),
            (Some(600_000), 80, Some(1_000_000), 600_000),
            (Some(300_000), 80, Some(1_000_000), 300_000),
            (Some(1_000_000), 80, Some(512_000), 409_600),
            (Some(500_000), 80, None, 500_000),
            (None, 80, None, 300_000),
            (None, 80, Some(0), 300_000),
        ] {
            assert_eq!(context_budget(cap, percent, window), budget, "{cap:?} {percent}% {window:?}");
        }
    }
}
