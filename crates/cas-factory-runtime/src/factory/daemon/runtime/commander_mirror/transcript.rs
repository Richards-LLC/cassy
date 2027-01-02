//! Read supervisor transcript windows and recover operator inputs and completed turns.

use crate::factory::daemon::hooks;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub(super) const TRANSCRIPT_TAIL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct CompletedTurn {
    pub(super) row: usize,
    pub(super) key: String,
    pub(super) started_at: DateTime<Utc>,
    pub(super) completed_at: DateTime<Utc>,
    pub(super) text: String,
    pub(super) commander_id: Option<i64>,
    /// All consumed envelope hints; the newest independently verified row wins.
    pub(super) commander_ids: Vec<i64>,
    /// The operator-visible prompt that started the turn, when the transcript
    /// carries it (cas-5c89: matched against recorded terminal turns).
    pub(super) prompt: Option<String>,
}

struct ClaudeInput {
    key: String,
    at: DateTime<Utc>,
    commander_id: Option<i64>,
    prompt: String,
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    // agy's step log stamps rows `created_at`.
    let at = value.get("timestamp").or_else(|| value.get("created_at"))?;
    at.as_str().and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|at| at.with_timezone(&Utc))
        .or_else(|| at.as_i64().and_then(|seconds| DateTime::from_timestamp(seconds, 0)))
}

pub(super) fn text_blocks(value: &Value, path: &str, block_type: &str) -> Option<String> {
    let text = value
        .pointer(path)?
        .as_array()?
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(block_type))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

/// Codex's PTY channel frames the first line with sender attribution.
fn strip_pty_attribution(text: &str) -> &str {
    text.strip_prefix("Message from ")
        .and_then(|framed| framed.split_once(": "))
        .filter(|(sender, _)| !sender.contains('\n'))
        .map_or(text, |(_, body)| body)
}

/// The provenance marker is only a hint. The queue row is independently
/// checked for a hub-stamped paired-device origin before using its reply_to.
fn commander_marker(line: &str) -> Option<i64> {
    let marker = line.strip_prefix("[cas #")?;
    let (id, _) = marker.split_once(" operator ")?;
    id.bytes().all(|b| b.is_ascii_digit()).then(|| id.parse().ok()).flatten()
}

fn commander_markers(text: &str) -> Vec<i64> {
    let mut seen = HashSet::new();
    text.lines().enumerate().filter_map(|(index, line)| {
        commander_marker(if index == 0 { strip_pty_attribution(line) } else { line })
    }).filter(|id| seen.insert(*id)).collect()
}

/// Each message a Codex input row delivers: a Commander question's id, or `None` for a worker
/// notice or other input. Hook context without a block delivers none. Hooks record the ones that
/// waited as one `[incoming messages]` block (factory_inbox::render_block): operator questions
/// first, in id order, then other mail in any id order, then a digest line. A body can quote an
/// operator header, but only an older one, so its id never exceeds the ones before it.
/// A message typed into the pane carries one envelope, on top.
fn codex_deliveries(row: &Value) -> Vec<Option<i64>> {
    let Some(text) = text_blocks(row, "/payload/content", "input_text") else { return Vec::new() };
    let typed = row.pointer("/payload/role").and_then(Value::as_str) == Some("user");
    let mut deliveries = Vec::new();
    if !typed || text.starts_with("[incoming messages]") {
        let mut newest = 0;
        let mut lines = text.lines().skip_while(|line| *line != "[incoming messages]").peekable();
        while let Some(line) = lines.next() {
            if line.starts_with("[digest] ") {
                deliveries.push(None);
            }
            let Some((sender, id)) = line.strip_prefix("--- ").and_then(|line| line.strip_suffix(" ---"))
                .and_then(|header| header.rsplit_once("message ")) else { continue };
            let digits: String = id.chars().take_while(char::is_ascii_digit).collect();
            let Ok(id) = digits.parse::<i64>() else { continue };
            let operator = sender.contains("from commander:")
                && lines.peek().is_some_and(|next| next.starts_with(&format!("[cas #{id} operator ")));
            if !operator {
                deliveries.push(None);
            } else if id > newest {
                deliveries.push(Some(id));
            }
            newest = newest.max(id);
        }
    }
    if typed && !text.starts_with("[incoming messages]") {
        let body = strip_pty_attribution(&text);
        let body = body.strip_prefix(super::super::queue_and_events::URGENT_TOOL_CALL_NOTICE).unwrap_or(body);
        deliveries.push(body.lines().next().and_then(commander_marker));
    }
    deliveries
}

/// Only the next assistant step after an operator envelope can answer it mid-turn. Codex writes
/// each waiting message as its own row, followed by a hook-context row, and a question a tool hook
/// delivers goes before that tool's output. A row carrying any notice ends the search: the step may
/// be about the notice, so the turn's final answer settles that row's questions and earlier ones.
pub(super) fn codex_commentary_questions(before: &[Value]) -> Vec<i64> {
    let mut ids = Vec::new();
    for row in before.iter().rev() {
        let kind = row.pointer("/payload/type").and_then(Value::as_str);
        match row["type"].as_str() {
            Some("response_item") if matches!(kind, Some("reasoning" | "function_call_output" | "custom_tool_call_output")) => continue,
            Some("response_item") if kind == Some("message")
                && matches!(row.pointer("/payload/role").and_then(Value::as_str), Some("user" | "developer")) => {
                let deliveries = codex_deliveries(row);
                if deliveries.contains(&None) { break }
                ids.extend(deliveries.into_iter().flatten());
            }
            Some("response_item") => break,
            Some("event_msg") if matches!(kind, Some("task_started" | "turn_started" | "task_complete" | "turn_completed")) => break,
            _ => {}
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(super) fn transcript_tail(path: &Path) -> std::io::Result<Vec<Value>> {
    transcript_window(path, TRANSCRIPT_TAIL_BYTES).map(|(values, _)| values)
}

/// The last `bytes` of a transcript, and the offset of its first whole line
/// (0 when nothing was cut off).
fn transcript_window(path: &Path, bytes: u64) -> std::io::Result<(Vec<Value>, u64)> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = Vec::new();
    file.take(bytes).read_to_end(&mut buffer)?;
    let cut = if start == 0 { 0 } else {
        start + buffer.iter().position(|byte| *byte == b'\n').map_or(buffer.len(), |end| end + 1) as u64
    };
    let text = String::from_utf8_lossy(&buffer);
    Ok((
        text.lines()
            .skip(usize::from(start > 0))
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
        cut,
    ))
}

/// The Codex turn still open where the tail begins. Its start and inputs can precede the tail by
/// any amount of tool output, and without them its answer has no turn or question. Each byte
/// before the tail is read once, and tool output is neither parsed nor kept.
#[derive(Default)]
pub(super) struct CodexTurnHead {
    path: PathBuf,
    created: Option<SystemTime>,
    offset: u64,
    rows: Vec<Value>,
}

impl CodexTurnHead {
    pub(super) fn retained_rows(&self) -> usize { self.rows.len() }

    fn advance(&mut self, path: &Path, cut: u64) -> std::io::Result<()> {
        // Quotes inside a JSON string are escaped, so quoted output never matches.
        const KEPT: [&str; 7] = [r#""task_started""#, r#""turn_started""#, r#""task_complete""#,
            r#""turn_completed""#, r#""final_answer""#, r#""role":"user""#, r#""role":"developer""#];
        let turn_id = |row: &Value| row.pointer("/payload/turn_id").and_then(Value::as_str).map(str::to_owned);
        let file = std::fs::File::open(path)?;
        let created = file.metadata()?.created().ok();
        if self.path != path || self.created != created || cut < self.offset {
            *self = Self { path: path.to_owned(), created, ..Self::default() };
        }
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(self.offset))?;
        let mut line = Vec::new();
        while self.offset < cut {
            line.clear();
            let bytes = reader.read_until(b'\n', &mut line)?;
            if !line.ends_with(b"\n") { break; }
            self.offset += bytes as u64;
            let text = String::from_utf8_lossy(&line);
            if !KEPT.iter().any(|kept| text.contains(kept)) { continue; }
            let Ok(mut row) = serde_json::from_str::<Value>(&text) else { continue };
            match row.pointer("/payload/type").and_then(Value::as_str) {
                Some("task_started" | "turn_started") if turn_id(&row).is_some() => self.rows = vec![row],
                Some("task_complete" | "turn_completed") => {
                    let ended = turn_id(&row);
                    if ended.is_none() || ended == self.rows.first().and_then(turn_id) {
                        self.rows.clear();
                    }
                }
                Some("message" | "item_completed") if !self.rows.is_empty() => {
                    if row.pointer("/payload/role").and_then(Value::as_str) == Some("developer")
                        && codex_deliveries(&row).into_iter().flatten().next().is_none() {
                        continue;
                    }
                    if let Some(blocks) = row.pointer_mut("/payload/content").and_then(Value::as_array_mut) {
                        blocks.retain(|block| block["type"] != "input_image");
                    }
                    self.rows.push(row);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The Codex transcript tail, preceded by the start and inputs of a turn that
/// began before it.
pub(super) fn codex_transcript_window(path: &Path, head: &mut CodexTurnHead) -> std::io::Result<Vec<Value>> {
    let (values, cut) = transcript_window(path, TRANSCRIPT_TAIL_BYTES)?;
    head.advance(path, cut)?;
    Ok(head.rows.iter().cloned().chain(values).collect())
}

/// How far back a Claude transcript is read to reach a cut turn's first input.
const TRANSCRIPT_TURN_CAP_BYTES: u64 = 32 * 1024 * 1024;

/// A record that ends a Claude turn, as `completed_turns` reads it.
fn claude_turn_end(value: &Value) -> bool {
    (value.get("type").and_then(Value::as_str) == Some("assistant")
        && value.pointer("/message/role").and_then(Value::as_str) == Some("assistant")
        && value.get("isSidechain").and_then(Value::as_bool) != Some(true)
        && (value.pointer("/message/stop_reason").and_then(Value::as_str) == Some("end_turn")
            || value.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true))
        && text_blocks(value, "/message/content", "text").is_some())
        || (value.get("type").and_then(Value::as_str) == Some("system")
            && value.get("subtype").and_then(Value::as_str) == Some("turn_duration"))
}

/// The Claude transcript tail, starting at a turn boundary. A turn is keyed by its first input;
/// when the byte window cut that input off, the next visible input re-keyed the turn and it was
/// mirrored twice. A cut turn with later turns behind it was mirrored whole earlier, so it is
/// dropped. A cut turn that is the newest is read back, up to `TRANSCRIPT_TURN_CAP_BYTES`, until
/// its first input is in the window.
pub(super) fn claude_transcript_window(path: &Path) -> std::io::Result<Vec<Value>> {
    let mut bytes = TRANSCRIPT_TAIL_BYTES;
    loop {
        let (mut values, cut) = transcript_window(path, bytes)?;
        if cut == 0 {
            return Ok(values);
        }
        // One boundary per turn: Claude follows an end_turn answer with a
        // turn_duration record, and only an input starts the next turn.
        let mut ends = Vec::new();
        let mut open = true;
        for (index, value) in values.iter().enumerate() {
            if claude_prompt(value).is_some() || claude_commander_hook(value).is_some() {
                open = true;
            }
            if claude_turn_end(value) {
                if open {
                    ends.push(index);
                }
                open = false;
            }
        }
        if ends.len() == 1 && bytes < TRANSCRIPT_TURN_CAP_BYTES {
            bytes = (bytes * 2).min(TRANSCRIPT_TURN_CAP_BYTES);
            continue;
        }
        if let Some(&first) = ends.first() {
            values.drain(..=first);
        }
        return Ok(values);
    }
}

/// Read consumed text/image input without treating queue bookkeeping, file
/// attachments or tool results as operator input. Claude can absorb a startup
/// or mid-turn send as queued_command instead of emitting a user record.
fn claude_prompt(value: &Value) -> Option<String> {
    let path = match value.get("type").and_then(Value::as_str) {
        Some("user") => "/message/content",
        Some("attachment")
            if value.pointer("/attachment/type").and_then(Value::as_str) == Some("queued_command") => "/attachment/prompt",
        _ => return None,
    };
    if value.pointer(path).and_then(Value::as_array)
        .is_some_and(|blocks| blocks.iter().any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))) {
        return None;
    }
    value.pointer(path).and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| text_blocks(value, path, "text"))
}

/// A send waiting during startup can arrive through our prompt hook instead
/// of Claude's input queue. Only its incoming Commander envelope starts a
/// reply binding; ordinary hook context never becomes a terminal question.
fn claude_commander_hook(value: &Value) -> Option<String> {
    if value.get("type").and_then(Value::as_str) != Some("attachment")
        || value.pointer("/attachment/type").and_then(Value::as_str) != Some("hook_additional_context")
        || value.pointer("/attachment/hookEvent").and_then(Value::as_str) != Some("UserPromptSubmit") {
        return None;
    }
    let context = value.pointer("/attachment/content")?.as_array()?.iter()
        .filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
    // This header is emitted by factory_inbox::render_rows_with_header.
    // The marker remains a hint: scan_supervisor_replies verifies the row's
    // paired-device origin, factory and recipient before using its reply_to.
    (context.lines().any(|line| line.trim() == "[incoming messages]")
        && !commander_markers(&context).is_empty()).then_some(context)
}

fn human_provenance(value: &Value) -> bool {
    if ["isMeta", "isSidechain", "isCompactSummary"].iter()
        .any(|key| value.get(key).and_then(Value::as_bool) == Some(true)) {
        return false;
    }
    // Old harness records omit provenance. Explicit machine provenance always
    // wins, including a perfectly ordinary-looking injected message body.
    for (path, allowed) in [
        ("/origin/kind", &["human", "operator", "user"][..]),
        ("/promptSource", &["typed", "queued"][..]),
        ("/turnOrigin", &["human", "operator", "user"][..]),
        ("/userType", &["external"][..]),
    ] {
        if value.pointer(path).and_then(Value::as_str)
            .is_some_and(|kind| !allowed.contains(&kind)) {
            return false;
        }
    }
    ["machine_prompt_provenance", "machinePromptProvenance"].iter()
        .all(|key| value.get(key).is_none_or(Value::is_null))
}

/// Grok's ACP transcript carries text in an object, and has native numeric
/// timestamps. Thought chunks and explicit machine input never become prompts.
fn grok_prompt(value: &Value) -> Option<String> {
    let params = value.get("params")?;
    let update = params.get("update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("user_message_chunk")
        || update.pointer("/_meta/syntheticPrompt").and_then(Value::as_bool) == Some(true)
        || !human_provenance(value) || !human_provenance(params) || !human_provenance(update)
        || update.pointer("/content/type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    update.pointer("/content/text").and_then(Value::as_str).map(str::to_owned)
}

/// `step_index` restarts in every agy conversation, so include the step's time.
fn agy_step_key(value: &Value) -> Option<String> {
    Some(format!("{}@{}", value.get("step_index")?, value.get("created_at")?.as_str()?))
}

/// An agy operator input: a `USER_INPUT` step whose `<USER_REQUEST>` wrapper
/// holds the prompt.
/// Returns `(key, prompt)`.
fn agy_user_input(value: &Value) -> Option<(String, String)> {
    if value.get("type").and_then(Value::as_str) != Some("USER_INPUT")
        || value.get("source").and_then(Value::as_str) != Some("USER_EXPLICIT") {
        return None;
    }
    let content = value.get("content")?.as_str()?;
    let body = content.split_once("<USER_REQUEST>").map_or(content, |(_, rest)| rest);
    let prompt = body.split_once("</USER_REQUEST>").map_or(body, |(text, _)| text);
    Some((agy_step_key(value)?, prompt.to_owned()))
}

/// A finished background task wakes agy with a system message after the turn
/// that started it was answered. Its reply is a turn of its own.
fn agy_wake(value: &Value) -> Option<String> {
    (value.get("type").and_then(Value::as_str) == Some("SYSTEM_MESSAGE")).then_some(())?;
    agy_step_key(value)
}

fn agy_response(value: &Value) -> Option<&str> {
    if value.get("type")? != "PLANNER_RESPONSE" || value.get("status")? != "DONE" {
        return None;
    }
    value.get("content")?.as_str().filter(|text| !text.trim().is_empty())
}

fn agy_has_tool_calls(value: &Value) -> bool {
    value.get("tool_calls").and_then(Value::as_array).is_some_and(|calls| !calls.is_empty())
}

/// A reply that lists tool calls is progress, and the turn goes on.
fn agy_answer(value: &Value) -> Option<&str> {
    agy_response(value).filter(|_| !agy_has_tool_calls(value))
}

/// The id and text of a `kind` row that Cassy's OpenCode plugin wrote.
fn opencode_text(value: &Value, kind: &str) -> Option<(String, String)> {
    let field = |name: &str| value.get(name).and_then(Value::as_str);
    let text = field("text").filter(|text| !text.trim().is_empty())?;
    (field("type") == Some(kind)).then_some(())?;
    Some((field("id")?.to_owned(), text.to_owned()))
}

pub(super) struct TerminalInput {
    pub(super) key: String,
    pub(super) at: DateTime<Utc>,
    pub(super) prompt: String,
}

/// User input is owed while the assistant is still working. Keep this reader
/// independent of completed_turns, which only settles the reply half.
pub(super) fn terminal_inputs(values: &[Value], cli: cas_mux::SupervisorCli) -> Vec<TerminalInput> {
    let mut inputs = Vec::new();
    let mut codex_turn: Option<String> = None;
    let mut seen = HashSet::new();
    for value in values {
        let Some(at) = timestamp(value) else { continue };
        let (key, prompt) = match cli {
            cas_mux::SupervisorCli::Claude => {
                let Some(key) = value.get("promptId").or_else(|| value.get("uuid"))
                    .and_then(Value::as_str).filter(|id| !id.is_empty()) else { continue };
                let Some(prompt) = claude_prompt(value) else { continue };
                (key.to_owned(), prompt)
            }
            cas_mux::SupervisorCli::Codex => {
                if value.get("type").and_then(Value::as_str) == Some("event_msg")
                    && matches!(value.pointer("/payload/type").and_then(Value::as_str), Some("task_started" | "turn_started")) {
                    codex_turn = value.pointer("/payload/turn_id").and_then(Value::as_str).map(str::to_owned);
                }
                if value.get("type").and_then(Value::as_str) != Some("response_item")
                    || value.pointer("/payload/type").and_then(Value::as_str) != Some("message")
                    || value.pointer("/payload/role").and_then(Value::as_str) != Some("user") {
                    continue;
                }
                let Some(turn) = codex_turn.as_deref() else { continue };
                let Some(prompt) = text_blocks(value, "/payload/content", "input_text") else { continue };
                (format!("{turn}:{}", at.to_rfc3339()), prompt)
            }
            cas_mux::SupervisorCli::Grok => {
                let Some(prompt) = grok_prompt(value) else { continue };
                let Some(key) = value.pointer("/params/_meta/eventId").and_then(Value::as_str) else { continue };
                (key.to_owned(), prompt)
            }
            cas_mux::SupervisorCli::Agy => match agy_user_input(value) {
                Some(input) => input,
                None => continue,
            },
            cas_mux::SupervisorCli::OpenCode => match opencode_text(value, "prompt") {
                Some(input) => input,
                None => continue,
            },
        };
        let prompt = prompt.trim().to_owned();
        if prompt.is_empty() || !human_provenance(value)
            || value.get("payload").is_some_and(|payload| !human_provenance(payload))
            || value.get("attachment").is_some_and(|attachment| !human_provenance(attachment))
            || cas_workflow::mail_text::is_harness_prompt(&prompt) {
            continue;
        }
        // Claude can append a second text-only projection of a text/image
        // record, with another UUID but the identical input timestamp.
        if seen.insert((at, prompt.clone())) {
            inputs.push(TerminalInput { key, at, prompt });
        }
    }
    inputs
}

/// Text the supervisor wrote between tool calls.
pub(super) struct ProgressNote {
    pub(super) row: usize,
    pub(super) key: String,
    pub(super) at: DateTime<Utc>,
    pub(super) text: String,
}

/// The harness itself marks these records as mid-turn, so an answer still
/// waiting on its Stop hooks (`end_turn`) is never one of them.
pub(super) fn progress_notes(values: &[Value], cli: cas_mux::SupervisorCli) -> Vec<ProgressNote> {
    values.iter().enumerate().filter_map(|(row, value)| {
        let field = |path: &str| value.pointer(path).and_then(Value::as_str);
        let (key, text) = match cli {
            cas_mux::SupervisorCli::Claude
                if field("/type") == Some("assistant")
                    && field("/message/stop_reason") == Some("tool_use")
                    && value.get("isSidechain").and_then(Value::as_bool) != Some(true) =>
                (field("/uuid")?.to_owned(), text_blocks(value, "/message/content", "text")?),
            cas_mux::SupervisorCli::Codex
                if field("/type") == Some("response_item")
                    && field("/payload/type") == Some("message")
                    && field("/payload/phase") == Some("commentary") =>
                (field("/payload/id")?.to_owned(), text_blocks(value, "/payload/content", "output_text")?),
            cas_mux::SupervisorCli::OpenCode => opencode_text(value, "note")?,
            cas_mux::SupervisorCli::Agy if agy_has_tool_calls(value) =>
                (agy_step_key(value)?, agy_response(value)?.to_owned()),
            _ => return None,
        };
        Some(ProgressNote { row, key, at: timestamp(value)?, text })
    }).collect()
}

/// A record Claude writes once a turn's Stop hooks have finished.
fn claude_stop_settled(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("system")
        && matches!(value.get("subtype").and_then(Value::as_str), Some("stop_hook_summary" | "turn_duration"))
}

/// A Stop hook refused the turn's end; Claude resumes the same turn.
fn claude_stop_blocked(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("attachment")
        && value.pointer("/attachment/type").and_then(Value::as_str) == Some("hook_blocking_error")
        && value.pointer("/attachment/hookEvent").and_then(Value::as_str) == Some("Stop")
}

/// A terminal turn produces one visible answer. The latest verified
/// Commander send supplies its durable thread; receipt scanning still marks
/// every consumed send delivered.
fn settle_claude_turn(
    turns: &mut Vec<CompletedTurn>,
    inputs: &mut Vec<ClaudeInput>,
    status: &mut Option<ClaudeInput>,
    text: String,
    completed_at: DateTime<Utc>,
    row: usize,
) {
    let status_only = inputs.is_empty();
    if status_only {
        inputs.extend(status.take());
    }
    if let Some(input) = inputs.first() {
        turns.push(CompletedTurn {
            row,
            key: input.key.clone(), started_at: input.at, completed_at,
            text, commander_id: inputs.iter().rev().find_map(|input| input.commander_id),
            commander_ids: inputs.iter().filter_map(|input| input.commander_id).collect(),
            prompt: (!status_only).then(|| input.prompt.clone()),
        });
    }
    inputs.clear();
    *status = None;
}

pub(super) fn completed_turns(values: &[Value], cli: cas_mux::SupervisorCli) -> Vec<CompletedTurn> {
    let mut turns = Vec::new();
    let mut started: Option<(String, DateTime<Utc>, Option<i64>)> = None;
    let mut started_prompt: Option<String> = None;
    // Every envelope a Codex turn consumed, newest last.
    let mut codex_ids: Vec<i64> = Vec::new();
    let mut final_text: Option<String> = None;
    let mut claude_inputs: Vec<ClaudeInput> = Vec::new();
    let mut claude_status: Option<ClaudeInput> = None;
    // Claude writes an end_turn answer before its Stop hooks run. A blocked draft was mirrored,
    // and the Stop-hook feedback then opened a second status turn for the rewrite. Where this
    // transcript records Stop verdicts, an answer waits for one: a block keeps the turn open for
    // its rewrite; stop_hook_summary or turn_duration settles it.
    let stop_verdicts = cli == cas_mux::SupervisorCli::Claude
        && values.iter().any(claude_stop_settled);
    // The held answer's record uuid: its Stop-hook feedback is its child.
    let mut held: Option<String> = None;
    for (row, value) in values.iter().enumerate() {
        let Some(at) = timestamp(value) else { continue };
        match cli {
            cas_mux::SupervisorCli::Claude => {
                let input = claude_prompt(value).or_else(|| claude_commander_hook(value));
                if let Some(answer) = &held {
                    if claude_stop_blocked(value) {
                        held = None;
                        continue;
                    }
                    if input.is_some() && !answer.is_empty()
                        && value.get("parentUuid").and_then(Value::as_str) == Some(answer.as_str()) {
                        continue;
                    }
                    // Any other input proves the turn ended, even when its
                    // verdict was never written, so no answer stays unmirrored.
                    if claude_stop_settled(value) || input.is_some() {
                        held = None;
                        if let Some(text) = final_text.take() {
                            settle_claude_turn(&mut turns, &mut claude_inputs, &mut claude_status, text, at, row);
                        }
                    }
                }
                if let Some(prompt) = input
                {
                    let key = value
                        .get("promptId")
                        .or_else(|| value.get("uuid"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if !key.is_empty() {
                        let human = human_provenance(value)
                            && value.get("attachment").is_none_or(human_provenance);
                        let ids = if human { commander_markers(&prompt) } else { Vec::new() };
                        if ids.is_empty() {
                            let input = ClaudeInput { key, at, commander_id: None, prompt };
                            if !human || cas_workflow::mail_text::is_harness_prompt(&input.prompt) {
                                // A standalone worker wake still mirrors as status,
                                // but a notification cannot take an operator's turn.
                                if claude_inputs.is_empty() {
                                    claude_status = Some(input);
                                    final_text = None;
                                }
                            } else if !claude_inputs.iter().any(|prior| prior.key == input.key
                                || (prior.at == input.at && prior.prompt == input.prompt)) {
                                claude_inputs.push(input);
                                final_text = None;
                            }
                        } else {
                            for id in &ids {
                                if !claude_inputs.iter().any(|prior| prior.commander_id == Some(*id)) {
                                    claude_inputs.push(ClaudeInput {
                                        key: if ids.len() == 1 { key.clone() } else { format!("{key}:operator:{id}") },
                                        at, commander_id: Some(*id), prompt: prompt.clone(),
                                    });
                                    final_text = None;
                                }
                            }
                        }
                    }
                }
                let mut answered = false;
                if value.get("type").and_then(Value::as_str) == Some("assistant")
                    && value.pointer("/message/role").and_then(Value::as_str) == Some("assistant")
                    && value.get("isSidechain").and_then(Value::as_bool) != Some(true)
                {
                    if let Some(text) = text_blocks(value, "/message/content", "text") {
                        final_text = Some(text);
                        answered = true;
                    }
                }
                // Claude writes one end_turn response as a thinking-only line and then its text
                // line, both marked end_turn. Ending on the thinking line mirrored the turn's
                // earlier progress text and dropped the answer. Normal ends and API failures
                // require text on this primary record; a turn_duration record can also settle the
                // accumulated text. API errors can end with stop_sequence and no duration, and no
                // Stop hook judges them.
                let api_error = value.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
                // `answered` requires primary (non-sidechain) text on this
                // record, so a thinking-only end_turn cannot flush progress.
                let ended = value.get("type").and_then(Value::as_str) == Some("assistant")
                    && (value.pointer("/message/stop_reason").and_then(Value::as_str) == Some("end_turn")
                        || api_error)
                    && answered;
                if ended && stop_verdicts && !api_error {
                    held = Some(value.get("uuid").and_then(Value::as_str).unwrap_or("").to_owned());
                    continue;
                }
                let finished = ended
                    || (value.get("type").and_then(Value::as_str) == Some("system")
                        && value.get("subtype").and_then(Value::as_str) == Some("turn_duration"));
                if finished && let Some(text) = final_text.take()
                {
                    settle_claude_turn(&mut turns, &mut claude_inputs, &mut claude_status, text, at, row);
                }
            }
            cas_mux::SupervisorCli::Codex => {
                let outer = value.get("type").and_then(Value::as_str);
                let payload = value.get("payload");
                let kind = payload.and_then(|p| p.get("type")).and_then(Value::as_str);
                if outer == Some("event_msg")
                    && matches!(kind, Some("task_started" | "turn_started"))
                {
                    if let Some(id) = payload
                        .and_then(|p| p.get("turn_id"))
                        .and_then(Value::as_str)
                    {
                        started = Some((id.to_owned(), at, None));
                        started_prompt = None;
                        codex_ids.clear();
                        final_text = None;
                    }
                }
                if outer == Some("response_item") && kind == Some("message") {
                    let role = payload.and_then(|p| p.get("role")).and_then(Value::as_str);
                    if started.is_some() && matches!(role, Some("user" | "developer")) {
                        for id in codex_deliveries(value).into_iter().flatten() {
                            codex_ids.retain(|prior| *prior != id);
                            codex_ids.push(id);
                        }
                        if role == Some("user") && started_prompt.is_none() {
                            started_prompt = text_blocks(value, "/payload/content", "input_text");
                        }
                    } else if role == Some("assistant")
                        && payload.and_then(|p| p.get("phase")).and_then(Value::as_str)
                            == Some("final_answer")
                    {
                        final_text = text_blocks(value, "/payload/content", "output_text");
                    }
                }
                if outer == Some("event_msg")
                    && kind == Some("item_completed")
                    && value.pointer("/payload/item/type").and_then(Value::as_str)
                        == Some("AgentMessage")
                    && value.pointer("/payload/item/phase").and_then(Value::as_str)
                        == Some("final_answer")
                {
                    final_text = text_blocks(value, "/payload/item/content", "Text");
                }
                if outer == Some("event_msg")
                    && matches!(kind, Some("task_complete" | "turn_completed"))
                    && final_text.is_some()
                {
                    if let (Some((key, begun, _)), Some(text)) =
                        (started.take(), final_text.take())
                    {
                        let completed_id = payload
                            .and_then(|p| p.get("turn_id"))
                            .and_then(Value::as_str);
                        if completed_id.is_none_or(|id| id == key) {
                            turns.push(CompletedTurn {
                                row,
                                key,
                                started_at: begun,
                                completed_at: at,
                                text,
                                commander_id: codex_ids.last().copied(),
                                commander_ids: std::mem::take(&mut codex_ids),
                                prompt: started_prompt.take(),
                            });
                        }
                    }
                }
            }
            cas_mux::SupervisorCli::Grok => {
                let update = &value["params"]["update"];
                match update["sessionUpdate"].as_str() {
                    Some("user_message_chunk") => {
                        // Image pastes emit text and image chunks with one
                        // promptIndex; promptId may appear only on the reply.
                        let key = value.pointer("/params/_meta/promptId")
                            .or_else(|| update.pointer("/_meta/promptIndex"))
                            .map(Value::to_string);
                        let new_turn = started.as_ref().is_none_or(|(prior, _, _)| {
                            key.as_ref().map_or_else(
                                || update.pointer("/content/type").and_then(Value::as_str) == Some("text"),
                                |key| key != prior,
                            )
                        });
                        if new_turn {
                            started = Some((key.unwrap_or_default(), at, None));
                            started_prompt = None;
                            final_text = None;
                        }
                        if let Some(prompt) = grok_prompt(value) {
                            started_prompt.get_or_insert_with(String::new).push_str(&prompt);
                        }
                    }
                    // Text before a tool is progress, not the final answer.
                    Some("tool_call") => final_text = None,
                    Some("agent_message_chunk") => {
                        if update.pointer("/content/type").and_then(Value::as_str) == Some("text")
                            && let Some(chunk) = update.pointer("/content/text").and_then(Value::as_str) {
                            final_text.get_or_insert_with(String::new).push_str(chunk);
                        }
                    }
                    Some("turn_completed") => {
                        if update["stop_reason"].as_str() == Some("cancelled") {
                            started = None;
                            started_prompt = None;
                            final_text = None;
                            continue;
                        }
                        let key = update["prompt_id"].as_str()
                            .or_else(|| value.pointer("/params/_meta/promptId").and_then(Value::as_str))
                            .filter(|key| !key.is_empty());
                        if let (Some((_, begun, _)), Some(text), Some(key)) =
                            (started.take(), final_text.take(), key) {
                            let ids = started_prompt.as_deref().map(commander_markers).unwrap_or_default();
                            turns.push(CompletedTurn {
                                row,
                                key: key.to_owned(), started_at: begun, completed_at: at,
                                text, commander_id: ids.last().copied(), commander_ids: ids,
                                prompt: started_prompt.take(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            cas_mux::SupervisorCli::Agy => {
                if let Some((key, prompt)) = agy_user_input(value) {
                    started = Some((key, at, None));
                    started_prompt = Some(prompt);
                } else if started.is_none() && let Some(key) = agy_wake(value) {
                    started = Some((key, at, None));
                } else if let Some(text) = agy_answer(value)
                    && let Some((key, begun, _)) = started.take() {
                    let ids = started_prompt.as_deref().map(commander_markers).unwrap_or_default();
                    turns.push(CompletedTurn {
                        row,
                        key, started_at: begun, completed_at: at, text: text.to_owned(),
                        commander_id: ids.last().copied(), commander_ids: ids,
                        prompt: started_prompt.take(),
                    });
                }
            }
            cas_mux::SupervisorCli::OpenCode => {
                match cas_observe::harness_observation::opencode_kind(value) {
                    Some("turn_started") => {
                        claude_inputs.clear();
                        // A finished background command starts a turn that no prompt opened.
                        claude_status = value["id"].as_str().map(|id| ClaudeInput {
                            key: id.to_owned(), at, commander_id: None, prompt: String::new() });
                    },
                    Some("prompt") => if let Some((key, prompt)) = opencode_text(value, "prompt") {
                        // One delivery can carry several Commander sends.
                        let ids = commander_markers(&prompt);
                        let ids = if ids.is_empty() { vec![None] } else { ids.into_iter().map(Some).collect() };
                        claude_inputs.extend(ids.into_iter().map(|commander_id|
                            ClaudeInput { key: key.clone(), at, commander_id, prompt: prompt.clone() }));
                    },
                    Some("turn_ended") if value["outcome"] != "interrupted" => {
                        let text = value["text"].as_str().unwrap_or_default().trim();
                        if !text.is_empty() {
                            settle_claude_turn(&mut turns, &mut claude_inputs, &mut claude_status, text.to_owned(), at, row);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    turns
}
