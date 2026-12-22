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
use std::ops::ControlFlow;
use std::path::Path;

pub use crate::tools::service::observe::harness_observation::*;

/// Observe the latest concrete turn records for `worker_status`.
pub fn latest_turn_observations(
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

fn for_each_turn_jsonl(path: &Path, latest: bool, visit: impl FnMut(&Value)) {
    if latest {
        super::worker_liveness::tail_records(path, visit);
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
mod tests {
    use super::*;
    use crate::tools::service::observe::test_support::{ts, write_lines};
    use std::io::Write;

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
