use super::super::test_support::{ts, write_lines};
use super::*;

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
