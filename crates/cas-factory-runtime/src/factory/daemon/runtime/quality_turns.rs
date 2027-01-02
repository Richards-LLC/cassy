//! Incremental native-turn accounting, independent of Commander mirroring.
//!
//! Only typed facts survive a line: no prompts, arguments, commands or results
//! are retained or exported. A no-op means no successful action was observed;
//! it is not a model judgment about the usefulness of a turn.
use cas_observe::transcripts::{resolve_transcript_in_roots, transcript_path_from_resolution};
use crate::factory::daemon::mcp_hooks::mcp;
use cas_observe::context_usage::ContextUsage;
use cas_observe::harness_observation::AgyStep;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use cas_store::{
    NewQualityEvent, PromptQueueStore, QualityEvent, QualityPayload, QueueOrigin, TurnAction,
    TurnFailure, TurnSpend, WakeChannel,
};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::factory::daemon::hooks;
use super::commander_mirror::{RolloutOwnership, codex_rollout_owns_recipient, no_action_reply};
use super::jobs::on_writer;
use super::prompt_queue_jobs::{MIRROR_WRITE, job_thread_prompt_queue};
use super::provider_refusal::Refusal;
use cas_delivery::provider_refusal::is_provider_policy_refusal;
use super::work_events::{
    SupervisorSource, WorkEventScope, codex_call, published_success, result_facts,
};

#[derive(Default)]
pub(super) struct Scanner {
    since: Option<DateTime<Utc>>,
    replay_paths: HashMap<String, PathBuf>,
    cursors: HashMap<String, Cursor>,
    misses: HashMap<String, (SupervisorSource, Instant)>,
    ownership: RefCell<HashMap<PathBuf, RolloutOwnership>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) before_read: Option<Box<dyn FnOnce(&Path) + Send>>,
}

struct Cursor {
    inserted: usize,
    since: Option<DateTime<Utc>>,
    source: SupervisorSource,
    path: PathBuf,
    offset: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    pending: Option<Pending>,
    usage: (u64, u64),
    /// Codex reports cumulative cached input beside `usage`.
    cached_usage: u64,
    /// The scanned agent's recorded model identity and whether it is a worker
    /// (its turns belong to the one task it is working).
    identity: crate::agent_model::AgentModel,
    /// Lane the worker was spawned under (agent metadata `worker_lane`).
    lane: Option<String>,
    worker_name: Option<String>,
    /// Each recorded turn, its legacy aliases and, for a refused turn, what
    /// its alert needs.
    outbox: VecDeque<(NewQualityEvent, Vec<String>, Option<Refusal>)>,
    legacy_actors: Vec<String>,
    /// Latest launch credited to a turn, so no launch counts twice.
    credited_launch: Option<DateTime<Utc>>,
    native_session: Option<String>,
    applied_settings: Option<(String, Option<String>)>,
    retry_at: Option<Instant>,
    context_usage: Option<ContextUsage>,
    context_exhausted: bool,
    clear_boundary: Option<DateTime<Utc>>,
    caught_up: bool,
    /// cas-2589: refused turns in a row, in transcript order, and the turn
    /// that opened the run. Any other completed turn ends it.
    refusal_streak: Option<(u32, String)>,
    /// Refusals this live scanner read, in transcript order, until alerted.
    /// A later turn does not cancel them; the alerts' keyed writes make a
    /// re-read repeat nothing.
    refused: VecDeque<Refusal>,
    /// Per-transcript occurrence counters for id-less Antigravity `run_command`
    /// skill reads, keyed by `(command_sha256, skill_name, resource_path)` so
    /// Seam C skips occurrences already recorded by Seam B (`shell_read`).
    agy_cmd_occurrences: HashMap<(String, String, String), u64>,
    #[cfg(any(test, feature = "test-support"))]
    before_read: Option<Box<dyn FnOnce(&Path) + Send>>,
    #[cfg(any(test, feature = "test-support"))]
    bytes_read: u64,
}

struct Pending {
    id: String,
    started: Option<DateTime<Utc>>,
    /// The turn's end in milliseconds, where its row's own time is in seconds.
    ended: Option<DateTime<Utc>>,
    wake: Option<WakeChannel>,
    notice_kind: Option<String>,
    may_answer: bool,
    actions: BTreeSet<TurnAction>,
    calls: HashMap<String, (TurnAction, bool)>,
    tool_timing: ToolTiming,
    // Claude streams multiple rows with one message id; use its final usage once.
    messages: HashMap<String, (u64, u64)>,
    usage: Option<(u64, u64)>,
    baseline: (u64, u64),
    /// Cached input of the turn: Claude sums its messages, Codex diffs cumulative counts.
    cached: HashMap<String, u64>,
    cached_baseline: u64,
    cached_total: Option<u64>,
    model: Option<String>,
    effort: Option<String>,
    reply: String,
    /// The provider's message when its safety filter refused the turn.
    refusal: Option<String>,
    /// Task ID observed directly from `<cas-assignment>` or a task lifecycle
    /// MCP call during this turn (fallback when the task closes in-turn).
    observed_task_id: Option<String>,
    /// Pending shell calls that read a verified skill file; flushed on settle.
    shell_skill_calls: HashMap<String, PendingShellSkillCall>,
    /// Settled successful shell skill reads emitted at turn completion via
    /// `INSERT OR IGNORE` on the same channel-agnostic `event_key` as Seam B.
    completed_shell_skill_reads: Vec<CompletedShellSkillRead>,
}

struct PendingShellSkillCommand {
    command: String,
    reads: Vec<cas_store::VerifiedSkillRead>,
}

struct PendingShellSkillCall {
    native_call_id: Option<String>,
    commands: Vec<PendingShellSkillCommand>,
}

struct CompletedShellSkillRead {
    native_call_id: Option<String>,
    command: String,
    step_id: String,
    skill_name: String,
    resource_path: String,
    tokens_loaded: u64,
}

#[derive(Default)]
struct ToolTiming {
    calls: HashMap<String, (DateTime<Utc>, Option<DateTime<Utc>>)>,
    incomplete: bool,
}

impl ToolTiming {
    fn call(&mut self, id: Option<&str>, at: Option<DateTime<Utc>>) {
        match id.zip(at) {
            Some((id, at)) if self.calls.len() < 4096 => {
                self.calls.entry(id.to_owned()).or_insert((at, None));
            }
            _ => self.incomplete = true,
        }
    }

    fn settle(&mut self, id: Option<&str>, at: Option<DateTime<Utc>>) {
        match id.and_then(|id| self.calls.get_mut(id)).zip(at) {
            Some(((start, end), at)) if at >= *start => {
                end.get_or_insert(at);
            }
            _ => self.incomplete = true,
        }
    }

    fn windows(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> Option<Vec<(u64, u64)>> {
        if self.incomplete || start > end {
            return None;
        }
        let mut windows = Vec::new();
        for &(called, done) in self.calls.values() {
            let done = done?;
            if called < start || done > end {
                return None;
            }
            let range = ((called - start).num_milliseconds() as u64, (done - start).num_milliseconds() as u64);
            if range.0 < range.1 {
                windows.push(range);
            }
        }
        windows.sort_unstable();
        let mut union: Vec<(u64, u64)> = Vec::new();
        for (start, end) in windows {
            if let Some(last) = union.last_mut().filter(|last| start <= last.1) {
                last.1 = last.1.max(end);
            } else {
                union.push((start, end));
            }
        }
        Some(union)
    }
}

/// Identity strings are stored as slugs; anything else would refuse the whole event.
fn slug(value: &str) -> Option<String> {
    let value = value.trim();
    cas_store::is_slug(value).then(|| value.to_owned())
}

/// The one task in `status` a worker holds, by name or id, or none when it holds several or none.
fn assigned_task(root: &Path, worker: &[&str], status: crate::types::TaskStatus) -> Option<String> {
    let tasks = crate::store::open_task_store_local(root).ok()?;
    let mut ids = tasks
        .ids_by_assignees_and_statuses(worker, &[status])
        .ok()?;
    (ids.len() == 1).then(|| ids.remove(0))
}

/// The single active task lease held by any of `agent_ids`, or none if zero or ambiguous.
fn active_leased_task(root: &Path, agent_ids: &[&str]) -> Option<String> {
    use cas_store::AgentStore;
    let agents = cas_store::SqliteAgentStore::open(root).ok()?;
    let mut leased = BTreeSet::new();
    for id in agent_ids {
        if id.trim().is_empty() {
            continue;
        }
        if let Ok(leases) = agents.list_agent_leases(id) {
            for lease in leases {
                leased.insert(lease.task_id);
            }
        }
    }
    (leased.len() == 1).then(|| leased.into_iter().next()).flatten()
}

/// Extract `task_id` from a `<cas-assignment task_id="cas-xxxx"/>` envelope when present.
fn extract_assignment_task_id(prompt: &str) -> Option<String> {
    let after = prompt.split_once("<cas-assignment")?.1;
    let tag = after.split_once('>')?.0;
    let value = tag.split_once("task_id=")?.1.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let rest = &value[quote.len_utf8()..];
    let id = rest.split_once(quote)?.0.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

fn extract_task_call_id(name: &str, input: &Value) -> Option<String> {
    let short = name.rsplit('.').next().unwrap_or(name);
    if short == "use_tool" {
        return extract_task_call_id(input.get("tool_name")?.as_str()?, input.get("tool_input")?);
    }
    let action = input.get("action").and_then(Value::as_str).unwrap_or("");
    if short.ends_with("task")
        && matches!(action, "start" | "close" | "notes" | "update" | "claim")
    {
        return input
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
    }
    None
}

fn extract_shell_commands(name: &str, input: &Value) -> Vec<String> {
    let short = name.rsplit('.').next().unwrap_or(name);
    if short == "use_tool" {
        return input
            .get("tool_name")
            .and_then(Value::as_str)
            .zip(input.get("tool_input"))
            .map(|(inner_name, inner_input)| extract_shell_commands(inner_name, inner_input))
            .unwrap_or_default();
    }
    if matches!(
        short,
        "Bash" | "exec_command" | "shell" | "shell_command" | "run_terminal_command" | "run_command"
    ) {
        if let Some(cmd) = input
            .get("cmd")
            .or_else(|| input.get("command"))
            .or_else(|| input.get("CommandLine"))
            .and_then(Value::as_str)
            .filter(|c| !c.trim().is_empty())
        {
            return vec![cmd.to_owned()];
        }
        return Vec::new();
    }
    if short == "exec"
        && let Some(script) = input.as_str()
    {
        return code_mode_shell_commands(script);
    }
    Vec::new()
}

fn code_mode_shell_commands(script: &str) -> Vec<String> {
    script
        .split("tools.exec_command(")
        .skip(1)
        .filter_map(|call| {
            let after = call.split_once("cmd")?.1.trim_start_matches(['"', '\'']).trim_start();
            let after = after.strip_prefix(':')?.trim_start();
            let quote = after.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
            let mut command = String::new();
            let mut chars = after[quote.len_utf8()..].chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => command.extend(chars.next()),
                    c if c == quote => return (!command.trim().is_empty()).then_some(command),
                    c => command.push(c),
                }
            }
            None
        })
        .collect()
}

fn text_reports_nonzero_exit(raw: &str) -> bool {
    let mut seen_non_empty = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Stop before command output body so skill docs mentioning exit codes
        // never false-positive as shell failures.
        if matches!(trimmed, "Output:" | "Command output:" | "Final output:") {
            break;
        }
        for prefix in ["Process exited with code ", "Command exited with code "] {
            if let Some(code) = trimmed
                .strip_prefix(prefix)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|tok| tok.trim_end_matches(['.', ',', ':']).parse::<i64>().ok())
                && code != 0
            {
                return true;
            }
        }
        if !seen_non_empty
            && let Some(code) = trimmed
                .strip_prefix("Exit code ")
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|tok| tok.trim_end_matches(['.', ',', ':']).parse::<i64>().ok())
            && code != 0
        {
            return true;
        }
        seen_non_empty = true;
    }
    false
}

fn shell_command_failed(value: &Value) -> bool {
    if value
        .get("exitCode")
        .or_else(|| value.get("exit_code"))
        .or_else(|| value.pointer("/metadata/exit_code"))
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        return true;
    }
    if let Some(raw) = value.as_str()
        && text_reports_nonzero_exit(raw)
    {
        return true;
    }
    for pointer in ["/content", "/output", "/stdout", "/stderr"] {
        if let Some(raw) = value.pointer(pointer).and_then(Value::as_str)
            && text_reports_nonzero_exit(raw)
        {
            return true;
        }
    }
    if let Some(parts) = value.get("content").and_then(Value::as_array)
        && parts.iter().any(|part| {
            part.get("text")
                .and_then(Value::as_str)
                .is_some_and(text_reports_nonzero_exit)
        })
    {
        return true;
    }
    false
}

fn transcript_result_bytes(value: &Value) -> usize {
    if let Some(s) = value.as_str() {
        return s.len();
    }
    for pointer in ["/content", "/stdout", "/output", "/text", "/result"] {
        if let Some(s) = value.pointer(pointer).and_then(Value::as_str) {
            return s.len();
        }
    }
    if let Some(parts) = value.get("content").and_then(Value::as_array) {
        return parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .map(str::len)
            .sum();
    }
    0
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value
        .get("timestamp")
        .or_else(|| value.get("ts"))
        .and_then(|at| {
            at.as_str()
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|at| at.with_timezone(&Utc))
                .or_else(|| {
                    at.as_i64()
                        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
                })
        })
}

fn text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| match part.get("type").and_then(Value::as_str) {
            Some("text" | "input_text" | "output_text") => part.get("text").and_then(Value::as_str),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Context supplied by the harness is not the input that woke the turn.
fn launch_context(prompt: &str) -> bool {
    let prompt = prompt.trim();
    prompt.starts_with("# AGENTS.md instructions for ")
        || (prompt.starts_with("<environment_context>")
            && prompt.ends_with("</environment_context>"))
}

/// CAS's own fixed texts: the spawn briefs, the delivery watchdog's nudge, the context checkpoint
/// and the candidate runner's results. They name the daemon whether the input has no queue row or
/// an unstamped one.
fn daemon_text(prompt: &str) -> Option<&'static str> {
    let prompt = prompt.trim_start();
    if prompt.starts_with(cas_pty::WORKER_STARTUP_BRIEF_PREFIX)
        || prompt.starts_with(cas_pty::CODEX_WORKER_STARTUP_PREFIX)
    {
        Some("factory_startup")
    } else if prompt.contains(super::queue_and_events::DELIVERY_WATCHDOG_NUDGE)
        || prompt.contains(super::queue_and_events::LEGACY_DELIVERY_WATCHDOG_NUDGE)
    {
        Some("delivery_watchdog")
    } else if prompt.contains(crate::worker_lifecycle::CHECKPOINT_NUDGE) {
        Some("context_checkpoint")
    } else {
        crate::factory_candidate_queue::notice_kind(prompt)
    }
}

/// A turn with no authenticated queue row. A harness background-task notification is the agent's
/// own work resuming, and CAS's fixed texts are the daemon's. Anything else arrived as pane input.
/// None of these makes a reply an answer.
fn unqueued_wake(prompt: &str, origin: Option<&str>, agent: &Agent) -> (WakeChannel, &'static str) {
    if origin == Some("task-notification") {
        return match agent.role {
            AgentRole::Supervisor => (WakeChannel::Supervisor, "harness_notification"),
            AgentRole::Worker => (WakeChannel::Worker, "harness_notification"),
            AgentRole::Director => (WakeChannel::Director, "harness_notification"),
            _ => (WakeChannel::Terminal, "terminal_input"),
        };
    }
    daemon_text(prompt).map_or((WakeChannel::Terminal, "terminal_input"), |kind| (WakeChannel::Daemon, kind))
}

/// IDs inside a Teams envelope or a pointer select only authenticated queue
/// facts addressed to this recipient. Sender prose never grants provenance.
fn wake(
    root: &Path,
    prompt: &str,
    origin: Option<&str>,
    agent: &Agent,
    session: &str,
    queue: &dyn PromptQueueStore,
    agents: &[Agent],
) -> (WakeChannel, bool, Option<String>, Option<i64>) {
    let ids = cas_workflow::mail_text::envelope_ids(prompt)
        .into_iter()
        .chain(cas_workflow::mail_text::wake_named_ids(prompt));
    let Some(row) = ids
        .filter_map(|id| queue.queued_prompt(id).ok().flatten())
        .find(|row| {
            (row.factory_session.as_deref() == Some(session)
                && (row.target == agent.name
                    || (agent.role == AgentRole::Supervisor && row.target == "supervisor")))
                || (row.factory_session.is_none()
                    && row.target == agent.name
                    && row.origin == Some(QueueOrigin::Daemon))
        })
    else {
        let (channel, notice) = unqueued_wake(prompt, origin, agent);
        return (channel, false, Some(notice.to_string()), None);
    };
    if row.origin.is_none() && let Some(notice) = daemon_text(&row.prompt) {
        return (WakeChannel::Daemon, false, Some(notice.to_string()), Some(row.id));
    }
    let channel = match &row.origin {
        Some(QueueOrigin::PairedDevice { .. }) => WakeChannel::Operator,
        Some(QueueOrigin::Daemon) if row.source == super::teams::DIRECTOR_AGENT_NAME => {
            WakeChannel::Director
        }
        Some(QueueOrigin::Daemon) => WakeChannel::Daemon,
        Some(QueueOrigin::RegisteredAgent { agent_id }) => {
            match agents.iter().find(|a| &a.id == agent_id).map(|a| a.role) {
                Some(AgentRole::Supervisor) => WakeChannel::Supervisor,
                Some(AgentRole::Worker) => WakeChannel::Worker,
                _ => WakeChannel::Unknown,
            }
        }
        _ => WakeChannel::Unknown,
    };
    // A question is verified against the durable authenticated row, not the
    // transcript's copied prompt. Status prose on other wakes isn't an action.
    let may_answer = channel == WakeChannel::Operator
        || (channel != WakeChannel::Unknown
            && (row.kind.as_deref() == Some("ask") || row.prompt.contains('?')));
    // Resolve durable notification IDs before using transport categories such as
    // worker-attention. Copied sender prose never supplies a notice type.
    let durable_id = ["lifecycle-wake:", "supervisor-notice:", "lifecycle:"]
        .into_iter().find_map(|prefix| row.source.strip_prefix(prefix))
        .and_then(|tail| tail.rsplit(':').next()?.parse::<i64>().ok());
    let durable = durable_id.and_then(|id| {
        use cas_store::SupervisorQueueStore;
        let event = cas_store::SqliteSupervisorQueueStore::open(root).ok()?.get(id).ok()??;
        let payload: Value = serde_json::from_str(&event.payload).ok()?;
        // Supervisor notices are routed by name and factory session. A daemon
        // relay can reach the replacement registration before the old ID is retired.
        let same_route = row.origin == Some(QueueOrigin::Daemon)
            && row.source.starts_with("supervisor-notice:")
            && event.event_type == "supervisor_notice"
            && agent.role == AgentRole::Supervisor
            && row.target == agent.name
            && row.factory_session.as_deref() == Some(session)
            && payload["recipient"].as_str() == Some(agent.name.as_str())
            && payload["factory_session"].as_str() == Some(session);
        if event.supervisor_id != agent.id && !same_route {
            return None;
        }
        Some(payload.get("kind").or_else(|| payload.get("transition")).and_then(Value::as_str)
            .unwrap_or(&event.event_type).to_string())
    });
    let stamped = row.kind.as_deref()
        .filter(|kind| *kind != row.source && !kind.starts_with("notice:") && !kind.starts_with("reminder_fired:"))
        .and_then(|kind| {
            if let Some(inner) = cas_store::state_kind_name(kind) {
                Some(inner.to_string())
            } else if kind == "state" {
                None
            } else {
                kind.split(':').next().map(str::to_string)
            }
        });
    let notice = stamped.filter(|kind| !matches!(kind.as_str(), "worker-attention" | "task_lifecycle" | "unknown"))
        .or(durable)
        .or_else(|| (row.origin == Some(QueueOrigin::Daemon)).then(|| daemon_text(&row.prompt)).flatten().map(str::to_string))
        .or_else(|| match &row.origin {
            Some(QueueOrigin::PairedDevice { .. }) => Some("operator_message".into()),
            Some(QueueOrigin::RegisteredAgent { .. }) => Some("agent_message".into()),
            Some(QueueOrigin::Daemon) if cas_store::parse_reminder_delivery_id(&row.prompt).is_some() => Some("reminder_fired".into()),
            Some(QueueOrigin::Daemon) if row.source.starts_with("peer:") => Some("peer_message".into()),
            Some(QueueOrigin::Daemon) if agents.iter().any(|a| a.name == row.source) => None,
            Some(QueueOrigin::Daemon) => {
                let source = row.source.strip_prefix("lifecycle-wake:").unwrap_or(&row.source);
                let category = source.split(':').next()?;
                // The authenticated routing source itself is a typed fact. Keep
                // IDs unknown when the retained notification has expired.
                (!category.is_empty() && !category.bytes().all(|b| b.is_ascii_digit())
                    && !matches!(category, "supervisor-notice" | "lifecycle" | "worker-attention"))
                    .then(|| category.replace('-', "_"))
            }
            _ => None,
        });
    let notice = notice.filter(|kind| !kind.is_empty() && kind.len() <= 96
        && kind.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/')));
    (channel, may_answer, notice, Some(row.id))
}

/// A candidate isn't an action until its result succeeds. Reads, waits, polls,
/// receipts and status restatements deliberately have no candidate.
fn candidate(name: &str, input: &Value) -> Option<(TurnAction, bool)> {
    let short = name.rsplit('.').next().unwrap_or(name);
    let action = input.get("action").and_then(Value::as_str).unwrap_or("");
    if short == "use_tool" {
        return candidate(input.get("tool_name")?.as_str()?, input.get("tool_input")?);
    }
    if short.ends_with("task")
        && matches!(
            action,
            "create"
                | "update"
                | "start"
                | "close"
                | "cancel"
                | "reopen"
                | "request_changes"
                | "claim"
                | "release"
                | "transfer"
                | "dep_add"
                | "dep_remove"
                | "notes"
        )
    {
        // Reading notes uses the same action, with no notes body.
        if action == "notes" && input.get("notes").is_none() {
            return None;
        }
        return Some((TurnAction::TaskMutation, false));
    }
    for tool in ["factory", "verification"] {
        if short.ends_with(tool) {
            if !mcp().potentially_mutating_call(tool, action)
                || action.ends_with("status")
            {
                return None;
            }
            let staffing = tool == "factory"
                && ["spawn", "shutdown", "respawn", "assign"].iter().any(|verb| action.contains(verb));
            return Some((if staffing { TurnAction::Assignment } else { TurnAction::Decision }, false));
        }
    }
    if matches!(short, "Agent" | "Task") {
        return Some((TurnAction::Check, false));
    }
    if short == "exec"
        && let Some(script) = input.as_str()
    {
        return code_mode_action(script).map(|action| (action, false));
    }
    if short.ends_with("coordination") && matches!(action, "message" | "interrupt") {
        let kind = input.get("kind").and_then(Value::as_str).unwrap_or("");
        let message = input.get("message").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "receipt" | "status") || no_action_reply(message) {
            return None;
        }
        return Some((
            if input.get("merge_request").and_then(Value::as_bool) == Some(true)
                || input.get("blocker").and_then(Value::as_bool) == Some(true)
            {
                TurnAction::Decision
            } else {
                TurnAction::Answer
            },
            false,
        ));
    }
    if matches!(
        short,
        "Edit" | "Write" | "MultiEdit" | "apply_patch" | "search_replace" | "write_file" | "edit_file"
    ) {
        return Some((TurnAction::FileEdit, false));
    }
    if matches!(
        short,
        "Bash" | "exec_command" | "shell" | "shell_command" | "run_terminal_command" | "run_command"
    ) {
        let command = input
            .get("cmd")
            .or_else(|| input.get("command"))
            .or_else(|| input.get("CommandLine"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return shell_action(command).map(|action| (action, true));
    }
    None
}

/// Agy logs each tool argument JSON-encoded, and runs every MCP tool as `call_mcp_tool{ServerName,
/// ToolName, Arguments}`: the call is the `mcp__<server>__<tool>` call it dispatches, with its own
/// arguments.
fn agy_call(call: &Value) -> (String, Value) {
    let args = call["args"].as_object().into_iter().flatten().map(|(key, value)| {
        let decoded = value.as_str().and_then(|raw| serde_json::from_str(raw).ok());
        (key.clone(), decoded.unwrap_or_else(|| value.clone()))
    }).collect::<serde_json::Map<_, _>>();
    let name = call["name"].as_str().unwrap_or("");
    if name == "call_mcp_tool"
        && let (Some(server), Some(tool)) = (args.get("ServerName").and_then(Value::as_str), args.get("ToolName").and_then(Value::as_str))
    {
        return (format!("mcp__{server}__{tool}"), args.get("Arguments").cloned().unwrap_or(Value::Null));
    }
    (name.to_owned(), Value::Object(args))
}

fn shell_action(command: &str) -> Option<TurnAction> {
    let command = command.trim();
    if command.starts_with("git commit ") {
        Some(TurnAction::Commit)
    } else if command.starts_with("git push ") {
        Some(TurnAction::Push)
    } else if command.starts_with("cargo nextest ")
        || command.starts_with("cargo check ")
        || command.starts_with("npm test")
    {
        Some(TurnAction::Check)
    } else {
        None
    }
}

/// Codex code mode wraps its tools in one JavaScript `exec` call. Its patches and commands are the
/// same actions as their direct forms.
fn code_mode_action(script: &str) -> Option<TurnAction> {
    if script.contains("tools.apply_patch(") {
        return Some(TurnAction::FileEdit);
    }
    script.split("tools.exec_command(").skip(1).find_map(|call| {
        // `{cmd:"…"}` or `{"cmd": "…"}`
        let after = call.split_once("cmd")?.1.trim_start_matches(['"', '\'']).trim_start();
        let after = after.strip_prefix(':')?.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
        let mut command = String::new();
        let mut chars = after[quote.len_utf8()..].chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => command.extend(chars.next()),
                c if c == quote => return shell_action(&command),
                c => command.push(c),
            }
        }
        None
    })
}

fn failed(value: &Value) -> bool {
    if let Some(raw) = value.as_str() {
        return serde_json::from_str::<Value>(raw)
            .ok()
            .is_some_and(|v| failed(&v));
    }
    value.pointer("/output/ErrorOutput").is_some()
        || value
            .get("is_error")
            .or_else(|| value.get("isError"))
            .and_then(Value::as_bool)
            == Some(true)
        || value.get("success").and_then(Value::as_bool) == Some(false)
        || result_facts(value, 0).0.is_some_and(|code| code != 0)
        || value
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.iter().any(|p| failed(p.get("text").unwrap_or(p))))
}

impl Pending {
    fn new(id: &str, at: Option<DateTime<Utc>>, baseline: (u64, u64)) -> Self {
        Self {
            id: id.to_owned(),
            started: at,
            ended: None,
            wake: None,
            notice_kind: None,
            may_answer: false,
            actions: BTreeSet::new(),
            calls: HashMap::new(),
            tool_timing: ToolTiming::default(),
            messages: HashMap::new(),
            usage: None,
            baseline,
            cached: HashMap::new(),
            cached_baseline: 0,
            cached_total: None,
            model: None,
            effort: None,
            reply: String::new(),
            refusal: None,
            observed_task_id: None,
            shell_skill_calls: HashMap::new(),
            completed_shell_skill_reads: Vec::new(),
        }
    }

    fn call(&mut self, id: &str, name: &str, input: &Value) {
        self.call_with_native_id(id, Some(id), name, input);
    }

    fn call_with_native_id(
        &mut self,
        id: &str,
        native_call_id: Option<&str>,
        name: &str,
        input: &Value,
    ) {
        if self.calls.len() < 4096
            && let Some(candidate) = candidate(name, input)
        {
            self.calls.insert(id.to_owned(), candidate);
        }
        if let Some(task_id) = extract_task_call_id(name, input) {
            self.observed_task_id = Some(task_id);
        }
        if self.shell_skill_calls.len() < 4096 {
            let mut matched_commands = Vec::new();
            for command in extract_shell_commands(name, input) {
                let reads = cas_store::extract_shell_skill_reads(&command, None, false);
                if !reads.is_empty() {
                    matched_commands.push(PendingShellSkillCommand { command, reads });
                }
            }
            if !matched_commands.is_empty() {
                self.shell_skill_calls.insert(
                    id.to_owned(),
                    PendingShellSkillCall {
                        native_call_id: native_call_id.map(str::to_owned),
                        commands: matched_commands,
                    },
                );
            }
        }
    }

    fn settle(&mut self, id: &str, result: &Value, known: bool) {
        if let Some((action, shell)) = self.calls.remove(id)
            && !failed(result)
            && (if shell {
                result_facts(result, 0).0 == Some(0)
            } else {
                known || published_success(result, 0)
            })
        {
            self.actions.insert(action);
        }
        if let Some(shell_call) = self.shell_skill_calls.remove(id)
            && !failed(result)
            && !shell_command_failed(result)
            && result_facts(result, 0).0.is_none_or(|code| code == 0)
        {
            let total_reads: usize = shell_call.commands.iter().map(|c| c.reads.len()).sum();
            let bytes_per_read = transcript_result_bytes(result) / total_reads.max(1);
            let tokens_loaded = cas_store::estimate_bytes_tokens(bytes_per_read);
            for cmd in shell_call.commands {
                for read in cmd.reads {
                    self.completed_shell_skill_reads.push(CompletedShellSkillRead {
                        native_call_id: shell_call.native_call_id.clone(),
                        command: cmd.command.clone(),
                        step_id: id.to_owned(),
                        skill_name: read.skill_name,
                        resource_path: read.resource_path,
                        tokens_loaded,
                    });
                }
            }
        }
    }

    fn attribute(
        &mut self,
        root: &Path,
        prompt: &str,
        origin: Option<&str>,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        if self.wake.is_some() || launch_context(prompt) {
            return;
        }
        if self.observed_task_id.is_none() {
            self.observed_task_id = extract_assignment_task_id(prompt);
        }
        let (channel, may_answer, notice_kind, message_id) = wake(root, prompt, origin, agent, session, queue, agents);
        if agent.role == AgentRole::Supervisor && let (Some(id), Some(at)) = (message_id, self.started) {
            let (root, name) = (root.to_owned(), agent.name.clone());
            let recorded = on_writer(MIRROR_WRITE, move || {
                crate::supervisor_message_wakes::record_started(&root, id, &name, at)
            });
            if let Err(error) = recorded.and_then(|recorded| recorded) {
                tracing::warn!(%error, "could not record supervisor wake start");
            }
        }
        self.wake = Some(channel);
        self.notice_kind = notice_kind;
        self.may_answer = may_answer;
    }

    fn reply(&mut self, content: &Value) {
        let reply = text(content);
        if self.may_answer
            && !reply.trim().is_empty()
            && !no_action_reply(&reply)
            && !reply.trim_start().starts_with("status:")
        {
            self.actions.insert(TurnAction::Answer);
        }
    }
}

impl Cursor {
    fn new(source: SupervisorSource, path: PathBuf) -> Self {
        // agy mints a conversation per `/clear` under one Cassy session:
        // `brain/<conversation>/.system_generated/logs/transcript.jsonl`.
        let native_session = (source.cli == cas_mux::SupervisorCli::Agy)
            .then(|| path.ancestors().nth(3)?.file_name()?.to_str().map(str::to_owned))
            .flatten();
        Self {
            inserted: 0,
            since: None,
            source,
            path,
            offset: 0,
            modified: None,
            created: None,
            pending: None,
            usage: (0, 0),
            cached_usage: 0,
            identity: crate::agent_model::AgentModel {
                id: String::new(), name: String::new(), role: String::new(),
                harness: None, model: None, effort: None,
            },
            lane: None,
            worker_name: None,
            outbox: VecDeque::new(),
            legacy_actors: Vec::new(),
            credited_launch: None,
            native_session,
            applied_settings: None,
            retry_at: None,
            context_usage: None,
            context_exhausted: false,
            clear_boundary: None,
            caught_up: false,
            refusal_streak: None,
            refused: VecDeque::new(),
            agy_cmd_occurrences: HashMap::new(),
            #[cfg(any(test, feature = "test-support"))]
            before_read: None,
            #[cfg(any(test, feature = "test-support"))]
            bytes_read: 0,
        }
    }

    fn complete(&mut self, at: Option<DateTime<Utc>>, root: &Path) {
        let Some(at) = at else { return };
        let Some(mut turn) = self.pending.take() else {
            return;
        };
        self.clear_boundary = Some(at);
        if self.since.is_some_and(|since| at < since) {
            return;
        }
        if let Some(started) = turn.started {
            // A whole-second clock cuts off the turn's last second.
            let until = turn.ended.unwrap_or(if at.timestamp_subsec_nanos() == 0 {
                at + chrono::Duration::seconds(1)
            } else {
                at
            });
            let from = self.credited_launch
                .map_or(started, |credited| started.max(credited + chrono::Duration::nanoseconds(1)));
            let launched = std::iter::once(&self.source.agent_id).chain(&self.legacy_actors).filter_map(|worker| {
                crate::factory_worker_runs::last_launch(root, worker, from, until).unwrap_or_else(|error| {
                    tracing::warn!(%error, "could not read detached check launches");
                    None
                })
            }).max();
            if launched.is_some() {
                self.credited_launch = launched;
                turn.actions.insert(TurnAction::Check);
            }
        }
        let usage = if turn.messages.is_empty() {
            turn.usage
        } else {
            Some(turn.messages.values().fold((0u64, 0u64), |(i, o), (a, b)| {
                (i.saturating_add(*a), o.saturating_add(*b))
            }))
        };
        let cached = if turn.cached.is_empty() {
            turn.cached_total
        } else {
            Some(turn.cached.values().fold(0u64, |sum, n| sum.saturating_add(*n)))
        };
        // A replayed history has no record of what the agent ran then, only what it runs now.
        let recorded = |observed: &Option<String>, current: &Option<String>| observed.as_deref().and_then(slug)
            .or_else(|| current.as_deref().filter(|_| self.since.is_none()).and_then(slug));
        let spend = TurnSpend {
            harness: Some(self.source.cli.backend().name().to_owned()),
            model: recorded(&turn.model, &self.identity.model),
            effort: recorded(&turn.effort, &self.identity.effort),
            lane: self.lane.clone(),
            cached_input_tokens: cached,
            tool_windows_ms: if matches!(self.source.cli, cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex) {
                turn.started.and_then(|started| turn.tool_timing.windows(started, at))
            } else {
                None
            },
        };
        let failure = turn.refusal.is_some().then_some(TurnFailure::ProviderPolicy);
        let turn_model = spend.model.clone();
        let completed_skill_reads = turn.completed_shell_skill_reads;
        let observed_task_id = turn.observed_task_id;
        let mut event = NewQualityEvent::new(
            format!(
                "turn|{}|{}|{}",
                self.source.cli.backend().name(), self.native_session.as_deref().unwrap_or(&self.source.harness_session), turn.id
            ),
            QualityPayload::Turn { supersedes: None, notice_kind: turn.notice_kind,
                woken_by: turn.wake.unwrap_or(WakeChannel::Unknown),
                no_op: turn.actions.is_empty() && failure.is_none(),
                failure,
                actions: turn.actions.into_iter().collect(),
                input_tokens: usage.map(|u| u.0),
                output_tokens: usage.map(|u| u.1),
                minutes: turn
                    .started
                    .filter(|start| *start <= at)
                    .map(|start| (at - start).num_milliseconds() as f64 / 60_000.0),
                spend: Some(spend),
            },
        );
        event.occurred_at = at;
        event.actor = Some(self.source.agent_id.clone());
        // A replayed history cannot say which task a worker held then.
        if self.since.is_none() && let Some(worker) = &self.worker_name {
            event.task_id = assigned_task(
                root,
                &[worker, &self.source.agent_id, &self.source.harness_session],
                crate::types::TaskStatus::InProgress,
            )
            .or_else(|| {
                active_leased_task(root, &[&self.source.agent_id, &self.source.harness_session])
            })
            .or(observed_task_id);
        }
        if !completed_skill_reads.is_empty()
            && let Ok(store) = cas_store::SqliteSurfacedArtifactStore::open(root)
        {
            let project_id = crate::quality_ledger::project_scope(root);
            let harness = self.source.cli.backend().name().to_owned();
            let conversation = self
                .native_session
                .as_deref()
                .unwrap_or(&self.source.harness_session);
            let mut invocations = Vec::new();
            for read in completed_skill_reads {
                let canonical_call_id = if self.source.cli == cas_mux::SupervisorCli::Agy {
                    if let Some(native_id) = read.native_call_id.as_deref() {
                        cas_store::agy_shell_hook_call_id(Some(native_id), &read.command)
                    } else {
                        let cmd_sha = cas_store::shell_command_sha256(&read.command);
                        let occ = self
                            .agy_cmd_occurrences
                            .entry((
                                cmd_sha.clone(),
                                read.skill_name.clone(),
                                read.resource_path.clone(),
                            ))
                            .or_insert(0);
                        *occ += 1;
                        let hook_count = store
                            .count_agy_hook_shell_reads(
                                &self.source.agent_id,
                                &read.skill_name,
                                &read.resource_path,
                                &cmd_sha,
                            )
                            .unwrap_or(0);
                        if *occ <= hook_count {
                            continue;
                        }
                        cas_store::agy_shell_transcript_call_id(
                            conversation,
                            &read.step_id,
                            &cmd_sha,
                        )
                    }
                } else {
                    cas_store::canonical_shell_call_id(
                        read.native_call_id.as_deref(),
                        &turn.id,
                        &read.command,
                    )
                };
                let skill_source = if cas_runtime::builtins::builtin_skill_file(
                    self.source.cli,
                    &read.skill_name,
                )
                .is_some()
                {
                    cas_store::SkillSourceKind::Builtin
                } else {
                    cas_store::SkillSourceKind::ProjectFile
                };
                let event_key = cas_store::skill_invocation_event_key(
                    &self.source.agent_id,
                    &canonical_call_id,
                    &read.skill_name,
                    &read.resource_path,
                );
                invocations.push(cas_store::NewSkillInvocation {
                    event_key,
                    project_id: project_id.clone(),
                    session_id: self.source.agent_id.clone(),
                    task_id: event.task_id.clone(),
                    skill_name: read.skill_name,
                    skill_source,
                    trigger_channel: cas_store::SkillTriggerChannel::TranscriptShell,
                    resource_path: read.resource_path,
                    tokens_loaded: read.tokens_loaded,
                    harness: harness.clone(),
                    model: turn_model.clone(),
                    invoked_at: Some(at.to_rfc3339()),
                });
            }
            let _ = on_writer(MIRROR_WRITE, move || {
                for invocation in &invocations {
                    let _ = store.record_skill_invocation(invocation);
                }
            });
        }
        // agy turns were never recorded under an actor key, and its step
        // indexes restart in every conversation of one Cassy session.
        let aliases = self.legacy_actors.iter().filter(|_| self.source.cli != cas_mux::SupervisorCli::Agy).map(|actor| format!("turn|{actor}|{}|{}", self.source.harness_session, turn.id)).collect();
        let refusal = match turn.refusal {
            Some(message) => {
                let (streak, first) = self.refusal_streak.take().unwrap_or_else(|| (0, turn.id.clone()));
                self.refusal_streak = Some((streak + 1, first.clone()));
                // The alert names the task the worker holds: working on it,
                // blocked on a decision, or preassigned before its start.
                let task = event.task_id.clone().or_else(|| {
                    self.worker_name.as_deref().filter(|_| self.since.is_none()).and_then(|worker| {
                        [crate::types::TaskStatus::Blocked, crate::types::TaskStatus::Open].into_iter()
                            .find_map(|status| assigned_task(root, &[worker, &self.source.agent_id], status))
                    })
                });
                Some(Refusal { transcript: self.path.display().to_string(), turn: turn.id, at, message, task, streak: streak + 1, first })
            }
            None => {
                self.refusal_streak = None;
                None
            }
        };
        self.outbox.push_back((event, aliases, refusal));
        self.flush(root);
    }

    fn flush(&mut self, root: &Path) {
        if self.retry_at.is_some_and(|next| Instant::now() < next) {
            return;
        }
        while let Some((event, aliases, _)) = self.outbox.front() {
            let (cas, event, aliases) = (root.to_owned(), event.clone(), aliases.clone());
            let recorded = on_writer(MIRROR_WRITE, move || {
                crate::quality_ledger::emit_turn_checked(&cas, &event, &aliases)
            });
            match recorded.and_then(|recorded| Ok(recorded?)) {
                Ok((inserted, _)) => {
                    self.inserted += usize::from(inserted);
                    // Whether an alert went out is its own keyed writes' fact,
                    // not this insert's: a turn a backfill (or a daemon that
                    // stopped before alerting) recorded first is still alerted,
                    // and an alerted one repeats nothing. A replay never alerts.
                    if let Some((_, _, Some(refusal))) = self.outbox.pop_front() && self.since.is_none() {
                        self.refused.push_back(refusal);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "turn ledger write deferred; retaining event");
                    self.retry_at = Some(Instant::now() + Duration::from_secs(30));
                    return;
                }
            }
        }
        self.retry_at = None;
    }

    fn line(
        &mut self,
        value: &Value,
        root: &Path,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || value.get("isMeta").and_then(Value::as_bool) == Some(true)
        {
            return;
        }
        let at = if self.source.cli == cas_mux::SupervisorCli::Agy {
            cas_observe::harness_observation::agy_step_time(value)
        } else {
            timestamp(value)
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let hard_limit = agent.role == AgentRole::Supervisor && cas_observe::harness_observation::context_limit_exceeded(value, self.source.cli);
        if agent.role == AgentRole::Supervisor
            && let Some(mut usage) = cas_observe::context_usage::context_usage(value, self.source.cli)
        {
            // Agy declares each row's window from its own model, so a previous model's window must
            // not survive a switch to an unknown one.
            let carried = self.context_usage
                .filter(|_| self.source.cli != cas_mux::SupervisorCli::Agy)
                .and_then(|previous| previous.model_context_window);
            usage.model_context_window = usage.model_context_window
                .or(carried)
                .or_else(|| {
                    (self.source.cli == cas_mux::SupervisorCli::Grok)
                        .then(|| cas_observe::context_usage::grok_context_window(&self.path))
                        .flatten()
                });
            self.context_usage = Some(usage);
        }
        self.context_exhausted |= hard_limit;
        if kind == "session_meta" && self.source.cli == cas_mux::SupervisorCli::Codex {
            self.native_session = value.pointer("/payload/id").and_then(Value::as_str).map(str::to_owned);
        }
        if self.source.cli == cas_mux::SupervisorCli::Claude {
            let content = value.pointer("/message/content").unwrap_or(&Value::Null);
            if kind == "user" {
                let results = content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["type"] == "tool_result")
                    .collect::<Vec<_>>();
                if !results.is_empty() {
                    if let Some(turn) = &mut self.pending {
                        for result in results {
                            turn.tool_timing.settle(result["tool_use_id"].as_str(), at);
                            if let Some(id) = result["tool_use_id"].as_str() {
                                turn.settle(id, result, true);
                            }
                        }
                    }
                    return;
                }
                let prompt = text(content);
                if launch_context(&prompt) {
                    return;
                }
                if let Some(id) = value
                    .get("promptId")
                    .or_else(|| value.get("uuid"))
                    .and_then(Value::as_str)
                    && self.pending.as_ref().is_none_or(|turn| turn.id != id)
                {
                    // A fresh native input abandons an unfinished prior turn.
                    self.pending = Some(Pending::new(id, at, self.usage));
                }
                if let Some(turn) = &mut self.pending {
                    // Claude stamps harness-generated input, e.g. a
                    // background-task notification, with its origin kind.
                    let origin = value.pointer("/origin/kind").and_then(Value::as_str);
                    turn.attribute(root, &prompt, origin, agent, session, queue, agents);
                }
            } else if kind == "assistant" {
                if let Some(turn) = &mut self.pending {
                    if let (Some(id), Some(usage)) = (
                        value.pointer("/message/id").and_then(Value::as_str),
                        value.pointer("/message/usage"),
                    ) {
                        if let (Some(i), Some(o)) = (
                            usage["input_tokens"].as_u64(),
                            usage["output_tokens"].as_u64(),
                        ) {
                            // Cached input is also model input, reported separately by Claude.
                            let i = i
                                .saturating_add(
                                    usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                                )
                                .saturating_add(
                                    usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                                );
                            turn.messages.insert(id.to_owned(), (i, o));
                            turn.cached.insert(
                                id.to_owned(),
                                usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                            );
                        }
                    }
                    if let Some(model) = value.pointer("/message/model").and_then(Value::as_str) {
                        turn.model = Some(model.to_owned());
                    }
                    for part in content.as_array().into_iter().flatten() {
                        match part["type"].as_str() {
                            Some("tool_use") => turn.tool_timing.call(part["id"].as_str(), at),
                            Some("server_tool_use") => turn.tool_timing.incomplete = true,
                            _ => {}
                        }
                        if part["type"] == "tool_use"
                            && let (Some(id), Some(name)) =
                                (part["id"].as_str(), part["name"].as_str())
                        {
                            turn.call(id, name, &part["input"]);
                        }
                    }
                    if hard_limit || value
                        .pointer("/message/stop_reason")
                        .and_then(Value::as_str)
                        == Some("end_turn")
                    {
                        turn.reply(content);
                        // Thinking-only end_turn rows precede a final text row in some harness versions.
                        if hard_limit || !text(content).is_empty() {
                            self.complete(at, root);
                        }
                    }
                }
            } else if kind == "system" && value["subtype"] == "turn_duration" {
                self.complete(at, root);
            }
            return;
        }
        if self.source.cli == cas_mux::SupervisorCli::Grok {
            self.grok(value, at, root, agent, session, queue, agents);
            return;
        }
        if self.source.cli == cas_mux::SupervisorCli::Agy {
            self.agy(value, at, root, agent, session, queue, agents);
            return;
        }
        if self.source.cli == cas_mux::SupervisorCli::OpenCode {
            self.opencode(value, at, root, agent, session, queue, agents);
            return;
        }
        if self.source.cli != cas_mux::SupervisorCli::Codex {
            return;
        }
        let payload = &value["payload"];
        let entry = payload["type"].as_str().unwrap_or("");
        if kind == "event_msg" {
            match entry {
                "task_started" | "turn_started" => {
                    if let Some(id) = payload["turn_id"].as_str()
                        && self.pending.as_ref().is_none_or(|turn| turn.id != id)
                    {
                        let mut turn = Pending::new(id, at, self.usage);
                        turn.cached_baseline = self.cached_usage;
                        self.pending = Some(turn);
                    }
                }
                "token_count" => {
                    let usage = &payload["info"]["total_token_usage"];
                    if let (Some(i), Some(o)) = (
                        usage["input_tokens"].as_u64(),
                        usage["output_tokens"].as_u64(),
                    ) {
                        self.usage = (i, o);
                        let cached = usage["cached_input_tokens"].as_u64();
                        self.cached_usage = cached.unwrap_or(self.cached_usage);
                        if let Some(turn) = &mut self.pending {
                            turn.cached_total = cached.and_then(|c| c.checked_sub(turn.cached_baseline));
                            turn.usage = i
                                .checked_sub(turn.baseline.0)
                                .zip(o.checked_sub(turn.baseline.1));
                        }
                    }
                }
                "thread_settings_applied" if payload["thread_id"].as_str().is_some_and(|id| self.native_session.as_deref() == Some(id)) => {
                    let settings = &payload["thread_settings"];
                    if let Some(model) = settings["model"].as_str() {
                        self.applied_settings = Some((model.to_owned(), settings["reasoning_effort"].as_str().map(str::to_owned)));
                    }
                }
                "task_complete" | "turn_complete" | "turn_completed" | "turn_aborted" => {
                    if let Some(turn) = &mut self.pending
                        && payload["turn_id"].as_str().is_none_or(|id| id == turn.id)
                    {
                        // The provider's refusal ends the turn with its message in place of the
                        // model's reply.
                        turn.refusal = payload["error"]["message"].as_str()
                            .filter(|message| is_provider_policy_refusal(message))
                            .map(str::to_owned);
                        self.complete(at, root);
                    }
                }
                _ => {}
            }
        } else if kind == "turn_context" {
            if let Some(turn) = &mut self.pending {
                turn.model = payload["model"].as_str().map(str::to_owned);
                turn.effort = payload["effort"].as_str().map(str::to_owned);
            }
        } else if kind == "response_item"
            && let Some(turn) = &mut self.pending
        {
            match entry {
                "message" if payload["role"] == "user" && turn.wake.is_none() => {
                    turn.attribute(root, &text(&payload["content"]), None, agent, session, queue, agents);
                }
                "message"
                    if payload["role"] == "assistant" && payload["phase"] == "final_answer" =>
                {
                    turn.reply(&payload["content"])
                }
                "function_call" | "custom_tool_call" => {
                    turn.tool_timing.call(payload["call_id"].as_str(), at);
                    if let Some(id) = payload["call_id"].as_str() {
                        let (name, input) = codex_call(payload);
                        turn.call(id, &name, &input);
                    }
                }
                "function_call_output" | "custom_tool_call_output" => {
                    turn.tool_timing.settle(payload["call_id"].as_str(), at);
                    if let Some(id) = payload["call_id"].as_str() {
                        turn.settle(id, &payload["output"], true);
                    }
                }
                "web_search_call" | "local_shell_call" | "image_generation_call" => {
                    turn.tool_timing.incomplete = true;
                }
                _ => {}
            }
        }
    }

    /// An agy turn runs from a prompt step to the planner response that makes no tool call. Each
    /// planner response reports its own usage. A tool call has no id, but the result of a
    /// response's `n`th call is the step `n + 1` after it, so that step index is its id.
    #[allow(clippy::too_many_arguments)]
    fn agy(
        &mut self,
        value: &Value,
        at: Option<DateTime<Utc>>,
        root: &Path,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        let step = cas_observe::harness_observation::agy_step(value);
        let index = value["step_index"].as_u64();
        if cas_observe::harness_observation::agy_starts_turn(value, self.pending.is_some()) {
            let mut turn = Pending::new(&index.unwrap_or_default().to_string(), at, self.usage);
            // Between turns, a system message re-invokes the model with a finished background task.
            let origin = (value["type"] == "SYSTEM_MESSAGE").then_some("task-notification");
            turn.attribute(root, &text(&value["content"]), origin, agent, session, queue, agents);
            self.pending = Some(turn);
            return;
        }
        let Some(turn) = &mut self.pending else { return };
        let Some(index) = index else { return };
        match value["type"].as_str() {
            Some("PLANNER_RESPONSE") => {
                if let (Some(input), Some(output)) = (value["input_tokens"].as_u64(), value["output_tokens"].as_u64()) {
                    // Cached input is also model input, reported separately.
                    let cached = value["cache_read_tokens"].as_u64().unwrap_or(0);
                    turn.messages.insert(index.to_string(), (input.saturating_add(cached), output));
                    turn.cached.insert(index.to_string(), cached);
                }
                if let Some(model) = value["model"].as_str() {
                    turn.model = Some(model.to_owned());
                }
                for (n, call) in value["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    let (name, input) = agy_call(call);
                    let native_id = call.get("id").and_then(Value::as_str);
                    turn.call_with_native_id(&(index + 1 + n as u64).to_string(), native_id, &name, &input);
                }
            }
            Some("GENERIC") if value["status"] == "DONE" => turn.settle(&index.to_string(), value, true),
            Some("GENERIC") => {
                turn.calls.remove(&index.to_string());
                turn.shell_skill_calls.remove(&index.to_string());
            }
            _ => {}
        }
        if step == AgyStep::TurnEnd {
            turn.reply(&value["content"]);
            self.complete(at, root);
        }
    }

    fn opencode(
        &mut self,
        value: &Value,
        at: Option<DateTime<Utc>>,
        root: &Path,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        let kind = value["type"].as_str().unwrap_or_default();
        if kind == "turn_started" {
            // Older plugin transcripts had a timestamp but no native event ID.
            let Some(id) = value["id"].as_str().or_else(|| value["timestamp"].as_str()) else {
                return;
            };
            self.pending = Some(Pending::new(id, at, (0, 0)));
        }
        let Some(turn) = &mut self.pending else {
            return;
        };
        match kind {
            "prompt" => turn.attribute(
                root, value["text"].as_str().unwrap_or_default(), None, agent, session, queue, agents,
            ),
            "step_usage" => {
                let tokens = &value["tokens"];
                if let (Some(id), Some(input), Some(output)) =
                    (value["id"].as_str(), tokens["input"].as_u64(), tokens["output"].as_u64())
                {
                    // OpenCode separates cached input and reasoning from visible tokens.
                    let read = tokens["cache"]["read"].as_u64().unwrap_or_default();
                    let write = tokens["cache"]["write"].as_u64().unwrap_or_default();
                    let reasoning = tokens["reasoning"].as_u64().unwrap_or_default();
                    turn.messages.insert(
                        id.to_owned(),
                        (input.saturating_add(read).saturating_add(write), output.saturating_add(reasoning)),
                    );
                    turn.cached.insert(id.to_owned(), read);
                }
                let model = &value["model"];
                if let (Some(provider), Some(id)) = (model["providerID"].as_str(), model["id"].as_str()) {
                    turn.model = Some(format!("{provider}/{id}"));
                    turn.effort = model["variant"].as_str().map(str::to_owned);
                }
            }
            "tool_started" => {
                // The transcript reports hook completion but has no shell exit code.
                if let (Some(id), Some(name)) = (value["id"].as_str(), value["name"].as_str())
                    && let Some(action) = candidate(name, &value["input"])
                {
                    turn.calls.insert(id.to_owned(), action);
                }
            }
            "tool_ended" => {
                if let Some(id) = value["id"].as_str()
                    && let Some((action, false)) = turn.calls.remove(id)
                    && value["error"].as_bool() == Some(false)
                {
                    turn.actions.insert(action);
                }
            }
            "turn_ended" => {
                if value["outcome"] == "succeeded" {
                    turn.reply(&value["text"]);
                }
                self.complete(at, root);
            }
            _ => {}
        }
    }

    /// Grok ACP completion includes usage and prompt id. Its events.jsonl
    /// turn_ended is a liveness signal, not a second model turn.
    fn grok(
        &mut self,
        value: &Value,
        at: Option<DateTime<Utc>>,
        root: &Path,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        let params = &value["params"];
        if params["sessionId"]
            .as_str()
            .is_some_and(|id| id != self.source.harness_session)
        {
            return;
        }
        let update = &params["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or("");
        let meta = &params["_meta"];
        if !matches!(
            kind,
            "user_message_chunk"
                | "agent_message_chunk"
                | "tool_call"
                | "tool_call_update"
                | "turn_completed"
        ) {
            return;
        }
        if self.pending.is_none() {
            let id = update["prompt_id"]
                .as_str()
                .or_else(|| meta["promptId"].as_str())
                .unwrap_or("pending");
            let start = meta["turnStartMs"]
                .as_i64()
                .and_then(DateTime::from_timestamp_millis)
                .or_else(|| {
                    at.zip(update["elapsed_ms"].as_i64())
                        .map(|(at, ms)| at - chrono::Duration::milliseconds(ms))
                })
                .or(at);
            self.pending = Some(Pending::new(id, start, (0, 0)));
        }
        let Some(turn) = &mut self.pending else {
            return;
        };
        if let Some(id) = meta["promptId"].as_str() {
            turn.id = id.to_owned();
        }
        if let Some(start) = meta["turnStartMs"]
            .as_i64()
            .and_then(DateTime::from_timestamp_millis)
        {
            turn.started = Some(start);
        }
        match kind {
            "user_message_chunk" if turn.wake.is_none() => {
                turn.attribute(
                    root,
                    update["content"]["text"].as_str().unwrap_or(""),
                    None,
                    agent,
                    session,
                    queue,
                    agents,
                );
            }
            "agent_message_chunk" if turn.may_answer => {
                // Bounded streaming ack detection; discarded at completion.
                let chunk = update["content"]["text"].as_str().unwrap_or("");
                if turn.reply.len() + chunk.len() <= 256 {
                    turn.reply.push_str(chunk);
                } else {
                    turn.actions.insert(TurnAction::Answer);
                }
            }
            "tool_call" | "tool_call_update" => {
                if let Some(id) = update["toolCallId"].as_str() {
                    if let Some(name) = update["_meta"]["x.ai/tool"]["name"].as_str() {
                        turn.call(id, name, &update["rawInput"]);
                    }
                    match update["status"].as_str() {
                        Some("completed") => turn.settle(id, &update["rawOutput"], true),
                        Some("failed" | "cancelled") => {
                            turn.calls.remove(id);
                            turn.shell_skill_calls.remove(id);
                        }
                        _ => {}
                    }
                }
            }
            "turn_completed" => {
                let Some(id) = update["prompt_id"]
                    .as_str()
                    .or_else(|| meta["promptId"].as_str())
                else {
                    return;
                };
                turn.id = id.to_owned();
                turn.ended = meta["agentTimestampMs"].as_i64().and_then(DateTime::from_timestamp_millis);
                turn.usage = update["usage"]["inputTokens"]
                    .as_u64()
                    .zip(update["usage"]["outputTokens"].as_u64());
                let reply = Value::String(std::mem::take(&mut turn.reply));
                turn.reply(&reply);
                self.complete(at, root);
            }
            _ => {}
        }
    }

    fn refresh(
        &mut self,
        root: &Path,
        agent: &Agent,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) -> std::io::Result<()> {
        self.caught_up = false;
        self.identity = crate::agent_model::AgentModel::from_agent(agent);
        self.lane = agent.metadata.get("worker_lane").filter(|lane| !lane.is_empty()).cloned();
        self.legacy_actors = agents.iter().filter(|a| a.cc_session_id.as_deref().unwrap_or(&a.id) == self.source.harness_session)
            .map(|a| a.id.clone()).collect();
        self.worker_name = (agent.role == AgentRole::Worker).then(|| agent.name.clone());
        self.flush(root);
        // Backpressure bounds memory on a temporarily unavailable local store.
        if self.outbox.len() >= 512 {
            return Ok(());
        }
        let mut file = std::fs::File::open(&self.path)?;
        let metadata = file.metadata()?;
        let created = metadata.created().ok();
        let modified = metadata.modified().ok();
        if self.created != created
            || metadata.len() < self.offset
            || (metadata.len() == self.offset && self.modified != modified)
        {
            self.offset = 0;
            self.pending = None;
            self.usage = (0, 0);
            self.cached_usage = 0;
            self.context_usage = None;
            self.context_exhausted = false;
            self.clear_boundary = None;
            self.applied_settings = None;
            self.refusal_streak = None;
            self.refused.clear();
            self.credited_launch = None;
            self.agy_cmd_occurrences.clear();
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = self.before_read.take() {
            hook(&self.path);
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        // Bound one off-loop pass; resume exactly where this pass stops.
        let mut read = 0;
        while read < 8 * 1024 * 1024 && self.outbox.len() < 512 {
            line.clear();
            let count = reader.read_line(&mut line)?;
            if count == 0 || !line.ends_with('\n') {
                break;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                self.line(&value, root, agent, session, queue, agents);
            }
            #[cfg(any(test, feature = "test-support"))]
            {
                self.bytes_read += count as u64;
            }
            self.offset += count as u64;
            read += count;
        }
        // Appends may have been consumed after the initial metadata snapshot.
        // Cache metadata from the file just read, so the next idle poll cannot
        // mistake that append for a same-length rewrite and replay the file.
        let after = reader.get_ref().metadata()?;
        self.caught_up = self.offset == after.len();
        self.created = after.created().ok();
        self.modified = after.modified().ok();
        if self.caught_up && self.since.is_none()
            && let Some((model, effort)) = self.applied_settings.take()
        {
            let live_registrations_of_this_thread = agents.iter().filter(|row| {
                row.is_alive() && row.role == agent.role && row.factory_session == agent.factory_session
                    && self.legacy_actors.contains(&row.id)
            });
            for row in live_registrations_of_this_thread {
                let recorded = crate::agent_model::AgentModel::from_agent(row);
                if (recorded.model.as_deref(), recorded.effort.as_deref()) != (Some(model.as_str()), effort.as_deref()) {
                    let (root, id, model, effort) = (root.to_owned(), row.id.clone(), model.clone(), effort.clone());
                    let _ = on_writer(MIRROR_WRITE, move || {
                        crate::agent_model::record(&root, &id, Some(model.as_str()), effort.as_deref());
                    });
                }
            }
        }
        Ok(())
    }
}

/// A recorded supervisor turn may start the automatic handoff and clear; a queued clear is
/// confirmed from the new transcript.
fn auto_clear(root: &Path, session: &str, agent: &Agent, cursor: &mut Cursor) {
    use crate::supervisor_auto_clear as auto;
    if !cursor.caught_up { return; }
    let Some(at) = cursor.clear_boundary else { return; };
    let (root, session, agent) = (root.to_owned(), session.to_owned(), agent.clone());
    let (cli, harness_session) = (cursor.source.cli, cursor.source.harness_session.clone());
    let usage = cursor.context_usage.map(|usage| auto::ContextOccupancy {
        input_tokens: usage.input_tokens,
        model_context_window: usage.model_context_window,
    });
    let (hard_limit, mid_turn) = (cursor.context_exhausted, cursor.pending.is_some());
    let advanced = on_writer(MIRROR_WRITE, move || {
        auto::on_turn_end(&root, job_thread_prompt_queue(&root)?.as_ref(), &auto::TurnEnd {
            agent: &agent,
            cli,
            factory_session: &session,
            harness_session: &harness_session,
            usage,
            hard_limit,
            at,
            mid_turn,
        })
    });
    match advanced.and_then(|advanced| advanced) {
        Ok(false) => cursor.clear_boundary = None,
        Ok(true) => {}
        Err(error) => tracing::warn!(%error, "automatic supervisor clear step deferred"),
    }
}

fn source_key(source: &SupervisorSource) -> String {
    format!("{}|{}|{}", source.cli.backend().name(), source.account_dir.as_deref().unwrap_or(""), source.harness_session)
}

fn resolve_agy_transcript_path(source: &SupervisorSource) -> Option<PathBuf> {
    cas_observe::transcripts::resolve_worker_transcript_path_for_account(
            None,
            &source.harness_session,
            cas_mux::SupervisorCli::Agy,
            None,
        )
        .or_else(|| {
            (source.agent_id != source.harness_session)
                .then(|| {
                    cas_observe::transcripts::resolve_worker_transcript_path_for_account(
                        None,
                        &source.agent_id,
                        cas_mux::SupervisorCli::Agy,
                        None,
                    )
                })
                .flatten()
        })
}

impl Scanner {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn bytes_read(&self) -> u64 {
        self.cursors.values().map(|cursor| cursor.bytes_read).sum()
    }
    /// The 30-second retry after an unresolved transcript has elapsed.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn expire_misses(&mut self) {
        self.misses.clear();
    }
    pub(super) fn scan(
        &mut self,
        root: &Path,
        project: &Path,
        session: &str,
        queue: &dyn PromptQueueStore,
        agents: &[Agent],
    ) {
        let scope = WorkEventScope::from_agents(session, agents);
        let mut sources = scope
            .supervisors
            .into_iter()
            .chain(scope.workers)
            .collect::<Vec<_>>();
        sources.sort_by_key(|source| agents.iter().find(|a| a.id == source.agent_id).map(|a| a.registered_at));
        let sources: std::collections::BTreeMap<_, _> = sources.into_iter()
            .map(|source| (source_key(&source), source)).collect();
        self.cursors
            .retain(|id, _| sources.contains_key(id));
        self.misses
            .retain(|id, _| sources.contains_key(id));
        for (key, source) in sources {
            if !matches!(
                source.cli,
                cas_mux::SupervisorCli::Claude
                    | cas_mux::SupervisorCli::Codex
                    | cas_mux::SupervisorCli::Grok
                    | cas_mux::SupervisorCli::Agy
                    | cas_mux::SupervisorCli::OpenCode
            ) {
                continue;
            }
            let Some(agent) = agents.iter().find(|a| a.id == source.agent_id) else {
                continue;
            };
            let moved = source.cli == cas_mux::SupervisorCli::Agy
                && self.cursors.get(&key).is_some_and(|cursor| {
                    resolve_agy_transcript_path(&source)
                        .is_some_and(|path| path != cursor.path)
                });
            if moved
                || self
                    .cursors
                    .get(&key)
                    .is_some_and(|c| !c.path.is_file())
            {
                self.cursors.remove(&key);
            }
            if !self.cursors.contains_key(&key) {
                if self
                    .misses
                    .get(&key)
                    .is_some_and(|(prior, until)| prior == &source && Instant::now() < *until)
                {
                    continue;
                }
                let synthetic = source.cli == cas_mux::SupervisorCli::Codex
                    && source.harness_session.starts_with("codex-");
                let path = if synthetic && self.since.is_some() {
                    self.replay_paths.get(&agent.id).cloned()
                } else if synthetic {
                    let startup_id = queue
                        .latest_from_source_to_targets(
                            super::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
                            &[&source.agent_name],
                            Some(session),
                        )
                        .ok()
                        .flatten()
                        .filter(|r| r.origin == Some(QueueOrigin::Daemon))
                        .map(|r| r.id);
                    // Native Codex workers launch in their registered worktree,
                    // while the supervisor keeps the factory project cwd.
                    let cwd = if agent.role == AgentRole::Worker {
                        agent.metadata.get("clone_path").map(String::as_str)
                            .or_else(|| project.to_str())
                    } else {
                        project.to_str()
                    };
                    cwd.and_then(|cwd| {
                        cas_observe::transcripts::resolve_codex_mirror_transcript(
                            Some(cwd),
                            source.account_dir.as_deref(),
                            &|path| {
                                (agent.role == AgentRole::Worker
                                    && codex_rollout_launched_as(path, &source.harness_session))
                                    || (codex_rollout_owns_recipient(
                                        path,
                                        queue,
                                        session,
                                        &source.agent_name,
                                        startup_id,
                                        agent.role == AgentRole::Supervisor,
                                        &self.ownership,
                                    ) && (agent.role != AgentRole::Worker
                                        || launched_by_registration(path, agent, agents)))
                            },
                        )
                    })
                } else if source.cli == cas_mux::SupervisorCli::OpenCode {
                    cas_observe::opencode_liveness::transcript_path(root, &source.harness_session)
                } else if let Some(account) = source.account_dir.as_deref()
                    // agy keeps one state directory; only its hooks' record names the conversation.
                    .filter(|_| source.cli != cas_mux::SupervisorCli::Agy)
                {
                    // The generic worker resolver honors named accounts only
                    // for Codex. Bind this scanner to every explicit account.
                    let directory = if source.cli == cas_mux::SupervisorCli::Claude {
                        "projects"
                    } else {
                        "sessions"
                    };
                    transcript_path_from_resolution(resolve_transcript_in_roots(
                        &[PathBuf::from(account).join(directory)],
                        project.to_str(),
                        &source.harness_session,
                        source.cli,
                    ))
                } else if source.cli == cas_mux::SupervisorCli::Agy {
                    resolve_agy_transcript_path(&source)
                } else {
                    cas_observe::transcripts::resolve_worker_transcript_path_for_account(
                        project.to_str(), &source.harness_session, source.cli, None)
                };
                let Some(path) = path else {
                    self.misses.insert(
                        key.clone(),
                        (source, Instant::now() + Duration::from_secs(30)),
                    );
                    continue;
                };
                self.misses.remove(&key);
                self.cursors
                    .insert(key.clone(), Cursor::new(source.clone(), path));
            }
            if let Some(cursor) = self.cursors.get_mut(&key) {
                cursor.source = source;
                cursor.since = self.since;
                #[cfg(any(test, feature = "test-support"))]
                {
                    cursor.before_read = self.before_read.take();
                }
                if let Err(error) = cursor.refresh(root, agent, session, queue, agents) {
                    tracing::debug!(%error, "turn ledger transcript read deferred");
                }
                if self.since.is_none() && agent.role == AgentRole::Supervisor && agent.is_alive() {
                    auto_clear(root, session, agent, cursor);
                }
                // Alert in transcript order once every read turn is recorded;
                // a failed write keeps that refusal and the ones after it.
                if self.since.is_none() && agent.is_alive() && cursor.caught_up && cursor.outbox.is_empty() {
                    while let Some(refusal) = cursor.refused.front().cloned() {
                        let (root, session, agent) = (root.to_owned(), session.to_owned(), agent.clone());
                        let alerted = on_writer(MIRROR_WRITE, move || {
                            super::provider_refusal::alert(&root, &session, &agent, &refusal)
                        });
                        if !alerted.unwrap_or(false) { break; }
                        cursor.refused.pop_front();
                    }
                }
            }
        }
    }
}

/// Codex can write a rollout's `session_meta` before the worker registers.
const ROLLOUT_REGISTRATION_SKEW: chrono::Duration = chrono::Duration::seconds(10);

/// Every respawn of a worker keeps the name its envelopes address and has no startup envelope of
/// its own, so envelope ownership cannot tell incarnations apart. A rollout belongs to the latest
/// registration of the worker made no more than the skew after the rollout started.
fn launched_by_registration(path: &Path, agent: &Agent, agents: &[Agent]) -> bool {
    let Some(started) = rollout_started_at(path) else { return false };
    let launch = |registered: DateTime<Utc>| registered - ROLLOUT_REGISTRATION_SKEW;
    let successor = agents.iter()
        .filter(|other| other.name == agent.name && other.role == agent.role
            && other.factory_session == agent.factory_session
            && other.registered_at > agent.registered_at)
        .map(|other| other.registered_at)
        .min();
    started >= launch(agent.registered_at) && successor.is_none_or(|next| started < launch(next))
}

/// Codex stamps its launch on the rollout's first line; a rollout without one
/// falls back to the file's creation time.
fn rollout_started_at(path: &Path) -> Option<DateTime<Utc>> {
    let mut line = String::new();
    BufReader::new(std::fs::File::open(path).ok()?).read_line(&mut line).ok()?;
    serde_json::from_str::<Value>(&line).ok()
        .and_then(|value| DateTime::parse_from_rfc3339(value.pointer("/payload/timestamp")?.as_str()?).ok())
        .map(|at| at.with_timezone(&Utc))
        .or_else(|| std::fs::metadata(path).ok()?.created().ok().map(DateTime::<Utc>::from))
}

/// A Codex worker's first non-context input is its startup turn, which names the launch's Cassy
/// session; its assignment arrives later through the gated queue. A worker refused on that startup
/// turn has had no queued envelope, so the turn is the only proof the rollout is its own.
fn codex_rollout_launched_as(path: &Path, harness_session: &str) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    for line in BufReader::new(file).lines().take(64) {
        let Ok(line) = line else { return false };
        if !line.contains("\"user\"") { continue; }
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        if value.get("type").and_then(Value::as_str) != Some("response_item")
            || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
            || value.pointer("/payload/role").and_then(Value::as_str) != Some("user")
        {
            continue;
        }
        let prompt = value.pointer("/payload/content").map(text).unwrap_or_default();
        if !launch_context(&prompt) {
            return cas_pty::codex_worker_startup_names_session(&prompt, harness_session);
        }
    }
    false
}

/// An actor unregistered since its wake is gone from the agent store, but its
/// retirement event keeps what a transcript replay needs: name, role, factory
/// session and harness session.
pub fn retired_agent(events: &dyn cas_store::EventStore, id: &str) -> Option<Agent> {
    let retired = events.list_for_entity(cas_types::EventEntityType::Agent, id, 64).ok()?.into_iter()
        .find(|event| event.event_type == cas_types::EventType::AgentShutdown)?;
    retired_identity(&retired)
}

/// The identity one retirement event recorded, or None when it predates them.
pub fn retired_identity(event: &cas_types::Event) -> Option<Agent> {
    let retired = event.metadata.as_ref()?.get("retired_agent")?;
    let field = |key: &str| retired.get(key).and_then(Value::as_str);
    let mut agent = Agent::new_with_role(event.entity_id.clone(), field("name")?.to_owned(), field("role")?.parse().ok()?);
    agent.status = cas_types::AgentStatus::Shutdown;
    agent.factory_session = field("factory_session").map(str::to_owned);
    agent.cc_session_id = field("cc_session_id").map(str::to_owned);
    agent.registered_at = DateTime::parse_from_rfc3339(field("registered_at")?).ok()?.with_timezone(&Utc);
    Some(agent)
}

/// Match the persisted turn identity when the registration has only a synthetic
/// Codex session ID. The latest startup envelope belongs to the live generation.
fn contains_recorded_codex_turn(
    path: &Path,
    agent: &Agent,
    harness_session: &str,
    scope: &str,
    recorded: &[QualityEvent],
) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut native_session = None;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if !line.contains("\"session_meta\"") && !line.contains("\"turn_id\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        let payload = &value["payload"];
        match value["type"].as_str() {
            Some("session_meta") => native_session = payload["id"].as_str().map(str::to_owned),
            Some("event_msg") if matches!(payload["type"].as_str(),
                Some("task_complete" | "turn_complete" | "turn_completed" | "turn_aborted")) => {
                let Some((at, turn)) = timestamp(&value).zip(payload["turn_id"].as_str()) else { continue };
                for old in recorded.iter().filter(|old| old.occurred_at.timestamp() == at.timestamp()) {
                    let native_session = native_session.as_deref().unwrap_or(harness_session);
                    let mut event = NewQualityEvent::new(format!("turn|codex|{native_session}|{turn}"), old.payload.clone());
                    event.scope = scope.to_owned();
                    if event.id() == old.id {
                        return true;
                    }
                    event.natural_key = format!("turn|{}|{harness_session}|{turn}", agent.id);
                    if event.id() == old.id {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Explicit historical replay uses the same readers, never auto-clear or a new
/// observer. Only retained transcripts and authenticated queue rows can enrich a wake.
pub fn backfill_quality_turns(root: &Path, since: DateTime<Utc>) -> anyhow::Result<usize> {
    let mut recorded = HashMap::<String, Vec<QualityEvent>>::new();
    for event in cas_store::quality_events_between(root, Some(since), None)? {
        if event.project_id.is_empty() && matches!(event.payload, QualityPayload::Turn { notice_kind: None, .. })
            && let Some(actor) = &event.actor {
            recorded.entry(actor.clone()).or_default().push(event);
        }
    }
    let mut agents = crate::store::open_agent_store(root)?.list(None)?;
    agents.retain(|agent| recorded.contains_key(&agent.id));
    let events = crate::store::open_event_store(root)?;
    let retired: Vec<_> = recorded.keys().filter(|id| !agents.iter().any(|agent| &agent.id == *id))
        .filter_map(|id| retired_agent(events.as_ref(), id)).collect();
    agents.extend(retired);
    let queue = crate::store::open_prompt_queue_store(root)?;
    let sessions: BTreeSet<_> = agents.iter().filter_map(|a| a.factory_session.clone()).collect();
    let scope = crate::quality_ledger::project_scope(root);
    let mut inserted = 0;
    for session in sessions {
        let sources = WorkEventScope::from_agents(&session, &agents);
        let replay_paths = sources.supervisors.into_iter().chain(sources.workers)
            .filter(|source| source.cli == cas_mux::SupervisorCli::Codex && source.harness_session.starts_with("codex-"))
            .filter_map(|source| {
                let agent = agents.iter().find(|agent| agent.id == source.agent_id)?;
                let path = cas_observe::transcripts::resolve_codex_mirror_transcript(None, source.account_dir.as_deref(), &|path| {
                    contains_recorded_codex_turn(path, agent, &source.harness_session, &scope, &recorded[&agent.id])
                })?;
                Some((source.agent_id, path))
            }).collect();
        let mut scanner = Scanner { since: Some(since), replay_paths, ..Scanner::default() };
        loop {
            let before: u64 = scanner.cursors.values().map(|c| c.offset).sum();
            scanner.scan(root, root.parent().unwrap_or(root), &session, queue.as_ref(), &agents);
            let after: u64 = scanner.cursors.values().map(|c| c.offset).sum();
            if after == before { break }
        }
        anyhow::ensure!(scanner.cursors.values().all(|c| c.outbox.is_empty()),
            "historical turn writes are pending; rerun ledger backfill after the store recovers");
        inserted += scanner.cursors.values().map(|c| c.inserted).sum::<usize>();
    }
    Ok(inserted)
}
