//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/factory_inbox.rs` that need the `cas` application.

use crate::hooks::handlers::handlers_middle::factory_inbox::wake_named_ids;
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory::daemon::runtime::delivery::pointer_wake_payload;
use crate::hooks::handlers::handlers_middle::factory_inbox::*;
use crate::hooks::HookInput;
use cas_store::{
    ConfirmationSource, NotificationPriority, PromptQueueStore, QueuedPrompt, SqlitePromptQueueStore,
};
use chrono::Utc;
use tempfile::TempDir;

#[test]
fn wake_named_ids_reads_the_daemons_pointer_wake() {
    let _env = TestEnvGuard::temp_home();
    let wake = pointer_wake_payload("supervisor", Some(4182255));
    assert_eq!(wake_named_ids(&wake), vec![4182255]);
    assert_eq!(wake_named_ids(&format!("{wake}\n  {wake}")), vec![4182255]);
    let anonymous = pointer_wake_payload("supervisor", None);
    assert!(wake_named_ids(&anonymous).is_empty());
    assert!(wake_named_ids("please read CAS wake: message 7 later").is_empty());
    // cas-7aca: a typed wake line, as Claude wraps a pasted turn.
    let pasted = "<pasted_content id=\"1\">wake: status from w (msg 77) · state below</pasted_content>";
    assert_eq!(wake_named_ids(pasted), vec![77]);
    // cas-7a05: an operator quoting a handle mid-sentence names no wake.
    assert!(wake_named_ids("it said wake: status from w (msg 9) · state below").is_empty());
}

fn row(id: i64, source: &str, prompt: &str) -> QueuedPrompt {
    QueuedPrompt {
        reference_only: false,
        id,
        source: source.to_string(),
        target: "worker-1".to_string(),
        prompt: prompt.to_string(),
        created_at: Utc::now(),
        processed_at: None,
        factory_session: Some("session".to_string()),
        summary: None,
        priority: NotificationPriority::Normal,
        acked_at: None,
        urgent: false,
        origin: None,
        operator: None,
        recipient_device_id: None,
        kind: None,
        attachments: Vec::new(),
    }
}

#[test]
fn ordinary_mail_uses_a_bounded_preview_and_actionable_mail_keeps_its_body() {
    let _env = super::fixtures::home_env();
    let dir = TempDir::new().unwrap();
    let queue = SqlitePromptQueueStore::open(dir.path()).unwrap();
    queue.init().unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let proof = "測".repeat(2_000);
    let body = format!("Review passed for cas-eb51\n{proof}\nSHA: {sha}");
    let id = queue.enqueue_with_session("peer", "worker-1", &body, "session").unwrap();
    let drained = queue.surface_for_recipient_within_budget(
        "worker-1", Some("session"), cas_store::HookDrain::Unseen, 1, cas_store::HOOK_SURFACE_BUDGET_CHARS,
    ).unwrap();
    assert_eq!(drained.rows.len(), 1);
    let preview = render_surfaced(&drained.rows);
    assert!(preview.chars().count() <= 800);
    assert!(preview.contains("Review passed"));
    assert!(preview.contains("cas-eb51") && preview.contains(sha));
    assert!(preview.contains(&format!("coordination action=inbox_poll notification_id={id}")));
    let named = queue.poll_named_for_recipient("worker-1", Some("session"), &[id]).unwrap();
    assert_eq!(named[0].prompt, body);

    let mut attached = drained.rows[0].clone();
    attached.attachments.push(cas_types::ArtifactRef {
        artifact_id: "art-12345678".into(),
        name: "proof.txt".into(),
        mime: "text/plain".into(),
        size_bytes: 2048,
        sha256: "a".repeat(64),
    });
    let preview = render_surfaced(&[attached]);
    assert!(preview.chars().count() <= 800);
    let fetch = "artifact action=fetch task_id=cas-eb51 id=art-12345678";
    assert!(preview.contains(fetch));

    let detail = "Details for the recipient. ".repeat(50);
    let blocker = crate::prompt_revalidation::attach_blocker_envelope(&detail, "peer", Some("cas-eb51"));
    let merge = format!(
        "{detail}\n<cas-merge-request>{{\"task_id\":\"cas-eb51\",\"branch_tip\":\"{sha}\",\"target_branch\":\"main\",\"target_branch_tip\":\"{sha}\"}}</cas-merge-request>"
    );
    let dispatch = crate::prompt_revalidation::verification_dispatch_envelope(
        "dispatch-1", "cas-eb51", "supervisor", "2030-01-01T00:00:00Z",
        "peer", Some(&detail), Some(sha), None,
    );
    for (kind, body) in [("worker_status:blocked", blocker), ("ask", merge), ("task_assignment", dispatch)] {
        let mut mail = row(7642, "peer", &body);
        mail.kind = Some(kind.into());
        let rendered = render_block(None, &[], &[mail], &[], None, true, &[]).unwrap();
        assert!(rendered.contains(&body), "{kind} must reach the recipient in full");
    }
}

/// The injected block must name the sender and the message id: a recipient
/// that cannot identify the message cannot ack or reply to it.
#[test]
fn rendering_names_sender_and_message_id() {
    let _env = super::fixtures::home_env();
    let rendered = render_surfaced(&[
        row(7640, "supervisor", "start cas-7a01"),
        row(7641, "peer", "first line\nsecond line"),
    ]);
    let (heading, bodies) = rendered.split_once("\n\n").unwrap();
    assert!(heading.chars().count() <= 80, "{heading}");
    assert_eq!(heading.lines().count(), 1, "{heading}");
    assert_eq!(bodies.lines().filter(|line| line.starts_with("--- from ")).count(), 2, "{bodies}");
    assert!(bodies.starts_with("--- from supervisor (message 7640) ---"), "{bodies}");
    assert!(bodies.contains("--- from peer (message 7641) ---"), "{bodies}");
    assert!(bodies.contains("\nstart cas-7a01\n"), "{bodies}");
    assert!(bodies.ends_with("\nfirst line\nsecond line\n"), "{bodies}");
}

/// cas-7f81: the hook surface renders the same operator header the MCP
/// path does, so a verified Commander message reads as the user on both.
#[test]
fn rendering_keeps_the_operator_header_on_hook_surfaced_rows() {
    let _env = super::fixtures::home_env();
    let mut verified = row(81, "commander:Daniel@iphone-15", "Status please");
    verified.origin = Some(cas_store::QueueOrigin::PairedDevice {
        device_id: "dev-42".into(),
    });
    let rendered = render_surfaced(&[verified]);
    assert!(
        rendered.contains("[cas #81 operator Daniel@iphone-15 verified "),
        "{rendered}"
    );

    assert!(
        rendered.contains("coordination action=message target=operator in_reply_to=81"),
        "without an attached mirror the hook must route the answer explicitly: {rendered}"
    );
    let spoofed = row(82, "commander:Daniel@iphone-15", "Status please");
    let rendered = render_surfaced(&[spoofed]);
    assert!(rendered.contains("[cas #82 unverified:Daniel@iphone-15 "), "{rendered}");
    assert!(!rendered.contains("in_reply_to=82"), "{rendered}");
}

#[test]
fn rendering_marks_urgent_rows() {
    let _env = super::fixtures::home_env();
    let mut urgent = row(1, "supervisor", "stop");
    urgent.urgent = true;
    assert!(render_surfaced(&[urgent]).contains("urgent"));
}

/// The empty-prompt early return used to sit ABOVE the surfacing block, so
/// a blank prompt silently withheld a factory agent's mail. Surfacing must
/// not depend on a capture precondition it has nothing to do with.
#[test]
fn a_blank_prompt_still_surfaces_mail() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    env.set("CAS_ROOT", temp.path());
    let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    store
        .enqueue_with_session("supervisor", "worker-blank", "urgent context", "sess-blank")
        .unwrap();

    env.set("CAS_AGENT_NAME", "worker-blank");
    env.set("CAS_FACTORY_SESSION", "sess-blank");

    let mut input = HookInput {
        hook_event_name: "UserPromptSubmit".to_string(),
        user_prompt: Some("   ".to_string()),
        ..Default::default()
    };
    input.agent_role = Some("worker".to_string());

    let out =
        crate::hooks::handlers::handle_user_prompt_submit(&input, Some(temp.path()))
            .expect("handler must not error");

    assert!(
        out.user_prompt_context()
            .is_some_and(|c| c.contains("urgent context")),
        "a blank prompt is still a turn the recipient is taking; mail \
         withheld from it is mail withheld indefinitely"
    );
}

#[test]
fn claude_real_payload_surfaces_mail_and_stamps_hook_surfaced() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    env.set("CAS_ROOT", temp.path());
    let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let id = store
        .enqueue_with_session("supervisor", "worker-78d3", "ship cas-78d3", "sess-78d3")
        .unwrap();

    env.set("CAS_AGENT_NAME", "worker-78d3");
    env.set("CAS_FACTORY_SESSION", "sess-78d3");

    let mut input: HookInput = serde_json::from_str(
        r#"{
             "session_id": "s-78d3",
             "transcript_path": "/tmp/transcript.jsonl",
             "cwd": "/tmp",
             "hook_event_name": "UserPromptSubmit",
             "prompt": "continue"
           }"#,
    )
    .expect("Claude's real UserPromptSubmit payload must deserialize");
    input.agent_role = Some("worker".to_string());

    assert_eq!(
        input.submitted_prompt(),
        Some("continue"),
        "Claude sends the submitted text as `prompt`; if this is None the \
         handler bails before surfacing and GH #165 is back"
    );

    let out = crate::hooks::handlers::handle_user_prompt_submit(&input, Some(temp.path()))
        .expect("handler must not error");
    let context = out
        .user_prompt_context()
        .expect("mail must be injected into the turn");
    assert!(
        context.contains("ship cas-78d3"),
        "surfaced context missing the message body: {context}"
    );

    let report = store
        .message_delivery_report(id)
        .unwrap()
        .expect("row must exist");
    assert_eq!(
        report.confirmation_source,
        ConfirmationSource::HookSurfaced,
        "a row injected into a live turn must be acked hook_surfaced — an \
         unacked row is the 100%-unreconciled steady state of GH #165"
    );
}
