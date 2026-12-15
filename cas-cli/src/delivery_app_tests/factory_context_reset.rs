//! `factory_context_reset` through the `cas` application: the transcript
//! tail comes from the host's bounded JSONL reader.

use crate::factory_context_reset::*;

#[test]
fn prompt_overflow_failure_is_detected_from_bounded_transcript_tail() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let tmp = tempfile::TempDir::new().unwrap();
    let transcript = tmp.path().join("failed-session.jsonl");
    std::fs::write(
        &transcript,
        format!("{{\"idleReason\":\"failed\",\"failureReason\":\"Prompt is too long\"}}\n"),
    )
    .unwrap();
    assert!(transcript_has_prompt_overflow_failure(&transcript));
    assert_eq!(
        prompt_overflow_failure_evidence(&[tmp.path().to_path_buf()]),
        Some(transcript)
    );
}

#[test]
fn ordinary_prompt_text_does_not_trigger_overflow_guard() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let tmp = tempfile::TempDir::new().unwrap();
    let transcript = tmp.path().join("healthy-session.jsonl");
    std::fs::write(&transcript, "{\"message\":\"Prompt is too long\"}\n").unwrap();
    assert!(!transcript_has_prompt_overflow_failure(&transcript));
}
