//! Hook tests from `crates/cas-hooks/src/turn_context.rs` that need the `cas` application.

use crate::hooks::HookInput;
use crate::hooks::turn_context::*;
use std::fs;
use std::path::Path;

fn teams_env() -> crate::test_env_guard::TestEnvGuard {
    super::fixtures::home_env_with(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_AGENT_NAME", Some("worker-7bfa")),
        ("CAS_FACTORY_SESSION", Some("sess-7bfa")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ])
}

fn teams_input(transcript: &Path, agent_id: &str) -> HookInput {
    HookInput {
        session_id: "s-7bfa".into(),
        transcript_path: Some(transcript.to_string_lossy().into_owned()),
        hook_event_name: "PostToolUse".into(),
        tool_name: Some("Bash".into()),
        agent_id: Some(agent_id.into()),
        agent_type: Some("general-purpose".into()),
        ..Default::default()
    }
}

fn turn_line(uuid: &str, at: chrono::DateTime<chrono::Utc>, prompt: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "sessionId": "s-7bfa",
            "timestamp": at.to_rfc3339(),
            "message": {"content": prompt},
        })
    )
}

/// Communication contract v2, P1.2/P2.3 (cas-7bfa, GH #1209): a Claude
/// Agent Teams member's hooks carry its own `agent_id` (`<name>@<team>`).
/// A row the daemon claimed mid-turn, while the wake gate deferred it,
/// surfaces at the member's next tool boundary. A real subagent (hex
/// agent_id) still does not drain the parent's inbox.
#[test]
fn ct2_p1_teams_member_gated_row_surfaces_at_tool_boundary() {
    let _env = teams_env();
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    fs::write(
        &transcript,
        turn_line("t1", chrono::Utc::now() - chrono::Duration::seconds(60), "work on cas-x"),
    )
    .unwrap();
    let queue = crate::store::open_prompt_queue_store(dir.path()).unwrap();
    let id = queue
        .enqueue_with_session("supervisor", "worker-7bfa", "P0: rebase now", "sess-7bfa")
        .unwrap();
    assert!(queue.claim_recipient_transport(id, "worker-7bfa").unwrap());
    queue.record_deferred_inbox(id, 0).unwrap();
    queue
        .record_pending_reason(
            id,
            cas_store::PendingReason::GatedNotReady,
            Some("pane has not been silent long enough"),
        )
        .unwrap();

    assert!(
        fallback_context(dir.path(), &teams_input(&transcript, "a24c4ba99866d62e3")).is_none(),
        "a subagent never drains its parent's inbox"
    );
    assert!(
        fallback_context(dir.path(), &teams_input(&transcript, "worker-7bfa@other-team"))
            .is_none(),
        "a same-named member of another team is not this session"
    );
    assert_eq!(
        queue.message_delivery_report(id).unwrap().unwrap().recipient_receipt,
        Some(cas_store::SurfacingSource::TransportClaimed),
        "neither foreign identity touched the pending row"
    );
    let mail = fallback_context(dir.path(), &teams_input(&transcript, "worker-7bfa@sess-7bfa"))
        .expect("the Teams member's own tool boundary surfaces its mail");
    assert!(mail.contains("P0: rebase now"), "{mail}");
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.recipient_receipt, Some(cas_store::SurfacingSource::HookSurfaced));
    assert_eq!(report.stage, cas_store::DeliveryStage::Confirmed, "hook surfacing acks the row");

    // The main thread may also arrive with only its --agent-type.
    let second = queue
        .enqueue_with_session("supervisor", "worker-7bfa", "P1: and re-run", "sess-7bfa")
        .unwrap();
    assert!(queue.claim_recipient_transport(second, "worker-7bfa").unwrap());
    queue.record_deferred_inbox(second, 0).unwrap();
    let mut type_only = teams_input(&transcript, "unused");
    type_only.agent_id = None;
    let mail = fallback_context(dir.path(), &type_only)
        .expect("agent_type alone is the main thread, not a child");
    assert!(mail.contains("P1: and re-run"), "{mail}");
}

/// cas-7bfa review: the supervisor's own Teams identity is
/// `supervisor@<session>`. It owns its inbox under both aliases, while a
/// hex subagent of the supervisor stays a child.
#[test]
fn ct2_p1_teams_supervisor_owns_inbox_but_its_subagent_does_not() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    env.set("CAS_AGENT_NAME", "lead-sup");
    env.set("CAS_FACTORY_SESSION", "sess-7bfa");
    env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("session.jsonl");
    fs::write(
        &transcript,
        turn_line("t3", chrono::Utc::now() - chrono::Duration::seconds(60), "review cas-x"),
    )
    .unwrap();
    let queue = crate::store::open_prompt_queue_store(dir.path()).unwrap();
    // cas-ca02: two status messages arrive at one busy supervisor tool
    // boundary. Both fit an empty block; only one fits this block.
    let bodies = [
        format!("Candidate already prepared: {}", "a".repeat(3_000)),
        format!("Final green tip ready for candidate; Cargo released: {}", "b".repeat(3_000)),
    ];
    let ids: Vec<_> = bodies.iter().map(|body| {
        let payload = crate::prompt_revalidation::attach_worker_action_envelope(body, crate::prompt_revalidation::WorkerActionKind::Status, "worker-7bfa", None);
        let id = queue.enqueue_with_session("worker-7bfa", "supervisor", &payload, "sess-7bfa").unwrap();
        assert!(queue.claim_recipient_transport(id, "supervisor").unwrap());
        queue.record_deferred_inbox(id, 0).unwrap();
        id
    }).collect();

    assert!(
        fallback_context(dir.path(), &teams_input(&transcript, "b81f0c2e9d4a7735e")).is_none(),
        "the supervisor's subagent never drains the supervisor's inbox"
    );
    assert_eq!(
        queue.message_delivery_report(ids[0]).unwrap().unwrap().recipient_receipt,
        Some(cas_store::SurfacingSource::TransportClaimed)
    );
    let hook = teams_input(&transcript, "supervisor@sess-7bfa");
    let mail = fallback_context(dir.path(), &hook)
        .expect("supervisor@<session> is the supervisor itself");
    assert!(mail.contains(&format!("(msg {})", ids[0])), "{mail}");
    assert!(!mail.contains(&bodies[0]));
    assert!(!mail.contains(&bodies[1]), "second row exceeds this block's body budget");
    assert_eq!(
        queue.message_delivery_report(ids[1]).unwrap().unwrap().recipient_receipt,
        Some(cas_store::SurfacingSource::TransportClaimed),
        "an overflow row is not rendered or confirmed"
    );
    let next = fallback_context(dir.path(), &hook)
        .expect("the busy supervisor's next tool boundary must retry overflow without new mail");
    assert!(next.contains(&format!("(msg {})", ids[1])), "{next}");
    assert!(!next.contains(&bodies[1]));
    assert!(!next.contains(&bodies[0]), "a rendered row is never repeated");
    assert_eq!(
        queue.message_delivery_report(ids[1]).unwrap().unwrap().recipient_receipt,
        Some(cas_store::SurfacingSource::HookSurfaced)
    );
    assert!(fallback_context(dir.path(), &hook).is_none(), "both rows were rendered once");
}
