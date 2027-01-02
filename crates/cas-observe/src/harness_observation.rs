//! Wake, reaction and completion records a harness wrote for a queued message.
//!
//! Artifact-backed harness turn observations for supervisor-facing status.
//!
//! The evidence matrix is intentionally asymmetric:
//!
//! - **Claude:** Agent Teams inbox persistence proves transport delivery, not
//!   worker wake. The session transcript does: a top-level `user` record with
//!   textual content is a concrete turn start, while `system/turn_duration`
//!   (or an assistant `end_turn`) is a concrete turn end. Tool-result `user`
//!   records are deliberately excluded from the start watermark.
//! - **Codex:** a per-message observation requires an exact queued-prompt match
//!   in a user `response_item`, whose harness `turn_id` ties it to a concrete
//!   turn. `task_started` records the wake of a new turn; when a message is
//!   steered into an already-active turn, the matched user record itself is
//!   concrete consumption evidence. A later assistant `response_item` with the
//!   same `turn_id` is reaction evidence.
//! - **Grok:** `updates.jsonl` exposes turn starts for worker-level status, and
//!   sibling `events.jsonl` exposes `turn_ended` completion. Neither artifact
//!   currently exposes a stable message/turn correlation Cassy can support, so
//!   per-message wake and reaction remain unobserved rather than being inferred
//!   from an unrelated later turn.
//!
//! - **agy:** `transcript.jsonl` steps (see [`agy_step`]) give turn starts
//!   (`USER_INPUT`, `SYSTEM_MESSAGE`), model output (`PLANNER_RESPONSE`) and
//!   turn ends (a `PLANNER_RESPONSE` with no tool calls). A `USER_INPUT` step
//!   carries the submitted prompt, so a framed queued message is matched by its
//!   id and whole body ([`observations_for_queued_message`]). An unframed one
//!   stays unobserved.
//!
//! Codex urgent and non-urgent injections travel through different delivery
//! paths (interrupt-then-inject versus direct injection) and have different
//! failure modes. Observations are therefore correlated per queued prompt and
//! harness turn, never aggregated from the harness type or delivery path.
//!
//! No observation is inferred from queue age, heartbeat age, file mtime, or a
//! successful inbox/PTY write. Missing, unreadable, or unfamiliar artifacts
//! fail closed to `None`.

use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::io::BufRead;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactObservation {
    pub at: DateTime<Utc>,
    pub evidence: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessObservations {
    pub wake: Option<ArtifactObservation>,
    pub reaction: Option<ArtifactObservation>,
    pub completion: Option<ArtifactObservation>,
}

/// Observe the first concrete wake/reaction records at or after delivery.
pub fn observations_after_delivery(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
    delivered_at: DateTime<Utc>,
    prompt: &str,
) -> HarnessObservations {
    match cli {
        cas_mux::SupervisorCli::Claude => {
            scan_claude_message(artifact_path, delivered_at, prompt, None)
        }
        cas_mux::SupervisorCli::Codex => {
            scan_codex_message(artifact_path, delivered_at, prompt, None)
        }
        cas_mux::SupervisorCli::Grok => scan_grok_completion(artifact_path, delivered_at),
        cas_mux::SupervisorCli::OpenCode => {
            scan_opencode_message(artifact_path, delivered_at, prompt, None)
        }
        // Without the notification id a matching body is not proof of this
        // message, so the observation stays unknown rather than implying a turn.
        cas_mux::SupervisorCli::Agy => HarnessObservations::default(),
    }
}

/// Correlate a concrete queued message, including the daemon's provenance
/// frame, with its recipient's transcript. Both the id and the complete body
/// must match; a pointer, quoted fragment or same-body sibling is insufficient.
/// Unsupported wire shapes remain unknown rather than implying consumption.
pub fn observations_for_queued_message(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
    created_at: DateTime<Utc>,
    notification_id: i64,
    prompt: &str,
) -> HarnessObservations {
    match cli {
        cas_mux::SupervisorCli::Claude => {
            scan_claude_message(artifact_path, created_at, prompt, Some(notification_id))
        }
        cas_mux::SupervisorCli::Codex => {
            scan_codex_message(artifact_path, created_at, prompt, Some(notification_id))
        }
        cas_mux::SupervisorCli::OpenCode => {
            scan_opencode_message(artifact_path, created_at, prompt, Some(notification_id))
        }
        cas_mux::SupervisorCli::Agy => {
            scan_agy_message(artifact_path, created_at, notification_id, prompt)
        }
        cas_mux::SupervisorCli::Grok => HarnessObservations::default(),
    }
}

/// The `USER_INPUT` step that submitted notification `id` with its whole body.
/// agy cuts long text in `transcript.jsonl` and keeps it whole in the sibling
/// `transcript_full.jsonl`.
fn scan_agy_message(path: &Path, created_at: DateTime<Utc>, id: i64, prompt: &str) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    if prompt.trim().is_empty() {
        return observations;
    }
    let full = path.with_file_name("transcript_full.jsonl");
    let path = if full.is_file() { full.as_path() } else { path };
    for_each_jsonl(path, |value| {
        if observations.wake.is_none()
            && value.get("type").and_then(Value::as_str) == Some("USER_INPUT")
            && let Some(at) = agy_step_time(value).filter(|at| at.timestamp() >= created_at.timestamp())
            && value.get("content").and_then(Value::as_str)
                .is_some_and(|content| agy_input_carries(content, id, prompt.trim()))
        {
            observations.wake = Some(ArtifactObservation {
                at,
                evidence: format!("agy transcript {} contains a USER_INPUT step matching the queued prompt", path.display()),
            });
        }
    });
    observations
}

/// agy submits every message typed during a turn as one `<USER_REQUEST>`, each
/// under its own `[cas #N ...]` line. The body must fill its frame, up to the
/// next frame or the end.
fn agy_input_carries(content: &str, id: i64, body: &str) -> bool {
    let Some((request, _)) = content.strip_prefix("<USER_REQUEST>")
        .and_then(|rest| rest.rsplit_once("</USER_REQUEST>"))
    else {
        return false;
    };
    request.split(&format!("\n[cas #{id} ")).skip(1).any(|frame| {
        framed_body(frame)
            .and_then(|text| text.trim_start().strip_prefix(body))
            .is_some_and(|rest| {
                rest.trim().is_empty()
                    || rest.trim_start_matches([' ', '\t', '\r']).starts_with('\n')
                        && rest.trim_start().strip_prefix("[cas #").is_some_and(|next| framed_body(next).is_some())
            })
    })
}

/// The text below a `[cas #N ...]` line, given what follows the marker. The
/// line must be a whole machine stamp (`cas_notices::provenance`), so prose
/// that only mentions a message never borrows the next frame's body.
fn framed_body(after_marker: &str) -> Option<&str> {
    let (line, body) = after_marker.split_once('\n')?;
    let (stamp, _) = line.split_once(']')?;
    (line.trim_end().ends_with(']') && (stamp.ends_with("s first") || stamp.ends_with("s replay"))).then_some(body)
}

/// agy submitted held input 2 to 37 seconds after the turn end, in 43 recorded
/// cases (GH #3012).
const AGY_SUBMIT_SECS: i64 = 60;

/// Whether agy still holds input typed at `delivered_at` behind the turn that
/// was running then. agy submits all held input when that turn ends, so nothing
/// is held once a new `USER_INPUT` appears or [`AGY_SUBMIT_SECS`] pass after the
/// end. Nor is it when the worker has written no output for `stall_secs`: an
/// error, a system notice or an unknown step is not its work. This is never
/// evidence of a read.
pub fn agy_holds_input(path: &Path, delivered_at: DateTime<Utc>, now: DateTime<Utc>, stall_secs: i64) -> bool {
    // Steps carry whole seconds. A turn end in the delivery second may be
    // either side of it, so it counts as after.
    let delivered = delivered_at.timestamp();
    let (mut running, mut submitted, mut ended, mut latest) = (false, false, None, None);
    for_each_jsonl(path, |value| {
        let Some(at) = agy_step_time(value).filter(|at| *at <= now) else {
            return;
        };
        match agy_step(value) {
            AgyStep::TurnStart if at.timestamp() <= delivered => {
                running = true;
                latest = Some(at);
            }
            AgyStep::TurnStart => {
                submitted |= value.get("type").and_then(Value::as_str) == Some("USER_INPUT");
            }
            AgyStep::TurnEnd if at.timestamp() < delivered => running = false,
            AgyStep::TurnEnd => {
                ended = ended.or(Some(at));
                latest = Some(at);
            }
            AgyStep::ToolCalls(_) | AgyStep::ToolResult => latest = Some(at),
            AgyStep::Other => {}
        }
    });
    let within = |at: DateTime<Utc>, secs| (now - at).num_seconds() <= secs;
    running
        && !submitted
        && ended.is_none_or(|at| within(at, AGY_SUBMIT_SECS))
        && latest.is_some_and(|at| within(at, stall_secs))
}

/// Whether a Claude transcript's bounded tail holds a turn record written at or
/// after `since`: a turn start, assistant output or a turn end. A first turn
/// that is still running has no end, and a long one (large attachments and
/// request shapes) pushes its turn-start record out of the tail window, so
/// `latest_turn_observations` loses the wake and with it the reaction.
/// Assistant output from this launch proves its first prompt ran (GH #2338).
pub fn claude_turn_activity_since(artifact_path: &Path, since: DateTime<Utc>) -> bool {
    let mut seen = false;
    crate::worker_liveness::tail_records(artifact_path, |value| {
        seen = seen
            || json_timestamp(value).is_some_and(|at| at >= since)
                && (claude_user_text(value).is_some() || claude_is_assistant(value) || claude_is_turn_end(value));
    });
    seen
}

fn scan_claude_message(
    path: &Path,
    delivered_at: DateTime<Utc>,
    prompt: &str,
    notification_id: Option<i64>,
) -> HarnessObservations {
    if prompt.is_empty() {
        return HarnessObservations::default();
    }

    let mut matched_wake = None;
    let mut observations = HarnessObservations::default();
    for_each_jsonl(path, |value| {
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if at < delivered_at {
            return;
        }

        if matched_wake.is_none()
            && claude_user_text(value)
                .is_some_and(|text| text_matches_queued_prompt(text, prompt, notification_id))
        {
            matched_wake = Some(at);
            observations.wake = Some(ArtifactObservation {
                at,
                evidence: format!(
                    "Claude transcript {} contains a top-level textual user record matching the queued prompt",
                    path.display()
                ),
            });
            return;
        }

        let Some(wake_at) = matched_wake else {
            return;
        };
        if at < wake_at {
            return;
        }
        if observations.reaction.is_none() && claude_is_assistant(value) {
            observations.reaction = Some(ArtifactObservation {
                at,
                evidence: format!(
                    "Claude transcript {} contains an assistant record after the matched queued prompt",
                    path.display()
                ),
            });
        }
        if observations.completion.is_none() && claude_is_turn_end(value) {
            observations.completion = Some(ArtifactObservation {
                at,
                evidence: format!(
                    "Claude transcript {} contains an end_turn/turn_duration record after the matched queued prompt",
                    path.display()
                ),
            });
        }
    });
    observations
}

fn scan_codex_message(
    path: &Path,
    delivered_at: DateTime<Utc>,
    prompt: &str,
    notification_id: Option<i64>,
) -> HarnessObservations {
    if prompt.is_empty() {
        return HarnessObservations::default();
    }

    let mut starts = HashMap::<String, DateTime<Utc>>::new();
    let mut matched_inputs = Vec::<(DateTime<Utc>, String)>::new();
    let mut reactions = Vec::<(DateTime<Utc>, String)>::new();
    for_each_jsonl(path, |value| {
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if let Some(turn_id) = codex_turn_start_id(value) {
            starts.insert(turn_id.to_string(), at);
        }
        if at >= delivered_at {
            if let Some(turn_id) = codex_matching_user_turn(value, prompt, notification_id) {
                matched_inputs.push((at, turn_id.to_string()));
            }
            if let Some(turn_id) = codex_assistant_turn(value) {
                reactions.push((at, turn_id.to_string()));
            }
        }
    });

    let Some((input_at, turn_id)) = matched_inputs.into_iter().min_by_key(|(at, _)| *at) else {
        return HarnessObservations::default();
    };
    let (wake_at, wake_shape) = match starts.get(&turn_id).copied() {
        Some(start_at) if start_at >= delivered_at && start_at <= input_at => (
            start_at,
            "matching user response_item plus task_started/turn_started",
        ),
        _ => (
            input_at,
            "matching user response_item consumed in an active turn",
        ),
    };

    let reaction = reactions
        .into_iter()
        .filter(|(at, candidate_turn)| *at >= input_at && candidate_turn == &turn_id)
        .min_by_key(|(at, _)| *at)
        .map(|(at, _)| ArtifactObservation {
            at,
            evidence: format!(
                "Codex rollout {} contains an assistant response_item after the matched queued prompt in turn_id={turn_id}",
                path.display()
            ),
        });

    HarnessObservations {
        wake: Some(ArtifactObservation {
            at: wake_at,
            evidence: format!(
                "Codex rollout {} contains {wake_shape} for the exact queued prompt in turn_id={turn_id}",
                path.display()
            ),
        }),
        reaction,
        completion: None,
    }
}

pub fn codex_turn_end_kind(value: &Value) -> Option<&str> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    value
        .pointer("/payload/type")
        .and_then(Value::as_str)
        .filter(|kind| match *kind {
            "turn_completed" | "turn_complete" | "task_complete" | "turn_aborted" => true,
            "error" => crate::worker_liveness::codex_error_is_terminal(value),
            _ => false,
        })
}

fn scan_grok_completion(path: &Path, delivered_at: DateTime<Utc>) -> HarnessObservations {
    let events_path = grok_events_path(path);
    let mut observations = HarnessObservations::default();
    for_each_jsonl(&events_path, |value| {
        if value.get("type").and_then(Value::as_str) != Some("turn_ended") {
            return;
        }
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if at < delivered_at {
            return;
        }
        record(
            &mut observations.completion,
            ArtifactObservation {
                at,
                evidence: format!(
                    "Grok events artifact {} contains turn_ended; this is completion only, not message-correlated wake evidence",
                    events_path.display()
                ),
            },
            false,
        );
    });
    observations
}

/// What one agy `transcript.jsonl` step does to the turn. A step is one record:
/// `USER_INPUT` is a prompt, `SYSTEM_MESSAGE` a system notice (a finished
/// background task that re-invokes the model, or hook context inside a turn, see
/// [`agy_starts_turn`]), `PLANNER_RESPONSE` the model's output
/// (it lists the tool calls it makes, and ends the turn when it makes none) and
/// `GENERIC` one finished tool call. Steps carry no call ids, and a timestamp
/// only as `created_at` in whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyStep {
    TurnStart,
    ToolCalls(usize),
    ToolResult,
    TurnEnd,
    Other,
}

pub fn agy_step(value: &Value) -> AgyStep {
    match value.get("type").and_then(Value::as_str) {
        Some("USER_INPUT" | "SYSTEM_MESSAGE") => AgyStep::TurnStart,
        Some("GENERIC") => AgyStep::ToolResult,
        Some("PLANNER_RESPONSE") => {
            let calls = value
                .get("tool_calls")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if calls > 0 {
                AgyStep::ToolCalls(calls)
            } else if value.get("status").and_then(Value::as_str) == Some("DONE") {
                AgyStep::TurnEnd
            } else {
                AgyStep::Other
            }
        }
        _ => AgyStep::Other,
    }
}

/// Whether a step opens a new turn. A `SYSTEM_MESSAGE` during an open turn is
/// hook context for that turn; only one between turns wakes its own.
pub fn agy_starts_turn(value: &Value, turn_open: bool) -> bool {
    agy_step(value) == AgyStep::TurnStart
        && !(turn_open && value.get("type").and_then(Value::as_str) == Some("SYSTEM_MESSAGE"))
}

pub fn agy_step_time(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.get("created_at")?.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

pub fn record(slot: &mut Option<ArtifactObservation>, candidate: ArtifactObservation, latest: bool) {
    let replace = match slot {
        None => true,
        Some(existing) if latest => candidate.at >= existing.at,
        Some(existing) => candidate.at < existing.at,
    };
    if replace {
        *slot = Some(candidate);
    }
}

pub fn for_each_jsonl(path: &Path, mut visit: impl FnMut(&Value)) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        visit(&value);
    }
}

pub fn json_timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value
        .get("timestamp")
        .or_else(|| value.get("ts"))
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

/// A top-level textual user record: the Claude turn-start boundary. Local
/// commands and bash-mode (`!`) input and output never reach the model, and an
/// interrupt record ends a turn.
pub fn claude_user_text(value: &Value) -> Option<&str> {
    claude_text(value).filter(|text| !text.trim_start().starts_with(CLAUDE_INTERRUPT))
}

/// Claude records Esc as this user text and writes no turn_duration after it.
const CLAUDE_INTERRUPT: &str = "[Request interrupted by user";

fn claude_text(value: &Value) -> Option<&str> {
    if value.get("type").and_then(Value::as_str) != Some("user")
        || value.pointer("/message/role").and_then(Value::as_str) != Some("user")
        || value.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = value.pointer("/message/content")?;
    let local_command = |text: &str| ["<command-name>", "<local-command-stdout>", "<local-command-caveat>", "<bash-input>", "<bash-stdout>"]
        .iter().any(|prefix| text.trim_start().starts_with(prefix));
    if let Some(text) = content.as_str() {
        return (!text.trim().is_empty() && !local_command(text)).then_some(text);
    }
    content.as_array()?.iter().find_map(|part| {
        (part.get("type").and_then(Value::as_str) == Some("text"))
            .then(|| part.get("text").and_then(Value::as_str))
            .flatten()
            .filter(|text| !text.trim().is_empty() && !local_command(text))
    })
}

pub fn claude_is_assistant(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("assistant")
        && value.pointer("/message/role").and_then(Value::as_str) == Some("assistant")
        && value.get("isSidechain").and_then(Value::as_bool) != Some(true)
}

pub fn claude_is_turn_end(value: &Value) -> bool {
    (value.get("type").and_then(Value::as_str) == Some("system")
        && value.get("subtype").and_then(Value::as_str) == Some("turn_duration"))
        || claude_text(value).is_some_and(|text| text.trim_start().starts_with(CLAUDE_INTERRUPT))
        || context_limit_exceeded(value, cas_mux::SupervisorCli::Claude)
        || (claude_is_assistant(value)
            && value
                .pointer("/message/stop_reason")
                .and_then(Value::as_str)
                == Some("end_turn"))
}

pub fn context_limit_exceeded(value: &Value, cli: cas_mux::SupervisorCli) -> bool {
    match cli {
        cas_mux::SupervisorCli::Claude => value["type"] == "assistant"
            && value["isApiErrorMessage"] == true
            && value["isSidechain"] != true
            && value.pointer("/message/content").and_then(Value::as_array).is_some_and(|parts| {
                parts.iter().any(|part| part["type"] == "text"
                    && part["text"].as_str().is_some_and(|text| text.starts_with("Prompt is too long")))
            }),
        cas_mux::SupervisorCli::Codex => value["type"] == "event_msg"
            && matches!(value["payload"]["type"].as_str(),
                Some("task_complete" | "turn_complete" | "turn_completed" | "turn_aborted"))
            && value["payload"]["error"]["codex_error_info"] == "context_window_exceeded",
        _ => false,
    }
}

pub fn codex_turn_start_id(value: &Value) -> Option<&str> {
    let payload = value.get("payload")?;
    (value.get("type").and_then(Value::as_str) == Some("event_msg")
        && payload
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| matches!(kind, "task_started" | "turn_started")))
    .then(|| payload.get("turn_id").and_then(Value::as_str))
    .flatten()
}

fn codex_matching_user_turn<'a>(
    value: &'a Value,
    prompt: &str,
    notification_id: Option<i64>,
) -> Option<&'a str> {
    let payload = value.get("payload")?;
    if value.get("type").and_then(Value::as_str) != Some("response_item")
        || payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return None;
    }
    let matches = payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("input_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .any(|text| text_matches_queued_prompt(text, prompt, notification_id));
    matches.then(|| codex_response_turn_id(payload)).flatten()
}

fn text_matches_queued_prompt(text: &str, prompt: &str, notification_id: Option<i64>) -> bool {
    let mut text = text.trim();
    // Native pasted-content records may repeat the id attribute on the
    // closing tag (see ambient-supervisor-replay.json). Keep the entire body
    // intact and reject an incomplete wrapper rather than matching a fragment.
    if text.starts_with("<pasted_content ") {
        let Some((opening, body)) = text.split_once('>') else {
            return false;
        };
        let closing = format!("</{}>", &opening[1..]);
        let Some(body) = body
            .strip_suffix(&closing)
            .or_else(|| body.strip_suffix("</pasted_content>"))
        else {
            return false;
        };
        text = body.trim();
    }
    if text.starts_with("Message from ") {
        let Some((_, body)) = text.split_once(": ") else {
            return false;
        };
        text = body.trim();
    }
    if text.starts_with("<teammate-message ") {
        let Some((_, body)) = text.split_once('>') else {
            return false;
        };
        let Some(body) = body.strip_suffix("</teammate-message>") else {
            return false;
        };
        text = body.trim();
    }
    if let Some(id) = notification_id {
        let Some(frame) = text.strip_prefix(&format!("[cas #{id} ")) else {
            return false;
        };
        let Some(body) = framed_body(frame) else {
            return false;
        };
        // A machine frame alone is never consumption: the entire stored body
        // must be present. In particular, a pointer is not the queued message.
        text = body.trim();
    }
    text == prompt.trim()
}

fn codex_assistant_turn(value: &Value) -> Option<&str> {
    let payload = value.get("payload")?;
    (value.get("type").and_then(Value::as_str) == Some("response_item")
        && payload.get("type").and_then(Value::as_str) == Some("message")
        && payload.get("role").and_then(Value::as_str) == Some("assistant"))
    .then(|| codex_response_turn_id(payload))
    .flatten()
}

pub fn codex_response_turn_id(payload: &Value) -> Option<&str> {
    payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|metadata| metadata.get("turn_id"))
        .and_then(Value::as_str)
}

pub fn grok_events_path(updates_path: &Path) -> PathBuf {
    updates_path.with_file_name("events.jsonl")
}

/// Observe the latest concrete turn records for `worker_status`.
pub fn latest_turn_observations(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
) -> HarnessObservations {
    match cli {
        cas_mux::SupervisorCli::Claude => scan_claude_turns(artifact_path, None, true),
        cas_mux::SupervisorCli::Codex => scan_codex_turns(artifact_path),
        cas_mux::SupervisorCli::Grok => scan_grok(artifact_path, None, true),
        cas_mux::SupervisorCli::OpenCode => {
            scan_opencode(artifact_path, true, |value| opencode_kind(value) == Some("turn_started"))
        }
        cas_mux::SupervisorCli::Agy => scan_agy_turns(artifact_path),
    }
}

/// Return whether the harness recorded a turn completion after `after`.
///
/// A wake-gate decline is a snapshot of a busy recipient, not a delivery
/// failure. Once that recipient completes the turn, the daemon may retry the
/// pending wake immediately instead of waiting for the next cadence interval.
/// Keep this evidence separate from message-specific reaction: a completed
/// turn may have been unrelated to the queued row, but it still establishes
/// the turn boundary the gate was waiting for.
#[cfg(test)]
pub fn turn_completed_after(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
    after: DateTime<Utc>,
) -> bool {
    turn_completion_after(artifact_path, cli, after).is_some()
}

/// Return the latest authoritative turn-completion timestamp after `after`.
pub fn turn_completion_after(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
    after: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let observations = latest_turn_observations(artifact_path, cli);
    observations
        .completion
        .filter(|completion| completion.at > after)
        .map(|completion| completion.at)
}

fn scan_claude_turns(
    path: &Path,
    after: Option<DateTime<Utc>>,
    latest: bool,
) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    for_each_turn_jsonl(path, latest, |value| {
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if after.is_some_and(|floor| at < floor) {
            return;
        }

        if claude_user_text(value).is_some() {
            record(
                &mut observations.wake,
                ArtifactObservation {
                    at,
                    evidence: format!(
                        "Claude transcript {} contains a top-level textual user turn-start record",
                        path.display()
                    ),
                },
                latest,
            );
            return;
        }

        let wake_at = observations.wake.as_ref().map(|observation| observation.at);
        if wake_at.is_some_and(|wake_at| at >= wake_at) && claude_is_assistant(value) {
            record(
                &mut observations.reaction,
                ArtifactObservation {
                    at,
                    evidence: format!(
                        "Claude transcript {} contains an assistant record after the observed turn start",
                        path.display()
                    ),
                },
                latest,
            );
        }
        if claude_is_turn_end(value) {
            record(
                &mut observations.completion,
                ArtifactObservation {
                    at,
                    evidence: format!(
                        "Claude transcript {} contains an end_turn/turn_duration record",
                        path.display()
                    ),
                },
                latest,
            );
        }
    });
    discard_reaction_before_wake(&mut observations);
    discard_completion_before_wake(&mut observations);
    observations
}

const CODEX_TURN_RECORD_MARKERS: &[&str] = &[
    "task_started",
    "turn_started",
    "task_complete",
    "turn_complete",
    "turn_aborted",
    "\"error\"",
    "agent_message",
    "\"assistant\"",
];

fn scan_codex_turns(path: &Path) -> HarnessObservations {
    type Candidate = (Option<String>, ArtifactObservation);
    let mut observations = HarnessObservations::default();
    let mut reactions: Vec<Candidate> = Vec::new();
    let mut completions: Vec<Candidate> = Vec::new();
    let mut start_turn = None;
    crate::worker_liveness::rev_rollout_records(path, CODEX_TURN_RECORD_MARKERS, |value| {
        let Some(at) = json_timestamp(value) else {
            return ControlFlow::Continue(());
        };
        if let Some(turn) = codex_turn_start_id(value) {
            start_turn = Some(turn.to_owned());
            observations.wake = Some(ArtifactObservation {
                at,
                evidence: format!(
                    "Codex rollout {} contains event_msg.payload.type=task_started/turn_started",
                    path.display()
                ),
            });
            return ControlFlow::Break(());
        }
        let turn = explicit_codex_turn_id(value);
        let new_turn = |seen: &[Candidate]| seen.iter().all(|(id, _)| id.as_deref() != turn);
        if codex_is_assistant_reaction(value) && new_turn(&reactions) {
            reactions.push((
                turn.map(str::to_owned),
                ArtifactObservation {
                    at,
                    evidence: format!(
                        "Codex rollout {} contains an assistant response after the observed turn start",
                        path.display()
                    ),
                },
            ));
        }
        if let Some(kind) = codex_turn_end_kind(value)
            && new_turn(&completions)
        {
            completions.push((
                turn.map(str::to_owned),
                ArtifactObservation {
                    at,
                    evidence: format!("Codex rollout {} contains {kind}", path.display()),
                },
            ));
        }
        ControlFlow::Continue(())
    });
    let pick = |candidates: Vec<Candidate>| {
        candidates
            .into_iter()
            .find(|(turn, _)| {
                start_turn.is_none() || turn.is_none() || turn.as_deref() == start_turn.as_deref()
            })
            .map(|(_, observation)| observation)
    };
    observations.reaction = pick(reactions);
    observations.completion = pick(completions);
    if observations.wake.is_none() {
        observations.reaction = None;
    }
    discard_reaction_before_wake(&mut observations);
    discard_completion_before_wake(&mut observations);
    observations
}

fn scan_grok(path: &Path, after: Option<DateTime<Utc>>, latest: bool) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    for_each_turn_jsonl(path, latest, |value| {
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if after.is_some_and(|floor| at < floor) {
            return;
        }
        let kind = value.get("type").and_then(Value::as_str);
        if matches!(kind, Some("turn_started" | "task_started")) {
            record(
                &mut observations.wake,
                ArtifactObservation {
                    at,
                    evidence: format!("Grok updates artifact {} contains {kind:?}", path.display()),
                },
                latest,
            );
            return;
        }
        let wake_at = observations.wake.as_ref().map(|observation| observation.at);
        if wake_at.is_some_and(|wake_at| at >= wake_at)
            && matches!(kind, Some("assistant_message" | "agent_message"))
        {
            record(
                &mut observations.reaction,
                ArtifactObservation {
                    at,
                    evidence: format!(
                        "Grok updates artifact {} contains an assistant/agent message after the observed turn start",
                        path.display()
                    ),
                },
                latest,
            );
        }
    });

    let events_path = grok_events_path(path);
    for_each_jsonl(&events_path, |value| {
        if value.get("type").and_then(Value::as_str) != Some("turn_ended") {
            return;
        }
        let Some(at) = json_timestamp(value) else {
            return;
        };
        if after.is_some_and(|floor| at < floor) {
            return;
        }
        record(
            &mut observations.completion,
            ArtifactObservation {
                at,
                evidence: format!(
                    "Grok events artifact {} contains turn_ended",
                    events_path.display()
                ),
            },
            latest,
        );
    });
    discard_reaction_before_wake(&mut observations);
    discard_completion_before_wake(&mut observations);
    observations
}

/// The latest turn of an agy transcript. Steps are read in file order, so a
/// new turn start drops the previous turn's reaction and completion even when
/// both fall in the same second.
fn scan_agy_turns(path: &Path) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    // Also true when the tail begins inside a turn whose start it cut off.
    let mut open = false;
    crate::worker_liveness::tail_records(path, |value| {
        let Some(at) = agy_step_time(value) else {
            return;
        };
        let step = agy_step(value);
        let observed = |what: &str| ArtifactObservation {
            at,
            evidence: format!("agy transcript {} contains {what}", path.display()),
        };
        match step {
            AgyStep::TurnStart if agy_starts_turn(value, open) => {
                observations = HarnessObservations {
                    wake: Some(observed("a turn start")),
                    ..HarnessObservations::default()
                };
            }
            AgyStep::ToolCalls(_) | AgyStep::TurnEnd => {
                if observations.wake.is_some() {
                    observations.reaction = Some(observed("model output after the turn start"));
                }
                if step == AgyStep::TurnEnd {
                    observations.completion = Some(observed("a turn end"));
                }
            }
            AgyStep::TurnStart | AgyStep::ToolResult | AgyStep::Other => {}
        }
        open = match step {
            AgyStep::TurnEnd => false,
            AgyStep::Other => open,
            _ => true,
        };
    });
    observations
}

/// One row of the transcript Cassy's OpenCode plugin writes:
/// `session_started` (the plugin loaded), `turn_started`,
/// `prompt`, `note` (text before a tool call), `tool_started`, `tool_ended`,
/// `compacted` or `turn_ended`.
pub fn opencode_kind(value: &Value) -> Option<&str> {
    value.get("type").and_then(Value::as_str)
}

fn scan_opencode_message(
    path: &Path,
    delivered_at: DateTime<Utc>,
    prompt: &str,
    notification_id: Option<i64>,
) -> HarnessObservations {
    if prompt.is_empty() {
        return HarnessObservations::default();
    }
    scan_opencode(path, false, |value| {
        opencode_kind(value) == Some("prompt")
            && json_timestamp(value).is_some_and(|at| at >= delivered_at)
            && value.get("text").and_then(Value::as_str)
                .is_some_and(|text| text_matches_queued_prompt(text, prompt, notification_id))
    })
}

/// What followed the row `starts` accepts: the newest such row with `latest`,
/// otherwise the first. Rows are read in file order, because a turn can start,
/// answer and end within one millisecond.
fn scan_opencode(path: &Path, latest: bool, starts: impl Fn(&Value) -> bool) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    for_each_turn_jsonl(path, latest, |value| {
        let Some(at) = json_timestamp(value) else {
            return;
        };
        let observed = |what: &str| ArtifactObservation {
            at,
            evidence: format!("OpenCode transcript {} contains {what}", path.display()),
        };
        if (latest || observations.wake.is_none()) && starts(value) {
            observations = HarnessObservations {
                wake: Some(observed("the turn start or matching prompt")),
                ..HarnessObservations::default()
            };
            return;
        }
        if observations.wake.is_none() {
            return;
        }
        let ended = opencode_kind(value) == Some("turn_ended");
        let answered = ended && value["text"].as_str().is_some_and(|text| !text.is_empty());
        if answered || matches!(opencode_kind(value), Some("note" | "tool_started")) {
            record(&mut observations.reaction, observed("model output after it"), latest);
        }
        if ended {
            record(&mut observations.completion, observed("the turn end after it"), latest);
        }
    });
    observations
}

fn discard_reaction_before_wake(observations: &mut HarnessObservations) {
    if observations
        .wake
        .as_ref()
        .zip(observations.reaction.as_ref())
        .is_some_and(|(wake, reaction)| reaction.at < wake.at)
    {
        observations.reaction = None;
    }
}

fn discard_completion_before_wake(observations: &mut HarnessObservations) {
    if observations
        .wake
        .as_ref()
        .zip(observations.completion.as_ref())
        .is_some_and(|(wake, completion)| completion.at < wake.at)
    {
        observations.completion = None;
    }
}

fn for_each_turn_jsonl(path: &Path, latest: bool, visit: impl FnMut(&Value)) {
    if latest {
        crate::worker_liveness::tail_records(path, visit);
    } else {
        for_each_jsonl(path, visit);
    }
}

fn explicit_codex_turn_id(value: &Value) -> Option<&str> {
    let payload = value.get("payload")?;
    payload
        .get("turn_id")
        .and_then(Value::as_str)
        .or_else(|| codex_response_turn_id(payload))
}

fn codex_is_assistant_reaction(value: &Value) -> bool {
    let outer = value.get("type").and_then(Value::as_str);
    let payload = value.get("payload");
    (outer == Some("response_item")
        && payload
            .and_then(|payload| payload.get("type"))
            .and_then(Value::as_str)
            == Some("message")
        && payload
            .and_then(|payload| payload.get("role"))
            .and_then(Value::as_str)
            == Some("assistant"))
        || (outer == Some("event_msg")
            && payload
                .and_then(|payload| payload.get("type"))
                .and_then(Value::as_str)
                == Some("agent_message"))
}

#[cfg(test)]
mod tests;
