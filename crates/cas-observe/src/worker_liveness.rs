//! Bounded reads of a worker's transcript tail, and what its child processes did.

use std::io::{Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::Path;

use cas_factory_ops::worker_cli::worker_cli_from_agent;
use cas_mux::SupervisorCli;
use cas_runtime::agent_liveness::{RealProcessTable, find_worker_pid};
use cas_runtime::process_liveness::{
    pid_alive, pid_matches_fingerprint, process_commandline, read_pid_starttime,
};
use cas_runtime::worker_process::{process_parent, worker_child_samples, worker_cpu_samples};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::factory_auth_health::MODEL_REFUSAL_NEEDLES;
use crate::transcripts::{
    WorkerClonePathResolve, resolve_worker_clone_path, worker_status_cached_transcript_resolution_for_account,
    worker_status_path_from_resolution,
};
use crate::worker_git::{run_git, worktree_recent_edit_age};

pub const TAIL_BYTES: u64 = 256 * 1024;

/// Visits each JSON record in the bounded tail ([`read_jsonl_tail`]). The line
/// the window cut and an unterminated last line (still being written) are
/// skipped; malformed JSON is ignored. Invalid UTF-8 is decoded lossily, so a
/// record containing it is visited with U+FFFD in place of the bad bytes. A
/// concurrent append is seen on the next poll.
pub fn tail_records(path: &Path, mut visit: impl FnMut(&Value)) {
    let Some((_, tail)) = read_jsonl_tail(path, TAIL_BYTES) else {
        return;
    };
    // A last line without its newline is still being written.
    for line in tail.split_inclusive('\n').filter(|line| line.ends_with('\n')) {
        if let Ok(value) = serde_json::from_str(line) {
            visit(&value);
        }
    }
}

/// The last `window` bytes of an append-only JSONL transcript, as text, with
/// the byte offset they start at (cas-b76b). Never more than the window, even
/// while the file grows. A window that starts inside a line drops that cut
/// line; one that starts exactly on a line boundary keeps its first line. The
/// seek point may split a UTF-8 character, so the bytes are decoded lossily.
pub fn read_jsonl_tail(path: &Path, window: u64) -> Option<(u64, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(window);
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(window + (start - from)).read_to_end(&mut bytes).ok()?;
    if start > 0 {
        let cut = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |newline| newline + 1);
        bytes.drain(..cut);
    }
    Some((start, String::from_utf8_lossy(&bytes).into_owned()))
}

/// A standalone rollout `error` ends the turn only as budget exhaustion or a
/// fatal provider refusal; any other error is one the turn can recover from.
pub fn codex_error_is_terminal(value: &Value) -> bool {
    use crate::factory_auth_health::{CodexRecordVerdict, codex_record_verdict};
    codex_budget_terminal(value) || matches!(codex_record_verdict(value), CodexRecordVerdict::Fatal(_))
}

pub const BUDGET_NEEDLES: [&str; 3] = [
    "rolloutbudgetexceeded",
    "rollout_budget_exceeded",
    "rollout token budget",
];

pub fn codex_budget_terminal(value: &Value) -> bool {
    let payload = &value["payload"];
    let reason = payload["reason"].as_str().unwrap_or_default();
    if reason == "budget_limited" || reason == "budget" {
        return true;
    }
    // Codex also exposes rolloutBudgetExceeded through its error information;
    // tolerate both the structured and human-readable terminal forms.
    ["error", "message", "codex_error_info"]
        .into_iter()
        .any(|field| {
            let body = payload[field].to_string().to_ascii_lowercase();
            BUDGET_NEEDLES.iter().any(|needle| body.contains(needle))
        })
}

/// Last measured advancement from a still-owned child incarnation. Two
/// readers share the timestamp, so a status read cannot consume a watchdog's
/// delta. A cold sample, changed session/PID, exited child or service heartbeat
/// supplies no progress. No transcript or arbitrary checkout mtime is trusted.
pub fn child_progress(agent: &cas_types::Agent, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let registered = agent.pid?;
    let expected = agent.pid_starttime?;
    if !pid_matches_fingerprint(registered, expected) { return None; }
    if agent.machine_id.as_ref().is_some_and(|machine| machine != &cas_types::Agent::get_or_generate_machine_id()) {
        return None;
    }
    let root = if let Some(parent) = agent.ppid {
        if !descends_from_harness(registered, parent) { return None; }
        parent
    } else { registered };
    if !process_commandline(root).is_some_and(|raw| is_harness_command(&raw)) { return None; }
    let start = read_pid_starttime(root)?;
    let current = worker_child_samples(root)?;
    if !pid_matches_fingerprint(registered, expected)
        || read_pid_starttime(root) != Some(start) { return None; }
    #[derive(Clone)]
    struct Sample { start: u64, cpu: u64, written: u64, advanced: Option<DateTime<Utc>> }
    type Samples = std::collections::HashMap<u32, Sample>;
    static SAMPLES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Samples>>> =
        std::sync::LazyLock::new(Default::default);
    let key = format!("{}:{:?}:{}:{root}:{start}", agent.id, agent.factory_session, agent.registered_at);
    let mut all = SAMPLES.lock().ok()?;
    if all.len() > 128 { all.clear(); }
    let samples = all.entry(key).or_default();
    let mut next = Samples::new();
    for (pid, start, cpu, written) in current {
        let prior = samples.get(&pid).filter(|old| old.start == start);
        let advanced = prior.and_then(|old| {
            if cpu > old.cpu || written > old.written { Some(now) } else { old.advanced }
        });
        next.insert(pid, Sample { start, cpu, written, advanced });
    }
    *samples = next;
    samples.values().filter_map(|sample| sample.advanced).filter(|at| *at <= now).max()
}

/// The registered PID is the MCP child. `cas serve` runs a frontend that owns
/// a `--backend` grandchild, so the harness the row names as `ppid` can sit two
/// hops above the registered PID (cas-8ea3). Only `cas serve` hops may sit
/// between them, so an unrelated process is never mistaken for the owner.
fn descends_from_harness(registered: u32, harness: u32) -> bool {
    let mut at = registered;
    for _ in 0..3 {
        let Some(up) = process_parent(at) else { return false };
        if up == harness { return true; }
        if !process_commandline(up).is_some_and(|raw| crate::agent_id::is_cas_serve(&raw)) { return false; }
        at = up;
    }
    false
}

pub fn is_harness_command(raw: &[u8]) -> bool {
    let command = String::from_utf8_lossy(raw);
    // The ACP pane host is the harness process of its pane.
    if command.split('\0').skip(1).take(2).eq(["factory", "acp-host"]) {
        return true;
    }
    command.split('\0').take(2).any(|arg| {
        let name = Path::new(arg)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        // codex-code-mode-host inherits the worker identity but is a tool
        // sidecar, so accepting arbitrary codex-* names recreates false life.
        matches!(name, "codex" | "claude" | "grok" | "opencode" | "agy")
    })
}

const LONG_RECORD_PREFIX: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// cas-5129 (GH #1054): a live Claude harness with no transcript yet. Its
    /// session has never received a prompt, which is not the same as working.
    AwaitingFirstPrompt,
    Executing,
    WaitingForInput,
    BudgetAborted,
    Stalled,
    Dead,
}
impl Liveness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingFirstPrompt => "awaiting_first_prompt",
            Self::Executing => "executing",
            Self::WaitingForInput => "waiting_for_input",
            Self::BudgetAborted => "budget_aborted",
            Self::Stalled => "stalled",
            Self::Dead => "dead",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub state: Liveness,
    pub evidence: String,
}
impl Observation {
    pub fn summary(&self, name: &str) -> String {
        format!("liveness: {} | {name}", self.state.as_str())
    }
    pub fn detail(&self) -> String {
        format!("liveness: {} ({})", self.state.as_str(), self.evidence)
    }
}

#[derive(Debug, Clone)]
pub struct ProcessEvidence {
    // None means unavailable, not exited.
    pub alive: Option<bool>,
    pub cpu_busy: Option<bool>,
    pub detail: String,
}

#[derive(Debug, Clone)]
struct TurnEvent {
    at: DateTime<Utc>,
    state: Liveness,
    kind: String,
}

/// Native background tools outlive their foreground turn. Only a launch
/// result bound to this transcript's tool call, or one naming its
/// `backgroundTaskId`, owns a job; a completion for
/// another job cannot clear it. The bounded tail never guesses missing launches.
#[derive(Default)]
struct BackgroundJobs {
    tools: std::collections::HashSet<String>,
    running: std::collections::HashMap<String, DateTime<Utc>>,
}
impl BackgroundJobs {
    fn record(&mut self, value: &Value) {
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        if value.get("type").and_then(Value::as_str) == Some("attachment")
            && value.pointer("/attachment/type").and_then(Value::as_str) == Some("queued_command")
            && let Some(text) = value.pointer("/attachment/prompt").and_then(Value::as_str)
        {
            self.notification(text);
        }
        let Some(content) = value.pointer("/message/content") else {
            return;
        };
        if let Some(parts) = content.as_array() {
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("tool_use")
                    && matches!(
                        part.get("name").and_then(Value::as_str),
                        Some("Bash" | "Task" | "Agent")
                    )
                    && part
                        .pointer("/input/run_in_background")
                        .and_then(Value::as_bool)
                        == Some(true)
                    && let Some(id) = part.get("id").and_then(Value::as_str)
                {
                    self.tools.insert(id.into());
                }
                // A foreground command Claude moved to the background by itself
                // was never asked to run there; only the structured result says so.
                if part.get("type").and_then(Value::as_str) == Some("tool_result")
                    && let Some(id) = value
                        .pointer("/toolUseResult/backgroundTaskId")
                        .and_then(Value::as_str)
                    && let Some(at) = record_timestamp(value)
                {
                    self.running.insert(id.into(), at);
                }
                if part.get("type").and_then(Value::as_str) == Some("tool_result")
                    && part
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| self.tools.remove(id))
                    && part.get("is_error").and_then(Value::as_bool) != Some(true)
                    && let Some(text) = part.get("content").and_then(Value::as_str)
                {
                    for marker in ["Command running in background with ID: ", "agentId: "] {
                        if let Some(id) = text
                            .split_once(marker)
                            .and_then(|(_, rest)| rest.split_whitespace().next())
                        {
                            if let Some(at) = record_timestamp(value) {
                                self.running.insert(id.trim_end_matches('.').into(), at);
                            }
                        }
                    }
                }
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    self.notification(text);
                }
            }
        } else if let Some(text) = content.as_str() {
            self.notification(text);
        }
    }
    fn notification(&mut self, text: &str) {
        if text.contains("<task-notification>")
            && ["completed", "failed", "killed"]
                .iter()
                .any(|status| text.contains(&format!("<status>{status}</status>")))
            && let Some(id) = text
                .split_once("<task-id>")
                .and_then(|(_, rest)| rest.split_once("</task-id>"))
                .map(|(id, _)| id)
        {
            self.running.remove(id);
        }
    }
}

/// A Codex rollout record's identity: all a turn boundary needs. A record too
/// long to buffer is read from the file into this, skipping its body fields.
#[derive(Deserialize, Serialize)]
struct RolloutHeader {
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ts: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<PayloadHeader>,
}

#[derive(Deserialize, Serialize)]
struct PayloadHeader {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    internal_chat_message_metadata_passthrough: Option<TurnMetadata>,
}

#[derive(Deserialize, Serialize)]
struct TurnMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
}

/// Visits the Codex rollout records whose text contains one of `needles`,
/// newest first, until `visit` breaks (cas-2290). Reads backward in
/// `TAIL_BYTES` chunks, so a turn boundary far outside the tail window is found
/// at the cost of the turn, not the file. A record longer than a chunk is
/// visited as its [`RolloutHeader`] fields only (an `error` also carries its
/// [`error_evidence`]), read from the file when its span is known, so memory
/// stays at two chunks. Invalid UTF-8 is decoded
/// lossily as in [`tail_records`]; malformed JSON and a final line without its
/// newline (still being written) are skipped.
pub fn rev_rollout_records(
    path: &Path,
    needles: &[&str],
    mut visit: impl FnMut(&Value) -> ControlFlow<()>,
) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(metadata) = file.metadata() else {
        return;
    };
    let len = metadata.len();
    let mut pos = len;
    let mut carry = Vec::new();
    let mut long_line_end = None;
    let mut unterminated = false;
    while pos > 0 {
        let size = pos.min(TAIL_BYTES);
        pos -= size;
        let mut buf = vec![0; size as usize];
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut buf).is_err() {
            return;
        }
        unterminated |= pos + size == len && buf.last() != Some(&b'\n');
        buf.append(&mut carry);
        let mut end = buf.len();
        while let Some(newline) = buf[..end].iter().rposition(|byte| *byte == b'\n') {
            let line = &buf[newline + 1..end];
            let start = pos + newline as u64 + 1;
            end = newline;
            let record = match (std::mem::take(&mut unterminated), long_line_end.take()) {
                (true, _) => None,
                (false, Some(line_end)) => long_record(&mut file, start, line_end, needles),
                (false, None) => parse_record(line, needles),
            };
            if record.is_some_and(|record| visit(&record).is_break()) {
                return;
            }
        }
        if end > TAIL_BYTES as usize {
            long_line_end.get_or_insert(pos + end as u64);
        } else {
            carry = buf[..end].to_vec();
        }
    }
    let record = match (unterminated, long_line_end) {
        (true, _) => None,
        (false, Some(line_end)) => long_record(&mut file, 0, line_end, needles),
        (false, None) => parse_record(&carry, needles),
    };
    if let Some(record) = record {
        let _ = visit(&record);
    }
}

fn parse_record(line: &[u8], needles: &[&str]) -> Option<Value> {
    let text = String::from_utf8_lossy(line);
    needles
        .iter()
        .any(|needle| text.contains(*needle))
        .then(|| serde_json::from_str(&text).ok())
        .flatten()
}

fn long_record(
    file: &mut std::fs::File,
    start: u64,
    end: u64,
    needles: &[&str],
) -> Option<Value> {
    let mut prefix = vec![0; (end - start).min(LONG_RECORD_PREFIX) as usize];
    file.seek(SeekFrom::Start(start)).ok()?;
    file.read_exact(&mut prefix).ok()?;
    let marked = String::from_utf8_lossy(&prefix);
    if !needles.iter().any(|needle| marked.contains(*needle)) {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let reader = std::io::BufReader::new(file.by_ref().take(end - start));
    let header: RolloutHeader = serde_json::from_reader(reader).ok()?;
    let is_error = header
        .payload
        .as_ref()
        .is_some_and(|payload| payload.kind.as_deref() == Some("error"));
    let mut compacted = serde_json::to_value(header).ok()?;
    if is_error {
        let (message, info) = error_evidence(file, start, end)?;
        compacted["payload"]["message"] = message.into();
        compacted["payload"]["codex_error_info"] = info.into();
    }
    Some(compacted)
}

const ERROR_SCAN_BLOCK: u64 = 64 * 1024;
const ERROR_SCAN_OVERLAP: usize = 128;
const ERROR_INFO_MAX: usize = 64;

/// What an oversized `error` record says, read in blocks so memory stays at one
/// block however long the message: which of the phrases [`codex_error_is_terminal`]
/// reads occur anywhere in it, joined as a stand-in `message`, and its short
/// `codex_error_info`. Consecutive blocks overlap, so no phrase is cut in two.
fn error_evidence(file: &mut std::fs::File, start: u64, end: u64) -> Option<(String, Option<String>)> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut record = file.by_ref().take(end - start);
    let mut window: Vec<u8> = Vec::new();
    let mut phrases: Vec<&str> = Vec::new();
    let mut info = None;
    loop {
        window.drain(..window.len().saturating_sub(ERROR_SCAN_OVERLAP));
        if record.by_ref().take(ERROR_SCAN_BLOCK).read_to_end(&mut window).ok()? == 0 {
            return Some((phrases.join(" "), info));
        }
        let text = String::from_utf8_lossy(&window).to_ascii_lowercase();
        for &phrase in MODEL_REFUSAL_NEEDLES.iter().chain(&BUDGET_NEEDLES) {
            if !phrases.contains(&phrase) && text.contains(phrase) {
                phrases.push(phrase);
            }
        }
        info = info.or_else(|| error_info(&text));
    }
}

/// The string value of the first `"codex_error_info"` key whole in `text`. An
/// unescaped key cannot sit inside a JSON string, so a quoted message cannot forge it.
fn error_info(text: &str) -> Option<String> {
    let value = text
        .split_once("\"codex_error_info\"")?
        .1
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?
        .split_once('"')?
        .0;
    (value.len() <= ERROR_INFO_MAX).then(|| value.to_owned())
}

fn record_timestamp(value: &Value) -> Option<DateTime<Utc>> {
    let at = value
        .get("timestamp")
        .or_else(|| value.get("ts"))?
        .as_str()?;
    Some(DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc))
}

/// An agy transcript step as a turn event; its steps are described at
/// [`crate::harness_observation::AgyStep`].
fn agy_event(value: &Value) -> Option<TurnEvent> {
    use crate::harness_observation::{AgyStep, agy_step, agy_step_time};
    let (state, kind) = match agy_step(value) {
        AgyStep::TurnStart => (
            Liveness::Executing,
            if value.get("type").and_then(Value::as_str) == Some("USER_INPUT") {
                "user"
            } else {
                "system_message"
            },
        ),
        AgyStep::ToolCalls(_) => (Liveness::Executing, "tool_use"),
        AgyStep::ToolResult => (Liveness::Executing, "tool_result"),
        AgyStep::TurnEnd => (Liveness::WaitingForInput, "end_turn"),
        AgyStep::Other => return None,
    };
    Some(TurnEvent {
        at: agy_step_time(value)?,
        state,
        kind: kind.into(),
    })
}

fn event(value: &Value, cli: SupervisorCli) -> Option<TurnEvent> {
    if cli == SupervisorCli::Agy {
        return agy_event(value);
    }
    let at = record_timestamp(value)?;
    let kind = value.get("type")?.as_str()?;
    let (state, kind) = match cli {
        SupervisorCli::Codex => {
            if let Some(end) = crate::harness_observation::codex_turn_end_kind(value) {
                (
                    if codex_budget_terminal(value) {
                        Liveness::BudgetAborted
                    } else if end == "error"
                        || value
                            .pointer("/payload/error")
                            .is_some_and(|e| !e.is_null())
                    {
                        Liveness::Stalled
                    } else {
                        Liveness::WaitingForInput
                    },
                    end,
                )
            } else if kind == "event_msg"
                && matches!(
                    value.pointer("/payload/type")?.as_str()?,
                    "turn_started" | "task_started"
                )
            {
                (
                    Liveness::Executing,
                    value.pointer("/payload/type")?.as_str()?,
                )
            } else if kind == "response_item" {
                let payload = value.get("payload")?;
                match payload.get("type")?.as_str()? {
                    "function_call"
                    | "function_call_output"
                    | "custom_tool_call"
                    | "custom_tool_call_output" => (Liveness::Executing, "tool activity"),
                    "message" if payload.get("role")?.as_str()? == "assistant" => {
                        (Liveness::Executing, "assistant")
                    }
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        SupervisorCli::Claude => {
            if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            if kind == "system"
                && value.get("subtype").and_then(Value::as_str) == Some("turn_duration")
            {
                (Liveness::WaitingForInput, "turn_duration")
            } else if kind == "assistant" {
                match value
                    .pointer("/message/stop_reason")
                    .and_then(Value::as_str)
                {
                    Some("end_turn" | "stop_sequence") => (Liveness::WaitingForInput, "end_turn"),
                    Some("tool_use") => (Liveness::Executing, "tool_use"),
                    _ => (Liveness::Executing, "assistant"),
                }
            } else if kind == "user"
                && value.pointer("/message/role").and_then(Value::as_str) == Some("user")
            {
                let textual = value.pointer("/message/content").is_some_and(|content| {
                    content.as_str().is_some_and(|s| !s.trim().is_empty())
                        || content.as_array().is_some_and(|parts| {
                            parts
                                .iter()
                                .any(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                        })
                });
                (
                    Liveness::Executing,
                    if textual { "user" } else { "tool_result" },
                )
            } else {
                return None;
            }
        }
        SupervisorCli::Grok => match kind {
            "turn_started" | "task_started" | "assistant_message" | "agent_message" => {
                (Liveness::Executing, kind)
            }
            "turn_ended" => (Liveness::WaitingForInput, kind),
            _ => return None,
        },
        // agy is read above; OpenCode has no transcript events.
        SupervisorCli::OpenCode | SupervisorCli::Agy => return None,
    };
    Some(TurnEvent {
        at,
        state,
        kind: kind.into(),
    })
}

pub fn observe(
    cli: SupervisorCli,
    path: Option<&Path>,
    process: ProcessEvidence,
    now: DateTime<Utc>,
    stall_secs: i64,
) -> Observation {
    let mut last: Option<TurnEvent> = None;
    let mut background = BackgroundJobs::default();
    // cas-5e3c (GH #1130): the latest fatal provider refusal not yet followed
    // by a healthy turn or model output. A worker whose turns keep dying on a
    // 400 still burns CPU between retries, so this overrides process evidence.
    let mut fatal: Option<String> = None;
    if let Some(path) = path {
        tail_records(path, |value| {
            if cli == SupervisorCli::Claude { background.record(value); }
            if cli == SupervisorCli::Codex {
                use crate::factory_auth_health::{CodexRecordVerdict, codex_record_verdict};
                match codex_record_verdict(value) {
                    CodexRecordVerdict::Fatal(message) => fatal = Some(message),
                    CodexRecordVerdict::Healthy => fatal = None,
                    CodexRecordVerdict::Neutral => {
                        // Tool activity or assistant output proves the model
                        // answered; a bare turn start proves nothing.
                        if event(value, cli).is_some_and(|event| {
                            event.state == Liveness::Executing
                                && !matches!(event.kind.as_str(), "turn_started" | "task_started")
                        }) {
                            fatal = None;
                        }
                    }
                }
            }
            if let Some(event) = event(value, cli) {
                // Late tool/assistant flushes after a terminal event do not
                // start another turn. Only an actual start can reopen it.
                if last
                    .as_ref()
                    .is_some_and(|old| old.state != Liveness::Executing)
                    && event.state == Liveness::Executing
                    && !matches!(
                        event.kind.as_str(),
                        "turn_started" | "task_started" | "user" | "system_message"
                    )
                {
                    return;
                }
                last = Some(event);
            }
        });
        if cli == SupervisorCli::Grok {
            tail_records(&path.with_file_name("events.jsonl"), |value| {
                if let Some(event) = event(value, cli) {
                    if last.as_ref().is_none_or(|old| event.at >= old.at) {
                        last = Some(event);
                    }
                }
            });
        }
    }
    let write_age = path
        .and_then(|p| p.metadata().ok())
        .and_then(|m| m.modified().ok())
        .map(|at| (now - DateTime::<Utc>::from(at)).num_seconds().max(0));
    // cas-5129: Claude writes its transcript on the first prompt, so a live
    // Claude harness without one has not started a session. Report that
    // rather than reading a booting TUI's CPU as `executing`.
    let claude_without_transcript =
        cli == SupervisorCli::Claude && path.is_none_or(|path| !path.exists());
    // A launch result alone proves activity for the stall window. After that,
    // live CPU activity can still prove the background job is executing.
    let active_background = background.running.values()
        .filter(|at| (now - **at).num_seconds() < stall_secs.max(0))
        .count();
    let expired_background = background.running.len() - active_background;
    let state = if process.alive == Some(false) {
        Liveness::Dead
    } else if fatal.is_some() {
        Liveness::Stalled
    } else if last.is_none() && claude_without_transcript {
        Liveness::AwaitingFirstPrompt
    } else if active_background > 0
        && last.as_ref().is_some_and(|event| matches!(event.state, Liveness::Executing | Liveness::WaitingForInput))
    {
        Liveness::Executing
    } else if let Some(event) = &last {
        if event.state == Liveness::WaitingForInput && expired_background > 0 {
            if process.cpu_busy == Some(true) {
                Liveness::Executing
            } else {
                Liveness::Stalled
            }
        } else if event.state == Liveness::Executing
            && (now - event.at).num_seconds() > stall_secs
            && process.cpu_busy != Some(true)
        {
            Liveness::Stalled
        } else {
            event.state
        }
    } else if process.cpu_busy == Some(true) {
        Liveness::Executing
    } else {
        Liveness::Stalled
    };
    let mut event_detail = last
        .map(|e| format!("{} {}s ago", e.kind, (now - e.at).num_seconds().max(0)))
        .unwrap_or_else(|| "turn evidence unavailable in bounded tail".into());
    if active_background > 0 {
        event_detail = format!("{active_background} native background job(s) running; {event_detail}");
    }
    if expired_background > 0 {
        event_detail = format!("{expired_background} native background job(s) have no completion after the stall window; {event_detail}");
    }
    if let Some(message) = fatal {
        event_detail = format!("fatal provider error: {message}; {event_detail}");
    }
    Observation {
        state,
        evidence: format!(
            "{event_detail}; {}; last write {}",
            process.detail,
            write_age
                .map(|s| format!("{s}s ago"))
                .unwrap_or_else(|| "unavailable".into())
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcessCandidate {
    pid: u32,
    alive: bool,
    harness: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessSelection {
    Found(u32),
    Exited(&'static str),
    Unavailable(&'static str),
}

struct ProcessProbes<'a> {
    pid_alive: &'a dyn Fn(u32) -> bool,
    pid_matches_fingerprint: &'a dyn Fn(u32, u64) -> bool,
    is_harness: &'a dyn Fn(u32) -> bool,
    parent_pid: &'a dyn Fn(u32) -> Option<u32>,
}

/// Select a harness process without treating a registered MCP-server PID as
/// the harness. An MCP registration records its own PID in `Agent.pid` and
/// the interactive parent's PID in `Agent.ppid`; only the latter can prove
/// that the Codex/Claude process exited. A live-but-unidentified PID is
/// deliberately unavailable rather than dead because it may be a recycled
/// PID or an MCP child.
fn select_harness_process(
    registered: Option<ProcessCandidate>,
    parent: Option<ProcessCandidate>,
    scanned: Option<ProcessCandidate>,
) -> ProcessSelection {
    if let Some(candidate) = parent.filter(|candidate| candidate.alive && candidate.harness) {
        return ProcessSelection::Found(candidate.pid);
    }
    if let Some(candidate) = registered.filter(|candidate| candidate.alive && candidate.harness) {
        return ProcessSelection::Found(candidate.pid);
    }
    if let Some(candidate) = scanned.filter(|candidate| candidate.alive && candidate.harness) {
        return ProcessSelection::Found(candidate.pid);
    }

    if let Some(parent) = parent {
        if !parent.alive {
            return ProcessSelection::Exited("worker harness parent exited");
        }
        return ProcessSelection::Unavailable("worker harness parent is not an identified harness");
    }
    if let Some(registered) = registered {
        if !registered.alive {
            return ProcessSelection::Exited("registered worker harness exited");
        }
        return ProcessSelection::Unavailable(
            "worker harness unavailable; registered process is not an identified harness",
        );
    }
    ProcessSelection::Unavailable("worker harness pid unavailable")
}

fn process_selection_for_agent(
    agent: &cas_types::Agent,
    scanned: Option<ProcessCandidate>,
    probes: &ProcessProbes<'_>,
) -> ProcessSelection {
    // A live MCP child with the registered start-time fingerprint proves this
    // worker registration is still running, even if its recorded parent PID
    // has exited or the child has been reparented. It does not identify the
    // interactive harness, so keep execution evidence available rather than
    // claiming that the worker is dead.
    let registered_child_alive = agent.ppid.is_some()
        && agent.pid.is_some_and(|child| {
            (probes.pid_alive)(child)
                && cas_runtime::agent_liveness::agent_process_is_alive_with(
                    agent,
                    probes.pid_alive,
                    probes.pid_matches_fingerprint,
                )
        });
    let registered = if agent.ppid.is_none() {
        agent.pid.map(|pid| {
            let fingerprint_matches = cas_runtime::agent_liveness::agent_process_is_alive_with(
                agent,
                probes.pid_alive,
                probes.pid_matches_fingerprint,
            );
            ProcessCandidate {
                // Keep raw existence separate from the PID-start fingerprint:
                // a recycled, still-live PID is unavailable identity evidence,
                // not proof that the registered harness exited.
                alive: (probes.pid_alive)(pid),
                harness: fingerprint_matches && (probes.is_harness)(pid),
                pid,
            }
        })
    } else {
        None
    };
    let parent = agent.ppid.map(|pid| {
        // `pid` is the MCP child for server registrations. Accept its parent
        // as the worker harness only when the child still has the recorded
        // parent and its own start-time fingerprint is valid. This blocks a
        // recycled parent PID that happens to run another Codex/Claude.
        let child_owned = agent.pid.is_some_and(|child| {
            (probes.pid_alive)(child)
                && cas_runtime::agent_liveness::agent_process_is_alive_with(
                    agent,
                    probes.pid_alive,
                    probes.pid_matches_fingerprint,
                )
                && (probes.parent_pid)(child) == Some(pid)
        });
        ProcessCandidate {
            alive: (probes.pid_alive)(pid),
            harness: child_owned && (probes.is_harness)(pid),
            pid,
        }
    });
    let selection = select_harness_process(registered, parent, scanned);
    if registered_child_alive && matches!(selection, ProcessSelection::Exited(_)) {
        ProcessSelection::Unavailable("registered MCP child alive; harness parent identity changed")
    } else {
        selection
    }
}

fn process_parent_pid(pid: u32) -> Option<u32> {
    if cfg!(target_os = "linux") {
        process_parent(pid)
    } else {
        None
    }
}

/// Nonblocking process sample. CPU is a delta across polls, never a sleep.
/// A stdin reader exists even mid-turn in threaded harnesses: display it as
/// corroboration only; it must never override a turn-start or terminal event.
pub fn process_evidence(agent: &cas_types::Agent) -> ProcessEvidence {
    let is_harness = |pid| {
        !cfg!(target_os = "linux")
            || process_commandline(pid).is_some_and(|raw| is_harness_command(&raw))
    };

    let scanned = find_worker_pid(&RealProcessTable, &agent.name).map(|pid| {
        ProcessCandidate {
            // `find_worker_pid` only returns a currently visible process.
            alive: true,
            harness: is_harness(pid),
            pid,
        }
    });
    let probes = ProcessProbes {
        pid_alive: &pid_alive,
        pid_matches_fingerprint: &pid_matches_fingerprint,
        is_harness: &is_harness,
        parent_pid: &process_parent_pid,
    };
    let selection = process_selection_for_agent(agent, scanned, &probes);
    let pid = match selection {
        ProcessSelection::Found(pid) => pid,
        ProcessSelection::Exited(detail) => {
            return ProcessEvidence {
                alive: Some(false),
                cpu_busy: None,
                detail: detail.into(),
            };
        }
        ProcessSelection::Unavailable(detail) => {
            return ProcessEvidence {
                // Missing identity evidence is not evidence of exit. Turn
                // records may still establish execution below in `observe`.
                alive: None,
                cpu_busy: None,
                detail: detail.into(),
            };
        }
    };
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields: Vec<_> = raw
        .rsplit_once(')')
        .map(|(_, tail)| tail.split_whitespace().collect())
        .unwrap_or_default();
    let state = fields.first().copied().unwrap_or("unknown");
    let ticks = worker_cpu_samples(pid);
    static SAMPLES: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<u32, (String, u64)>>,
    > = std::sync::LazyLock::new(Default::default);
    let busy = ticks.and_then(|ticks| {
        let mut samples = SAMPLES.lock().ok()?;
        let mut busy = None;
        // Aggregate deltas, not lifetime totals: every process keeps its own
        // start-time identity, including across child exits and PID reuse.
        for (pid, fingerprint, ticks) in ticks {
            if let Some(active) = record_cpu_sample(&mut samples, pid, &fingerprint, ticks) {
                busy = Some(busy.unwrap_or(false) || active);
            }
        }
        busy
    });
    let wchan = std::fs::read_to_string(format!("/proc/{pid}/wchan"))
        .unwrap_or_else(|_| "unavailable".into());
    let syscall = std::fs::read_to_string(format!("/proc/{pid}/syscall")).unwrap_or_default();
    let syscall: Vec<_> = syscall.split_whitespace().collect();
    // Linux x86_64 read(0, ...); other architectures leave this unobserved.
    let stdin = cfg!(all(target_os = "linux", target_arch = "x86_64"))
        && syscall.first() == Some(&"0")
        && syscall.get(1) == Some(&"0x0");
    ProcessEvidence {
        alive: Some(!matches!(state, "Z" | "X")),
        cpu_busy: busy,
        detail: format!(
            "pid {pid} {state}, cpu {}, wait {}, stdin_read {}",
            busy.map(|b| if b { "active" } else { "idle" })
                .unwrap_or("unsampled"),
            wchan.trim(),
            if stdin { "yes" } else { "unobserved" }
        ),
    }
}

/// A cold probe has no delta. Keep sampling separate from classification so
/// two status views can be checked against identical process evidence.
fn record_cpu_sample(
    samples: &mut std::collections::HashMap<u32, (String, u64)>,
    pid: u32,
    fingerprint: &str,
    ticks: u64,
) -> Option<bool> {
    if samples.len() > 1024 {
        samples.clear();
    }
    let prior = samples.insert(pid, (fingerprint.to_string(), ticks));
    prior
        .filter(|(old, _)| old == fingerprint)
        .map(|(_, old)| ticks > old)
}

/// `stall_secs` is the worker's own window: callers scale the base setting with
/// [`cas_factory::agent_stall_threshold_secs`] first.
pub fn worker_liveness_for_agent(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    now: chrono::DateTime<chrono::Utc>,
    stall_secs: i64,
) -> Observation {
    let cli = worker_cli_from_agent(agent);
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => path,
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => candidate,
    };
    let session = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
    let path = worker_status_path_from_resolution(
        worker_status_cached_transcript_resolution_for_account(
            clone_path.to_str(),
            session,
            cli,
            agent.metadata.get("worker_account_dir").map(String::as_str),
        )
        .resolution,
        cli,
    );
    let mut process = process_evidence(agent);
    let owned_child_advanced = child_progress(agent, now)
        .is_some_and(|at| (now - at).num_seconds() < stall_secs.max(0));
    if owned_child_advanced {
        process.cpu_busy = Some(true);
        process.detail.push_str("; owned child CPU/output advanced within the stall window");
    }
    if cli == cas_mux::SupervisorCli::OpenCode {
        if let Some(mapped) = crate::opencode_liveness::observe(
            cas_root,
            session,
            now.timestamp_millis().max(0) as u64,
            process.alive == Some(true),
        ) {
            use cas_mux::{OpenCodeLiveness, OpenCodeLivenessVerdict};
            let state = if process.alive == Some(false) {
                Liveness::Dead
            } else {
                match mapped.verdict {
                    OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Busy) => Liveness::Executing,
                    OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle) => {
                        Liveness::WaitingForInput
                    }
                    _ => Liveness::Stalled,
                }
            };
            return Observation {
                state,
                evidence: format!("mapped OpenCode {:?}; {}", mapped.verdict, process.detail),
            };
        }
        if process.alive == Some(true) {
            let reason = crate::opencode_liveness::plugin_not_loaded_reason(
                cas_root,
                session,
                agent.metadata.get("worker_account_dir").map(String::as_str),
            );
            return Observation {
                state: Liveness::Stalled,
                evidence: format!("{reason}; {}", process.detail),
            };
        }
    }
    let mut observation = observe(cli, path.as_deref(), process, now, stall_secs);
    if owned_child_advanced && observation.state == Liveness::WaitingForInput {
        observation.state = Liveness::Executing;
    }
    // A recycled harness can perform authenticated work before its new
    // transcript resolves or the first CPU delta is available. Use its own
    // local activity, never heartbeat or another worker's progress, in that
    // observation gap. Concrete turn/terminal and process-death evidence wins.
    if observation.state == Liveness::Stalled
        && path.as_deref().is_none_or(|path| !path.exists())
    {
        let recent_age = |at: chrono::DateTime<chrono::Utc>| {
            let age = (now - at).num_seconds();
            (0..=stall_secs).contains(&age).then_some(age)
        };
        let activity = crate::store::open_event_store(cas_root).ok()
            .and_then(|events| events.latest_worker_activity(&agent.id, &agent.name).ok().flatten())
            .and_then(|event| recent_age(event.created_at))
            .map(|age| ("worker activity", age))
            .or_else(|| {
                let targets: std::collections::BTreeSet<String> = crate::store::open_agent_store(cas_root).ok()
                    .and_then(|agents| agents.list(None).ok()).unwrap_or_default().into_iter()
                    .filter(|other| other.visible_to_factory_session(agent.factory_session.as_deref())
                        && matches!(other.role, cas_types::AgentRole::Supervisor | cas_types::AgentRole::Director))
                    .flat_map(|other| [other.name, other.id])
                    .chain(["supervisor".to_string(), "director".to_string()]).collect();
                let targets: Vec<_> = targets.iter().map(String::as_str).collect();
                crate::store::open_prompt_queue_store(cas_root).ok()
                    .and_then(|queue| queue.latest_created_at_for_targets_from_sources(
                        &[&agent.name, &agent.id], &targets, agent.factory_session.as_deref(),
                    ).ok())
                    .and_then(|timestamps| timestamps.into_values().max())
                    .and_then(recent_age)
                    .map(|age| ("outbound message", age))
            });
        if let Some((source, age)) = activity {
            observation.state = Liveness::Executing;
            observation.evidence = format!("recent {source} {age}s ago; {}", observation.evidence);
        }
    }
    // A provider error ended the turn, so its CI result does not explain the
    // silence. Any other quiet worker waiting for its own push is healthy.
    // Its turn may still be open, and `WaitingForInput` lets the wake gate type
    // into the pane, so report it as busy.
    if observation.state == Liveness::Stalled
        && !observation.evidence.contains("fatal provider error")
        && let Some(wait) = own_tip_wait(cas_root, agent, &clone_path)
    {
        observation.state = Liveness::Executing;
        observation.evidence = format!("{wait}; {}", observation.evidence);
    }
    observation
}

/// The registered CI or merge reminder that will wake `agent` about the tip it
/// pushed, as one status line. A push is proven by a remote-tracking ref at the
/// clone's HEAD, so a reminder for another commit never excuses silence.
pub fn own_tip_wait(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    clone: &std::path::Path,
) -> Option<String> {
    let reminders = crate::store::open_reminder_store(cas_root).ok()?.list_all_pending().ok()?;
    let mut waits = reminders
        .into_iter()
        .filter(|reminder| reminder.target_id == agent.id || reminder.target_id == agent.name)
        .filter_map(|reminder| {
            let (key, event) = match reminder.trigger_event.as_deref()? {
                "ci_completed" => ("sha", "CI"),
                "branch_contained_in" => ("commit", "merge"),
                _ => return None,
            };
            let sha = reminder.trigger_filter.as_ref()?.get(key)?.as_str()?.to_string();
            Some((reminder.id, event, sha))
        })
        .peekable();
    waits.peek()?;
    let pushed = run_git(
        clone,
        &["for-each-ref", "--points-at", "HEAD", "--format=%(objectname)", "refs/remotes"],
    )
    .ok()?;
    let tip = pushed.lines().next()?;
    waits
        .find(|(_, _, sha)| sha.eq_ignore_ascii_case(tip))
        .map(|(id, event, sha)| {
            format!("waiting on reminder #{id} for {event} on its pushed tip {}; do not interrupt", &sha[..12])
        })
}

/// cas-9bf6: the execution evidence `worker_status` reports for `worker`,
/// reused by the director's stall classifier so the two surfaces agree.
/// `executing` is the shared worker_status verdict: turn/process evidence,
/// or recent local work while the transcript is unresolved. `worktree_activity_age` is the
/// freshest scoped dirty-file or HEAD commit age, using the same probe as
/// is-wedged. Only this registered worker's checkout is read.
/// `None` when the worker is unknown.
pub fn worker_stall_evidence(
    cas_root: &std::path::Path,
    worker: &str,
    now: chrono::DateTime<chrono::Utc>,
    stall_secs: i64,
) -> Option<WorkerStallEvidence> {
    let store = crate::store::open_agent_store(cas_root).ok()?;
    let agents = store.list(None).ok()?;
    let agent = agents
        .iter()
        .filter(|agent| agent.name == worker)
        .max_by_key(|agent| agent.registered_at)?;
    let observation = worker_liveness_for_agent(cas_root, agent, now, stall_secs);
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => Some(path),
        WorkerClonePathResolve::NotOnDisk { .. } => None,
    };
    let worktree_activity_age = clone_path.as_deref()
        .and_then(worktree_recent_edit_age);
    Some(WorkerStallEvidence {
        executing: observation.state == Liveness::Executing,
        detail: observation.detail(),
        worktree_activity_age,
    })
}

/// See [`worker_stall_evidence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStallEvidence {
    pub executing: bool,
    pub detail: String,
    pub worktree_activity_age: Option<std::time::Duration>,
}

pub fn render_worker_liveness_summary(
    rows: &[(String, Observation)],
) -> String {
    rows.iter()
        .map(|(name, observation)| observation.summary(name))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
