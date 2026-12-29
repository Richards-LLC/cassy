use super::super::test_support::{ts, write_lines};
use super::*;
use std::io::Write;

/// Rows in the shape Cassy's plugin wrote on OpenCode 2.6.7, where a whole turn
/// can fall in one millisecond.
#[test]
fn opencode_observes_a_message_a_running_tool_and_the_turn_end() {
    use crate::transcript_evidence::transcript_has_in_flight_tool_call;
    let cli = cas_mux::SupervisorCli::OpenCode;
    let temp = tempfile::tempdir().unwrap();
    let transcript = temp.path().join("s.jsonl");
    let mut lines = vec![
        r#"{"timestamp":"2026-12-23T02:34:15.207Z","type":"turn_started"}"#,
        r#"{"timestamp":"2026-12-23T02:34:15.210Z","type":"prompt","id":"msg_1","text":"act"}"#,
        r#"{"timestamp":"2026-12-23T02:34:15.308Z","type":"turn_ended","outcome":"succeeded","text":"old"}"#,
        r#"{"timestamp":"2026-12-23T02:34:19.654Z","type":"turn_started"}"#,
        r#"{"timestamp":"2026-12-23T02:34:19.655Z","type":"prompt","id":"msg_2","text":"Message from cas: [cas #7 agent-authored 0s first]\nact "}"#,
        r#"{"timestamp":"2026-12-23T02:34:19.688Z","type":"tool_started","id":"call_1","name":"shell"}"#,
    ];
    write_lines(&transcript, &lines);
    let latest = latest_turn_observations(&transcript, cli);
    assert_eq!(latest.wake.unwrap().at, ts("2026-12-23T02:34:19.654Z"));
    assert!(latest.completion.is_none());
    assert!(transcript_has_in_flight_tool_call(&transcript, cli));
    let queued = |id| observations_for_queued_message(&transcript, cli, ts("2026-12-23T02:34:00Z"), id, "act");
    assert_eq!(queued(7).wake.unwrap().at, ts("2026-12-23T02:34:19.655Z"));
    assert_eq!(queued(7).reaction.unwrap().at, ts("2026-12-23T02:34:19.688Z"));
    assert!(queued(8).wake.is_none());
    lines.push(r#"{"timestamp":"2026-12-23T02:34:20.000Z","type":"prompt","id":"msg_3","text":"[cas #8 pending] (no receipt)\n[cas #9 agent-authored 0s first]\nact"}"#);
    write_lines(&transcript, &lines);
    assert!(queued(8).wake.is_none(), "a mention must not borrow the next message's body");

    lines.push(r#"{"timestamp":"2026-12-23T02:34:32.858Z","type":"turn_ended","outcome":"interrupted","text":""}"#);
    write_lines(&transcript, &lines);
    assert_eq!(latest_turn_observations(&transcript, cli).completion.unwrap().at, ts("2026-12-23T02:34:32.858Z"));
    assert!(!transcript_has_in_flight_tool_call(&transcript, cli));
    let delivered = observations_after_delivery(&transcript, cli, ts("2026-12-23T02:34:16Z"), "act");
    assert!(delivered.wake.is_none(), "a framed message is matched by its id");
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
        include_str!("../../../../cas-cli/tests/fixtures/worker-liveness/agy-parallel-calls.jsonl");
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
        include_str!("../../../../cas-cli/tests/fixtures/worker-liveness/agy-background-task.jsonl");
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
