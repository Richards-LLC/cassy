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
//!   turn ends (a `PLANNER_RESPONSE` with no tool calls). Steps carry no
//!   message correlation, so per-message wake and reaction stay unobserved.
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
pub(crate) struct ArtifactObservation {
    pub at: DateTime<Utc>,
    pub evidence: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HarnessObservations {
    pub wake: Option<ArtifactObservation>,
    pub reaction: Option<ArtifactObservation>,
    pub completion: Option<ArtifactObservation>,
}

/// Observe the first concrete wake/reaction records at or after delivery.
pub(crate) fn observations_after_delivery(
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
        // OpenCode has no artifact transcript. Its mapped session observation
        // is resolved by factory_ops/message.rs with the CAS projection.
        cas_mux::SupervisorCli::OpenCode => HarnessObservations::default(),
        // agy steps carry no message correlation (cas-ef31 owns delivery), so
        // a per-message observation stays unknown rather than implying a turn.
        cas_mux::SupervisorCli::Agy => HarnessObservations::default(),
    }
}

/// Correlate a concrete queued message, including the daemon's provenance
/// frame, with its recipient's transcript. Both the id and the complete body
/// must match; a pointer, quoted fragment or same-body sibling is insufficient.
/// Unsupported wire shapes remain unknown rather than implying consumption.
pub(crate) fn observations_for_queued_message(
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
        _ => HarnessObservations::default(),
    }
}

/// Observe the latest concrete turn records for `worker_status`.
pub(crate) fn latest_turn_observations(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
) -> HarnessObservations {
    match cli {
        cas_mux::SupervisorCli::Claude => scan_claude_turns(artifact_path, None, true),
        cas_mux::SupervisorCli::Codex => scan_codex_turns(artifact_path),
        cas_mux::SupervisorCli::Grok => scan_grok(artifact_path, None, true),
        // OpenCode has no artifact transcript. Its mapped session observation
        // is resolved by factory_ops/message.rs with the CAS projection.
        cas_mux::SupervisorCli::OpenCode => HarnessObservations::default(),
        cas_mux::SupervisorCli::Agy => scan_agy_turns(artifact_path),
    }
}

/// Whether a Claude transcript's bounded tail holds a turn record written at or
/// after `since`: a turn start, assistant output or a turn end. A first turn
/// that is still running has no end, and a long one (large attachments and
/// request shapes) pushes its turn-start record out of the tail window, so
/// `latest_turn_observations` loses the wake and with it the reaction.
/// Assistant output from this launch proves its first prompt ran (GH #2338).
pub(crate) fn claude_turn_activity_since(artifact_path: &Path, since: DateTime<Utc>) -> bool {
    let mut seen = false;
    super::worker_liveness::tail_records(artifact_path, |value| {
        seen = seen
            || json_timestamp(value).is_some_and(|at| at >= since)
                && (claude_user_text(value).is_some() || claude_is_assistant(value) || claude_is_turn_end(value));
    });
    seen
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
pub(crate) fn turn_completed_after(
    artifact_path: &Path,
    cli: cas_mux::SupervisorCli,
    after: DateTime<Utc>,
) -> bool {
    turn_completion_after(artifact_path, cli, after).is_some()
}

/// Return the latest authoritative turn-completion timestamp after `after`.
pub(crate) fn turn_completion_after(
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
    super::worker_liveness::rev_rollout_records(path, CODEX_TURN_RECORD_MARKERS, |value| {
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

pub(crate) fn codex_turn_end_kind(value: &Value) -> Option<&str> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    value
        .pointer("/payload/type")
        .and_then(Value::as_str)
        .filter(|kind| match *kind {
            "turn_completed" | "turn_complete" | "task_complete" | "turn_aborted" => true,
            "error" => super::worker_liveness::codex_error_is_terminal(value),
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

/// What one agy `transcript.jsonl` step does to the turn. A step is one record:
/// `USER_INPUT` is a prompt, `SYSTEM_MESSAGE` a system notice that re-invokes
/// the model (a finished background task), `PLANNER_RESPONSE` the model's output
/// (it lists the tool calls it makes, and ends the turn when it makes none) and
/// `GENERIC` one finished tool call. Steps carry no call ids, and a timestamp
/// only as `created_at` in whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgyStep {
    TurnStart,
    ToolCalls(usize),
    ToolResult,
    TurnEnd,
    Other,
}

pub(crate) fn agy_step(value: &Value) -> AgyStep {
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

pub(crate) fn agy_step_time(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.get("created_at")?.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// The latest turn of an agy transcript. Steps are read in file order, so a
/// new turn start drops the previous turn's reaction and completion even when
/// both fall in the same second.
fn scan_agy_turns(path: &Path) -> HarnessObservations {
    let mut observations = HarnessObservations::default();
    super::worker_liveness::tail_records(path, |value| {
        let Some(at) = agy_step_time(value) else {
            return;
        };
        let step = agy_step(value);
        let observed = |what: &str| ArtifactObservation {
            at,
            evidence: format!("agy transcript {} contains {what}", path.display()),
        };
        match step {
            AgyStep::TurnStart => {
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
            AgyStep::ToolResult | AgyStep::Other => {}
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

fn record(slot: &mut Option<ArtifactObservation>, candidate: ArtifactObservation, latest: bool) {
    let replace = match slot {
        None => true,
        Some(existing) if latest => candidate.at >= existing.at,
        Some(existing) => candidate.at < existing.at,
    };
    if replace {
        *slot = Some(candidate);
    }
}

fn for_each_turn_jsonl(path: &Path, latest: bool, visit: impl FnMut(&Value)) {
    if latest {
        super::worker_liveness::tail_records(path, visit);
    } else {
        for_each_jsonl(path, visit);
    }
}

fn for_each_jsonl(path: &Path, mut visit: impl FnMut(&Value)) {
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

fn json_timestamp(value: &Value) -> Option<DateTime<Utc>> {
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
pub(crate) fn claude_user_text(value: &Value) -> Option<&str> {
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

fn claude_is_assistant(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("assistant")
        && value.pointer("/message/role").and_then(Value::as_str) == Some("assistant")
        && value.get("isSidechain").and_then(Value::as_bool) != Some(true)
}

pub(crate) fn claude_is_turn_end(value: &Value) -> bool {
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

pub(crate) fn context_limit_exceeded(value: &Value, cli: cas_mux::SupervisorCli) -> bool {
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

fn codex_turn_start_id(value: &Value) -> Option<&str> {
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
        let Some((_, body)) = frame.split_once("]\n") else {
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

fn explicit_codex_turn_id(value: &Value) -> Option<&str> {
    let payload = value.get("payload")?;
    payload
        .get("turn_id")
        .and_then(Value::as_str)
        .or_else(|| codex_response_turn_id(payload))
}

fn codex_response_turn_id(payload: &Value) -> Option<&str> {
    payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|metadata| metadata.get("turn_id"))
        .and_then(Value::as_str)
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

fn grok_events_path(updates_path: &Path) -> PathBuf {
    updates_path.with_file_name("events.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_lines(path: &Path, lines: &[&str]) {
        let mut file = std::fs::File::create(path).unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    fn ts(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn codex_observes_artifact_records_after_delivery() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}"#,
                r#"{"timestamp":"2026-07-31T20:00:10Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{"type":"task_started","turn_id":"wanted"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02.500Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Message from supervisor: act"}],"internal_chat_message_metadata_passthrough":{"turn_id":"wanted"}}}"#,
                r#"{"timestamp":"2026-07-31T20:01:03Z","type":"response_item","payload":{"type":"message","role":"assistant","internal_chat_message_metadata_passthrough":{"turn_id":"wanted"}}}"#,
            ],
        );

        let got = observations_after_delivery(
            &rollout,
            cas_mux::SupervisorCli::Codex,
            ts("2026-07-31T20:01:00Z"),
            "act",
        );
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert_eq!(got.reaction.unwrap().at, ts("2026-07-31T20:01:03Z"));
    }

    #[test]
    fn elapsed_time_never_turns_an_unobserved_message_into_observed() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"event_msg","payload":{"type":"task_complete"}}"#,
                r#"{"timestamp":"2026-07-31T20:02:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"unrelated"}}"#,
                r#"{"timestamp":"2026-07-31T20:02:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Message from supervisor: a different prompt"}],"internal_chat_message_metadata_passthrough":{"turn_id":"unrelated"}}}"#,
                r#"{"timestamp":"2026-07-31T20:02:02Z","type":"response_item","payload":{"type":"message","role":"assistant","internal_chat_message_metadata_passthrough":{"turn_id":"unrelated"}}}"#,
            ],
        );

        let got = observations_after_delivery(
            &rollout,
            cas_mux::SupervisorCli::Codex,
            ts("2020-01-01T00:00:00Z"),
            "the prompt that never woke",
        );
        assert!(got.wake.is_none());
        assert!(got.reaction.is_none());
    }

    #[test]
    fn claude_transport_only_record_is_not_promoted_to_wake_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("claude.jsonl");
        write_lines(
            &transcript,
            &[r#"{"timestamp":"2026-07-31T20:01:02Z","type":"user","message":"inbox persisted"}"#],
        );
        let got = observations_after_delivery(
            &transcript,
            cas_mux::SupervisorCli::Claude,
            ts("2026-07-31T20:01:00Z"),
            "inbox persisted",
        );
        assert_eq!(got, HarnessObservations::default());
    }

    #[test]
    fn claude_teammate_transcript_records_turn_boundaries_and_reaction() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("claude.jsonl");
        write_lines(
            &transcript,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"user","isSidechain":false,"message":{"role":"user","content":"old prompt"}}"#,
                r#"{"timestamp":"2026-07-31T20:00:01Z","type":"assistant","isSidechain":false,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"old answer"}]}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"user","isSidechain":false,"message":{"role":"user","content":"<teammate-message teammate_id=\"supervisor\">interrupt now</teammate-message>"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:03Z","type":"assistant","isSidechain":false,"message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"ack"}]}}"#,
                r#"{"timestamp":"2026-07-31T20:01:04Z","type":"system","subtype":"turn_duration"}"#,
            ],
        );

        let got = observations_after_delivery(
            &transcript,
            cas_mux::SupervisorCli::Claude,
            ts("2026-07-31T20:01:00Z"),
            "interrupt now",
        );
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert_eq!(got.reaction.unwrap().at, ts("2026-07-31T20:01:03Z"));
        assert_eq!(got.completion.unwrap().at, ts("2026-07-31T20:01:04Z"));
        assert!(turn_completed_after(
            &transcript,
            cas_mux::SupervisorCli::Claude,
            ts("2026-07-31T20:01:00Z"),
        ));
        assert_eq!(
            turn_completion_after(
                &transcript,
                cas_mux::SupervisorCli::Claude,
                ts("2026-07-31T20:01:03Z"),
            ),
            Some(ts("2026-07-31T20:01:04Z")),
        );
        assert!(!turn_completed_after(
            &transcript,
            cas_mux::SupervisorCli::Claude,
            ts("2026-07-31T20:01:04Z"),
        ));
    }

    #[test]
    fn latest_claude_turn_ignores_tool_results_and_uses_textual_user_watermark() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("claude.jsonl");
        write_lines(
            &transcript,
            &[
                r#"{"timestamp":"2026-07-31T20:01:00Z","type":"user","isSidechain":false,"message":{"role":"user","content":"start work"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:01Z","type":"assistant","isSidechain":false,"message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1"}]}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1"}]}}"#,
                r#"{"timestamp":"2026-07-31T20:01:03Z","type":"assistant","isSidechain":false,"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#,
                r#"{"timestamp":"2026-07-31T20:01:04Z","type":"system","subtype":"turn_duration"}"#,
                r#"{"timestamp":"2026-07-31T20:01:05Z","type":"user","isMeta":true,"message":{"role":"user","content":"<local-command-caveat>The command below was run directly in Claude Code</local-command-caveat>"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:06Z","type":"user","message":{"role":"user","content":"<command-name>/mcp</command-name><command-message>mcp</command-message><command-args>reconnect cas</command-args>"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:07Z","type":"user","message":{"role":"user","content":"<local-command-stdout>Successfully reconnected to cas</local-command-stdout>"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:07.500Z","type":"user","message":{"role":"user","content":"<bash-input>ls</bash-input>"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:07.600Z","type":"user","message":{"role":"user","content":"<bash-stdout>a</bash-stdout><bash-stderr></bash-stderr>"}}"#,
            ],
        );

        let got = latest_turn_observations(&transcript, cas_mux::SupervisorCli::Claude);
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:00Z"));
        assert_eq!(got.reaction.unwrap().at, ts("2026-07-31T20:01:03Z"));
        assert_eq!(got.completion.unwrap().at, ts("2026-07-31T20:01:04Z"));
        let mut rows = std::fs::read_to_string(&transcript).unwrap();
        rows.push_str("\n{\"timestamp\":\"2026-07-31T20:01:08Z\",\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Please explain <command-name>/mcp</command-name>\"}}\n");
        std::fs::write(&transcript, rows).unwrap();
        let active = latest_turn_observations(&transcript, cas_mux::SupervisorCli::Claude);
        assert_eq!(active.wake.unwrap().at, ts("2026-07-31T20:01:08Z"));
        assert!(active.completion.is_none(), "a genuine later user turn remains busy");
    }

    /// Recorded agy transcripts (headless live runs, agy 1.5.26), read as they
    /// grew: a prefix of the file is what the daemon sees mid-turn.
    #[test]
    fn agy_live_transcript_records_turn_boundaries_and_reaction() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("transcript.jsonl");
        let observe = |text: &str, lines: usize| {
            let prefix: String = text
                .lines()
                .take(lines)
                .map(|line| format!("{line}\n"))
                .collect();
            std::fs::write(&transcript, prefix).unwrap();
            let got = latest_turn_observations(&transcript, cas_mux::SupervisorCli::Agy);
            (
                got.wake.map(|at| at.at),
                got.reaction.map(|at| at.at),
                got.completion.map(|at| at.at),
            )
        };
        let parallel =
            include_str!("../../../../../cas-cli/tests/fixtures/worker-liveness/agy-parallel-calls.jsonl");
        let start = ts("2026-12-09T03:20:16Z");
        assert_eq!(observe(parallel, 1), (Some(start), None, None));
        assert_eq!(observe(parallel, 3), (Some(start), Some(start), None));
        assert_eq!(
            observe(parallel, 5),
            (
                Some(start),
                Some(ts("2026-12-09T03:20:25Z")),
                Some(ts("2026-12-09T03:20:25Z"))
            )
        );

        // A background task finishing re-invokes the model: the new turn start
        // drops the previous turn's completion until its own end.
        let background =
            include_str!("../../../../../cas-cli/tests/fixtures/worker-liveness/agy-background-task.jsonl");
        let resumed = ts("2026-12-09T03:17:23Z");
        assert_eq!(observe(background, 6).2, Some(ts("2026-12-09T03:17:11Z")));
        assert_eq!(observe(background, 7), (Some(resumed), None, None));
        assert_eq!(
            observe(background, 8),
            (Some(resumed), Some(resumed), Some(resumed))
        );
    }

    #[test]
    fn grok_turn_end_is_completion_not_invented_wake() {
        let temp = tempfile::tempdir().unwrap();
        let updates = temp.path().join("updates.jsonl");
        let events = temp.path().join("events.jsonl");
        write_lines(&updates, &[]);
        write_lines(
            &events,
            &[r#"{"ts":"2026-07-31T20:01:05Z","type":"turn_ended","outcome":"completed"}"#],
        );
        let got = observations_after_delivery(
            &updates,
            cas_mux::SupervisorCli::Grok,
            ts("2026-07-31T20:01:00Z"),
            "act",
        );
        assert!(got.wake.is_none());
        assert_eq!(got.completion.unwrap().at, ts("2026-07-31T20:01:05Z"));
    }

    #[test]
    fn codex_steering_into_active_turn_is_concrete_consumption_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"active"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Message from supervisor: steer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"active"}}}"#,
                r#"{"timestamp":"2026-07-31T20:01:03Z","type":"response_item","payload":{"type":"message","role":"assistant","internal_chat_message_metadata_passthrough":{"turn_id":"active"}}}"#,
            ],
        );

        let got = observations_after_delivery(
            &rollout,
            cas_mux::SupervisorCli::Codex,
            ts("2026-07-31T20:01:00Z"),
            "steer",
        );
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert_eq!(got.reaction.unwrap().at, ts("2026-07-31T20:01:03Z"));
    }

    #[test]
    fn latest_codex_turn_selects_latest_start() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"first"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{"type":"task_started","turn_id":"second"}}"#,
            ],
        );
        let got = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
    }

    #[test]
    fn latest_turn_does_not_reuse_an_older_turns_reaction() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"first"}}"#,
                r#"{"timestamp":"2026-07-31T20:00:01Z","type":"response_item","payload":{"type":"message","role":"assistant"}}"#,
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{"type":"task_started","turn_id":"second"}}"#,
            ],
        );
        let got = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
        assert_eq!(got.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert!(got.reaction.is_none());
    }

    #[test]
    fn latest_codex_turn_ignores_reaction_and_completion_of_another_turn() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        let oversized_previous = format!(
            r#"{{"timestamp":"2026-07-31T20:04:00Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"{}"}}],"internal_chat_message_metadata_passthrough":{{"turn_id":"previous"}}}}}}"#,
            "x".repeat(700_000)
        );
        write_lines(
            &rollout,
            &[
                r#"{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{"type":"task_started","turn_id":"latest"}}"#,
                r#"{"timestamp":"2026-07-31T20:02:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"working"}],"internal_chat_message_metadata_passthrough":{"turn_id":"latest"}}}"#,
                r#"{"timestamp":"2026-07-31T20:03:00Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"latest"}}"#,
                oversized_previous.as_str(),
                r#"{"timestamp":"2026-07-31T20:04:01Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"previous"}}"#,
            ],
        );
        let got = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
        assert_eq!(got.reaction.unwrap().at, ts("2026-07-31T20:02:00Z"));
        assert_eq!(got.completion.unwrap().at, ts("2026-07-31T20:03:00Z"));
    }

    #[test]
    fn latest_codex_turn_start_survives_a_rollout_larger_than_the_tail_window() {
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        let event = |at: &str, kind: &str, turn: &str| {
            format!(r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"{kind}","turn_id":"{turn}"}}}}"#)
                .into_bytes()
        };
        let tool_output = |output: String| {
            format!(
                r#"{{"timestamp":"2026-07-31T20:05:00Z","type":"response_item","payload":{{"type":"function_call_output","call_id":"call_1","output":"{output}"}}}}"#
            )
            .into_bytes()
        };
        let quoted_start = tool_output(r#"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}"#.into());
        let assistant = br#"{"timestamp":"2026-07-31T20:07:00Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#.to_vec();
        let invalid_utf8 = b"\xff\xfe not json".to_vec();
        let write = |records: &[Vec<u8>]| {
            let mut bytes = Vec::new();
            for record in records {
                bytes.extend_from_slice(record);
                bytes.push(b'\n');
            }
            std::fs::write(&rollout, bytes).unwrap();
        };
        let mut records = vec![
            event("2026-07-31T20:00:00Z", "task_started", "ended"),
            event("2026-07-31T20:00:10Z", "task_complete", "ended"),
            event("2026-07-31T20:01:02Z", "task_started", "latest"),
            invalid_utf8,
            tool_output("x".repeat(300_000)),
            tool_output("x".repeat(700_000)),
            quoted_start,
            tool_output("x".repeat(300_000)),
            assistant,
        ];
        write(&records);
        let running = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
        assert_eq!(running.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert_eq!(running.reaction.unwrap().at, ts("2026-07-31T20:07:00Z"));
        assert!(running.completion.is_none());

        records.push(event("2026-07-31T20:08:00Z", "task_complete", "latest"));
        records.push(tool_output("x".repeat(300_000)));
        write(&records);
        let unterminated_start = event("2026-07-31T20:09:00Z", "task_started", "unterminated");
        let mut file = std::fs::OpenOptions::new().append(true).open(&rollout).unwrap();
        file.write_all(&unterminated_start).unwrap();
        let completed = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
        assert_eq!(completed.wake.unwrap().at, ts("2026-07-31T20:01:02Z"));
        assert_eq!(completed.completion.unwrap().at, ts("2026-07-31T20:08:00Z"));
    }

    #[test]
    fn oversized_codex_turn_records_are_classified_at_any_chunk_alignment() {
        const CHUNK: usize = 256 * 1024;
        let temp = tempfile::tempdir().unwrap();
        let rollout = temp.path().join("rollout.jsonl");
        for end_kind in ["task_complete", "turn_complete", "turn_aborted"] {
            for bloat in [0, 700_000] {
                for padding in [0, CHUNK - 1, CHUNK, 100_000] {
                    let body = "x".repeat(bloat);
                    let records = [
                        format!(r#"{{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{{"type":"task_started","turn_id":"latest","extra":"{body}"}}}}"#),
                        format!(r#"{{"timestamp":"2026-07-31T20:07:00Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"{body}"}}]}}}}"#),
                        format!(r#"{{"timestamp":"2026-07-31T20:08:00Z","type":"event_msg","payload":{{"type":"{end_kind}","turn_id":"latest","last_agent_message":"{body}"}}}}"#),
                        "p".repeat(padding),
                    ];
                    std::fs::write(&rollout, records.join("\n") + "\n").unwrap();
                    let got = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
                    let case = format!("{end_kind} bloat {bloat} padding {padding}");
                    assert_eq!(got.wake.map(|wake| wake.at), Some(ts("2026-07-31T20:01:02Z")), "{case}");
                    assert_eq!(got.reaction.map(|reaction| reaction.at), Some(ts("2026-07-31T20:07:00Z")), "{case}");
                    assert_eq!(got.completion.map(|end| end.at), Some(ts("2026-07-31T20:08:00Z")), "{case}");
                }
            }
        }
        let error_record = |message: &str, info: &str| {
            format!(r#"{{"timestamp":"2026-07-31T20:08:00Z","type":"event_msg","payload":{{"type":"error","message":"{message}","codex_error_info":"{info}"}}}}"#)
        };
        let head = error_record("", "").find(r#"","codex_error_info""#).unwrap();
        let straddle = "x".repeat(64 * 1024 - head - 3);
        for (info, lead, phrase, terminal) in [
            ("response_stream_disconnected", "", "stream disconnected", false),
            ("unauthorized", "", "", true),
            ("other", straddle.as_str(), "model is not supported", true),
        ] {
            for bloat in [0, 700_000] {
                for padding in [0, CHUNK - 1, CHUNK, 100_000] {
                    let records = [
                        r#"{"timestamp":"2026-07-31T20:01:02Z","type":"event_msg","payload":{"type":"task_started","turn_id":"latest"}}"#.to_string(),
                        error_record(&format!("{lead}{phrase}{}", "x".repeat(bloat)), info),
                        "p".repeat(padding),
                    ];
                    std::fs::write(&rollout, records.join("\n") + "\n").unwrap();
                    let got = latest_turn_observations(&rollout, cas_mux::SupervisorCli::Codex);
                    assert_eq!(
                        got.completion.map(|end| end.at),
                        terminal.then(|| ts("2026-07-31T20:08:00Z")),
                        "error {info} {phrase:?} bloat {bloat} padding {padding}"
                    );
                }
            }
        }
    }
}
