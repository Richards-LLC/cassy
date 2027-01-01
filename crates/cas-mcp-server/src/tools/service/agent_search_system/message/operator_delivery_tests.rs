use super::{COMMANDER_REPLY_CONTRACT_POINTER, operator_turn_waiting_for_commander};
use crate::tools::service::imports::*;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole};

#[test]
fn commander_expiry_verdict_follows_late_device_evidence() {
    use cas_store::{PendingReason, PromptQueueStore, SqlitePromptQueueStore};

    let temp = tempfile::tempdir().unwrap();
    let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let id = store.enqueue_with_session("supervisor", "operator", "reply", "session").unwrap();
    store.stamp_recipient_device(id, "phone").unwrap();
    store.record_pending_reason(id, PendingReason::OperatorDeliveryExpired, None).unwrap();
    let verdict = || {
        let report = store.message_delivery_report(id).unwrap().unwrap();
        super::recipient_verdict(&report, report.enqueued_at, 1800)
    };
    let missing = verdict();
    store.record_operator_reply_persisted(id, "session", "desktop").unwrap();
    let other = verdict();
    assert_ne!(other, missing);
    assert!(!other.contains("NOT RECEIVED") && !other.contains("desktop"), "{other}");
    store.record_operator_reply_persisted(id, "session", "phone").unwrap();
    assert!(!verdict().contains("RECEIVED"));
}

#[test]
fn verified_commander_rows_request_one_reply_on_the_attached_route() {
    let mut row = cas_store::QueuedPrompt {
        reference_only: false,
        id: 3139,
        source: "commander:Daniel@Soundwave".into(),
        target: "supervisor".into(),
        prompt: "What is status?".into(),
        created_at: chrono::Utc::now(),
        processed_at: None,
        factory_session: Some("factory-1".into()),
        summary: Some("status".into()),
        priority: cas_store::NotificationPriority::Normal,
        acked_at: None,
        urgent: false,
        origin: Some(cas_store::QueueOrigin::PairedDevice {
            device_id: "device-1".into(),
        }),
        operator: None,
        recipient_device_id: None,
        kind: None,
        attachments: Vec::new(),
    };
    let env = TestEnvGuard::temp_home();
    let root = env.home().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let state = cas_pty::agy_state_dir().unwrap();
    let logs = state.join("brain/conv-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let transcript = logs.join("transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();
    cas_pty::record_agy_conversation_in(&state, "agy-owner", "conv-1").unwrap();
    let frame = |row: &cas_store::QueuedPrompt| {
        let text = super::commander_reply_framing(Some(&root), row).unwrap();
        // Both routes carry the pair Commander draws as one comparison
        // (rendered by hub-web/src/markdown-renderer.test.ts).
        assert!(text.contains("\n![Before](/absolute/before.png)\n![After](/absolute/after.png)\n"), "{text}");
        assert!(text.contains("\n![What it shows](/absolute/image.png)\n"), "{text}");
        assert!(text.contains("Never use `<repo>/.cas/artifacts/`"), "{text}");
        text
    };
    let explicit = |row: &cas_store::QueuedPrompt| {
        let text = frame(row);
        assert!(text.contains("coordination action=message target=operator in_reply_to=3139"), "{text}");
        assert!(!text.contains("mirror to Commander"), "{text}");
    };
    explicit(&row);
    let mut mirror = crate::factory_daemon_health::CommanderMirror::default();
    mirror.publish(&root, "factory-1", Some(crate::factory_daemon_health::MirrorAttachment {
        name: "owner".into(),
        transcript: transcript.canonicalize().unwrap(),
        agy_session: Some("agy-owner".into()),
    })).unwrap();
    let framing = frame(&row);
    assert!(framing.contains("Reply once in this pane"), "{framing}");
    assert!(framing.contains(COMMANDER_REPLY_CONTRACT_POINTER), "{framing}");
    assert!(
        !framing.contains("coordination action=message target=operator"),
        "mirrored questions must not request a second send: {framing}"
    );
    row.target = "other".into();
    explicit(&row);
    row.target = "owner".into();
    std::fs::write(root.join("config.toml"), "[factory]\ncommander_mirror_enabled = false\nartifacts_root = \"/srv/evidence\"\n").unwrap();
    explicit(&row);
    let directory = crate::config::project_factory_artifacts_root(&root, std::path::Path::new("/srv/evidence"));
    assert!(frame(&row).contains(&format!("copy others into `{}/`", directory.display())));
    std::fs::remove_file(root.join("config.toml")).unwrap();
    cas_pty::record_agy_conversation_in(&state, "agy-owner", "conv-2").unwrap();
    explicit(&row);
    cas_pty::record_agy_conversation_in(&state, "agy-owner", "conv-1").unwrap();
    assert!(frame(&row).contains("Reply once in this pane"));
    std::fs::remove_file(transcript).unwrap();
    explicit(&row);
    row.origin = None;
    assert_eq!(super::commander_reply_framing(Some(&root), &row), None);
}

/// Stale or unknown presence must not assert a held transport state.
#[test]
fn operator_held_receipt_needs_a_known_disconnected_state() {
    use crate::factory_daemon_health::{LOOP_WEDGED_SECS, STATUS_STALE_SECS};
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let store = cas_store::SqlitePromptQueueStore::open(&cas_root).expect("prompt queue");
    cas_store::PromptQueueStore::init(&store).expect("init prompt queue");
    let session = "factory-refusal";
    let written = chrono::Utc::now();
    let write = |cas_root: &std::path::Path, last_pass_at: chrono::DateTime<chrono::Utc>| {
        let mut status: crate::factory_daemon_health::DaemonLoopStatus =
            serde_json::from_value(serde_json::json!({
                "pid": 1,
                "session": session,
                "written_at": written,
                "last_pass_at": last_pass_at,
                "phase": "idle",
                "passes": 1,
                "pending_spawns": 0,
            }))
            .expect("loop status");
        status.commander_clients = Some(0);
        crate::factory_daemon_health::write_status(cas_root, &status).expect("write loop.json");
    };
    let check = |now| operator_turn_waiting_for_commander(&cas_root, session, now);

    write(&cas_root, written);
    assert!(check(written), "fresh, live, no device, no feed: held");
    let stale = written + chrono::Duration::seconds(STATUS_STALE_SECS + 1);
    assert!(!check(stale), "stale loop.json is unknown");

    write(&cas_root, written - chrono::Duration::seconds(LOOP_WEDGED_SECS + 1));
    assert!(!check(written), "a wedged loop's client count is unknown");

    write(&cas_root, written);
    store
        .bind_operator_feed(&cas_store::OperatorFeedBinding {
            account_id: "acct-1".into(),
            machine_id: "mch-1".into(),
            hub_id: "hub-1".into(),
            project_id: "proj-1".into(),
            bound_at: "2026-10-15T19:00:00Z".into(),
        })
        .expect("bind feed");
    assert!(!check(written), "a cloud-bound project always queues");

    let bad_root = temp.path().join("unreadable").join(".cas");
    std::fs::create_dir_all(&bad_root).expect("second Cassy root");
    std::fs::write(bad_root.join("cas.db"), b"not a sqlite database").expect("corrupt db");
    write(&bad_root, written);
    assert!(
        !operator_turn_waiting_for_commander(&bad_root, session, written),
        "an unreadable binding is unknown, not absent"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn non_supervisor_cannot_send_operator_turns() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_FACTORY_SESSION", None),
        ("CAS_SUPERVISOR_NAME", None),
    ]);
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker".to_string());
    worker.role = AgentRole::Worker;
    agents.register(&worker).expect("register worker");

    let core = crate::server::CasCore::with_daemon(cas_root, None, None);
    core.set_agent_id_for_testing(worker.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "kind": "blocker",
        "summary": "not allowed",
        "message": "This must not be routed.",
    }))
    .expect("operator request");
    let error = service
        .message_send(request)
        .await
        .expect_err("worker operator turn must be rejected");
}
