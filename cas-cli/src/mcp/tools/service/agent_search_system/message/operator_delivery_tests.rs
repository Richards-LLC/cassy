use super::{COMMANDER_REPLY_CONTRACT_POINTER, operator_turn_waiting_for_commander, response_text};
use crate::mcp::tools::service::imports::*;
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole};

#[test]
fn verified_commander_rows_request_one_mirrored_pane_reply() {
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
    let framing = super::commander_reply_framing(&row).expect("verified reply guidance");
    assert!(framing.contains("Reply once in this pane"), "{framing}");
    assert!(framing.contains(COMMANDER_REPLY_CONTRACT_POINTER), "{framing}");
    assert!(
        !framing.contains("coordination action=message target=operator"),
        "mirrored questions must not request a second send: {framing}"
    );
    row.origin = None;
    assert_eq!(super::commander_reply_framing(&row), None);
}

#[tokio::test(flavor = "current_thread")]
async fn commander_label_routes_to_latest_verified_operator_row() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-commander-alias".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let commander = queue
        .enqueue_operator_message(
            "commander:Daniel@Soundwave",
            "supervisor",
            "What is status?",
            Some("factory-commander-alias"),
            Some("status"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            None,
            &cas_store::OperatorStamp {
                operator: "Daniel".into(),
                device_id: "device-1".into(),
                device_label: "Soundwave".into(),
                scopes: vec!["message:send".into()],
                verified: true,
            },
        )
        .expect("queue Commander message")
        .id();

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "commander:Daniel@Soundwave",
        "summary": "status response",
        "message": "Three workers are running; nothing is awaiting merge.",
    }))
    .expect("commander alias request");
    let response = response_text(
        service
            .message_send(request)
            .await
            .expect("commander alias queues successfully"),
    );
    assert!(response.contains(&format!("Answered notification_id: {commander}")), "{response}");
    assert!(response.contains("Device: device-1"), "{response}");
    let rows = queue
        .peek_operator_replies("factory-commander-alias", 10)
        .expect("read operator replies");
    let reply = rows.first().expect("operator reply row");
    assert_eq!(reply.recipient_device_id.as_deref(), Some("device-1"));
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(commander));
    assert_eq!(payload.kind, crate::ui::factory::OperatorTurnKind::Answer);

    let known_selector = "Daniel@Soundwave";
    let unknown_selector = "unknown-device";
    for (selector, in_reply_to, sessionless, rejected_argument) in [
        (
            known_selector,
            Some(commander + 1),
            false,
            format!("notification_id={commander}"),
        ),
        (unknown_selector, None, false, format!("'{unknown_selector}'")),
        (known_selector, None, true, format!("'commander:{known_selector}'")),
    ] {
        let caller = if sessionless {
            let mut sessionless_supervisor = supervisor.clone();
            sessionless_supervisor.id = "sessionless-supervisor-id".into();
            sessionless_supervisor.name = "sessionless-supervisor".into();
            sessionless_supervisor.factory_session = None;
            agents.register(&sessionless_supervisor).expect("register sessionless sender");
            sessionless_supervisor.id
        } else {
            supervisor.id.clone()
        };
        let error_core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
        error_core.set_agent_id_for_testing(caller);
        #[cfg(feature = "mcp-proxy")]
        let error_service = CasService::new(error_core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let error_service = CasService::new(error_core);
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": format!("commander:{selector}"),
            "in_reply_to": in_reply_to, "summary": "refused alias", "message": "Status response.",
        })).unwrap();
        let error = error_service.message_send(request).await.expect_err("invalid alias reply must be refused");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{selector}: {error:?}");
        assert!(error.message.contains(&rejected_argument), "{selector}: {error:?}");

        assert!(error.message.contains(COMMANDER_REPLY_CONTRACT_POINTER), "{selector}: {error:?}");
    }
    assert_eq!(queue.peek_operator_replies("factory-commander-alias", 10).unwrap().len(), 1,
        "error guidance must not queue another answer");
}

#[tokio::test(flavor = "current_thread")]
async fn supervisor_operator_reply_is_held_until_reattach_and_keeps_one_thread_row() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-operator".to_string());
    agents.register(&supervisor).expect("register supervisor");

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let commander = queue
        .enqueue_urgent_with_outcome(
            "commander:Daniel@phone-7",
            "supervisor",
            "Please confirm the deployment.",
            Some("factory-operator"),
            Some("deployment status"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::PairedDevice {
                device_id: "phone-7".to_string(),
            }),
        )
        .expect("queue Commander message")
        .id();

    let now = chrono::Utc::now();
    let mut status: crate::factory_daemon_health::DaemonLoopStatus =
        serde_json::from_value(serde_json::json!({
            "pid": 1,
            "session": "factory-operator",
            "written_at": now,
            "last_pass_at": now,
            "phase": "idle",
            "passes": 1,
            "pending_spawns": 0,
            "commander_clients": 0,
        }))
        .expect("detached Commander status");
    crate::factory_daemon_health::write_status(&cas_root, &status).unwrap();

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    // cas-2f55: a secret saved to delete after use, bound to this
    // Commander message, is removed by the supervisor's reply to it.
    let secret = temp.path().join("DEPLOY_KEY");
    std::fs::write(&secret, "dk-value").unwrap();
    let after_use = crate::hub::secret_auto_delete::AutoDelete::AfterUse;
    crate::hub::secret_auto_delete::schedule(&cas_root, "DEPLOY_KEY", &secret, "factory-operator", commander - 1, after_use).unwrap();
    crate::hub::secret_auto_delete::bind_reply(&cas_root, commander - 1, commander).unwrap();
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "in_reply_to": commander,
        "summary": "deployment confirmed",
        "message": "The deployment is confirmed and healthy.",
    }))
    .expect("operator reply request");

    let response = response_text(
        service
            .message_send(request)
            .await
            .expect("supervisor reply queues successfully"),
    );
    assert!(response.contains("held for delivery to phone-7"), "{response}");
    assert!(response.contains("Secret deleted after use: DEPLOY_KEY"), "{response}");
    assert!(!secret.exists(), "the reply confirmed use");
    let receipts = std::fs::read_to_string(cas_root.join("secret-receipts.jsonl")).unwrap();
    assert!(receipts.contains("\"trigger\":\"after_use\"") && !receipts.contains("dk-value"), "{receipts}");

    let rows = queue
        .peek_operator_replies("factory-operator", 10)
        .expect("read queued operator replies");
    let reply = rows.first().expect("operator reply row");
    assert_eq!(reply.source, "supervisor");
    assert_eq!(reply.factory_session.as_deref(), Some("factory-operator"));
    assert_eq!(reply.recipient_device_id.as_deref(), Some("phone-7"));
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(commander));
    assert_eq!(payload.device_id, "phone-7");

    assert_eq!(payload.schema_version, 2);
    assert_eq!(payload.kind, crate::ui::factory::OperatorTurnKind::Answer);
    assert!(payload.attachments.is_empty());
    assert_eq!(payload.reply_to_session, None, "same-session answer quotes nothing");
    let local = cas_store::SqlitePromptQueueStore::open(&cas_root).unwrap();
    let event = local.operator_delivery_event(reply.id).unwrap().unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&event.payload_snapshot).unwrap();
    assert_eq!(snapshot["prompt"], reply.prompt);
    assert_eq!(snapshot["recipient_device_id"], "phone-7");
    assert_eq!(snapshot["kind"], "answer");
    assert_eq!(snapshot["acknowledge_prompt_id"], commander);
    assert_eq!(event.audience_state, "unenrolled");
    assert!(queue.queued_prompt(commander).unwrap().unwrap().acked_at.is_some());

    // A restarted daemon reopens the same durable thread when the phone
    // attaches. Its application receipt closes the live delivery lane;
    // later history replays keep the same one notification identity.
    status.commander_clients = Some(1);
    crate::factory_daemon_health::write_status(&cas_root, &status).unwrap();
    let reattached = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    assert_eq!(reattached.peek_operator_replies("factory-operator", 10).unwrap().len(), 1);
    for _ in 0..2 {
        reattached.record_operator_reply_persisted(reply.id, "factory-operator", "phone-7").unwrap();
        assert!(reattached.peek_operator_replies("factory-operator", 10).unwrap().is_empty());
        let history = reattached.conversation_history("factory-operator", "phone-7", None, 10).unwrap();
        assert_eq!(history.iter().filter(|row| row.id == reply.id).count(), 1);
    }
}

/// cas-e829: an answer belongs to the session it is sent from. A row from
/// an earlier, ended session is only referenced; nothing queues to it.
#[tokio::test(flavor = "current_thread")]
async fn supervisor_answer_to_an_earlier_session_stays_in_its_own_session() {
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
    let mut ended = Agent::new("old-supervisor-id".to_string(), "wise-lion-31".to_string());
    ended.role = AgentRole::Supervisor;
    ended.status = cas_types::AgentStatus::Shutdown;
    ended.factory_session = Some("acct-wise-lion-31".to_string());
    agents.register(&ended).expect("register ended supervisor");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "rapid-gazelle-52".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("acct-rapid-gazelle-52".to_string());
    agents.register(&supervisor).expect("register supervisor");

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let earlier = queue
        .enqueue_urgent_with_outcome(
            "commander:Daniel@phone-7",
            "supervisor",
            "Did the import finish?",
            Some("acct-wise-lion-31"),
            Some("import"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::PairedDevice {
                device_id: "phone-7".to_string(),
            }),
        )
        .expect("queue earlier-session Commander message")
        .id();

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "in_reply_to": earlier,
        "summary": "import finished",
        "message": "The import finished overnight.",
    }))
    .expect("operator reply request");
    service
        .message_send(request)
        .await
        .expect("cross-session answer queues in the sender's session");

    assert!(
        queue
            .peek_operator_replies("acct-wise-lion-31", 10)
            .expect("ended session replies")
            .is_empty(),
        "nothing queues to the ended session"
    );
    let rows = queue
        .peek_operator_replies("acct-rapid-gazelle-52", 10)
        .expect("current session replies");
    let reply = rows.first().expect("answer in the sender's session");
    assert_eq!(reply.factory_session.as_deref(), Some("acct-rapid-gazelle-52"));
    assert_eq!(reply.recipient_device_id.as_deref(), Some("phone-7"));
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(earlier), "the earlier turn is still referenced");
    assert_eq!(payload.reply_to_session.as_deref(), Some("acct-wise-lion-31"));
}

/// cas-e829: a supervisor with no session of its own cannot borrow the
/// answered row's session; the answer is refused rather than queued to a
/// session it was not sent from.
#[tokio::test(flavor = "current_thread")]
async fn sessionless_supervisor_answer_does_not_borrow_the_answered_session() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = None;
    agents.register(&supervisor).expect("register supervisor");

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let asked = queue
        .enqueue_urgent_with_outcome(
            "commander:Daniel@phone-7",
            "supervisor",
            "Status?",
            Some("factory-elsewhere"),
            Some("status"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::PairedDevice {
                device_id: "phone-7".to_string(),
            }),
        )
        .expect("queue Commander message")
        .id();

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "in_reply_to": asked,
        "summary": "status",
        "message": "All green.",
    }))
    .expect("operator reply request");
    let error = service
        .message_send(request)
        .await
        .expect_err("a sessionless answer is refused");

    assert!(
        queue
            .peek_operator_replies("factory-elsewhere", 10)
            .expect("answered session replies")
            .is_empty()
    );
}

/// cas-c797: a disconnected viewer changes the receipt, never whether the
/// turn enters the durable thread. This also covers an unprompted turn
/// before any verified Commander message exists in the current session.
#[tokio::test(flavor = "current_thread")]
async fn operator_send_without_a_commander_is_held_and_connected_sends_still_queue() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-no-commander".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = || -> AgentRequest {
        serde_json::from_value(serde_json::json!({
            "action": "message",
            "target": "operator",
            "kind": "status",
            "summary": "build status",
            "message": "The build is green.",
        }))
        .expect("operator request")
    };
    let write_clients = |clients: Option<u64>| {
        let now = chrono::Utc::now();
        crate::factory_daemon_health::write_status(
            &cas_root,
            &crate::factory_daemon_health::DaemonLoopStatus {
                pid: 1,
                session: "factory-no-commander".into(),
                written_at: now,
                last_pass_at: now,
                phase: "idle".into(),
                passes: 1,
                pending_spawns: 0,
                in_flight_spawn: None,
                in_flight_started_at: None,
                loop_thread_wait: None,
                helpers_killed: Vec::new(),
                last_reset: None,
                max_pass_ms: None,
                p99_pass_ms: None,
                window_passes: 0,
                passes_over_100ms: 0,
                phase_latency: Default::default(),
                slow_steps: Vec::new(),
                wedge: None,
                job_lanes: Default::default(),
                lane_violations: 0,
                lane_violation_sites: Vec::new(),
                frames: Default::default(),
                frames_coalesced: 0,
                frame_bytes_p50: None,
                frame_window_ms: 0,
                frames_per_s: None,
                commander_clients: clients,
            },
        )
        .expect("write loop.json");
    };
    let queued = || {
        crate::store::open_prompt_queue_store(&cas_root)
            .expect("prompt queue")
            .peek_operator_replies("factory-no-commander", 10)
            .expect("read operator replies")
            .len()
    };

    write_clients(Some(0));
    let response = response_text(service.message_send(request()).await.expect("held"));
    assert!(response.contains("Commander status held for delivery"), "{response}");
    assert_eq!(queued(), 1, "unprompted turn is durable before a viewer attaches");

    write_clients(Some(1));
    let response = response_text(service.message_send(request()).await.expect("queued"));
    assert!(response.contains("Commander status queued"), "{response}");
    assert_eq!(queued(), 2);

    std::fs::remove_file(crate::factory_daemon_health::status_path(
        &cas_root,
        "factory-no-commander",
    ))
    .expect("remove loop.json");
    let response = response_text(service.message_send(request()).await.expect("queued"));
    assert!(response.contains("Commander status queued"), "unknown state still queues: {response}");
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
async fn supervisor_can_send_unprompted_status_to_all_leased_devices() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-unprompted".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let artifacts = cas_store::SqliteArtifactStore::open(&cas_root).expect("artifact store");
    artifacts
        .record_local(&cas_store::NewArtifact {
            id: "artifact-1".into(),
            task_id: "cas-ad6e".into(),
            name: "status.pdf".into(),
            mime: "application/pdf".into(),
            size_bytes: 42,
            sha256: "ab".repeat(32),
        })
        .expect("published artifact");

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "kind": "status",
        "summary": "build status",
        "message": "The build is green.",
        "attachment": "artifact-1",
    }))
    .expect("unprompted operator request");

    let response = response_text(
        service
            .message_send(request)
            .await
            .expect("unprompted status queues successfully"),
    );
    assert!(response.contains("Commander status queued"), "{response}");
    assert!(response.contains("Device: *"), "{response}");

    let rows = crate::store::open_prompt_queue_store(&cas_root)
        .expect("prompt queue")
        .peek_operator_replies("factory-unprompted", 10)
        .expect("read queued operator replies");
    let reply = rows.first().expect("unprompted reply row");
    assert_eq!(reply.recipient_device_id, None);
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, None);
    assert_eq!(payload.device_id, "*");
    assert_eq!(payload.kind, crate::ui::factory::OperatorTurnKind::Status);
    assert_eq!(payload.attachments.len(), 1);
    assert_eq!(payload.attachments[0].artifact_id, "artifact-1");
    assert_eq!(payload.attachments[0].name, "status.pdf");
}

#[tokio::test(flavor = "current_thread")]
async fn supervisor_unprompted_turn_uses_latest_verified_commander_device() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-latest-device".to_string());
    agents.register(&supervisor).expect("register supervisor");

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let operator = cas_store::OperatorStamp {
        operator: "Daniel".into(),
        device_id: "phone-9".into(),
        device_label: "laptop".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    queue
        .enqueue_operator_message(
            "commander:Daniel@laptop",
            "supervisor",
            "Status please",
            Some("factory-latest-device"),
            Some("status"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            None,
            &operator,
        )
        .expect("verified Commander row");

    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "kind": "ask",
        "task_id": "cas-operator-decision",
        "options": ["Approve", "Keep testing"],
        "summary": "need approval",
        "message": "Can you approve this release?",
    }))
    .expect("unprompted operator request");

    let response = response_text(
        service
            .message_send(request)
            .await
            .expect("unprompted ask queues successfully"),
    );
    assert!(response.contains("queued for phone-9"), "{response}");
    let rows = queue
        .peek_operator_replies("factory-latest-device", 10)
        .expect("read queued operator replies");
    let reply = rows.first().expect("routed ask row");
    assert_eq!(reply.recipient_device_id.as_deref(), Some("phone-9"));
    let payload: crate::ui::factory::OperatorReplyPayload =
        serde_json::from_str(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.task_id.as_deref(), Some("cas-operator-decision"));
    assert_eq!(payload.reply_to, None);
    assert_eq!(payload.device_id, "phone-9");
    assert_eq!(payload.kind, crate::ui::factory::OperatorTurnKind::Ask);
    assert_eq!(payload.options, ["Approve", "Keep testing"]);
}

/// cas-207e: an ask with a deadline and a default schedules the
/// supervisor's proceed wake; half a deadline is refused before any write.
#[tokio::test(flavor = "current_thread")]
async fn operator_ask_with_deadline_schedules_the_proceed_wake_cas_207e() {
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
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-ask-deadline".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let core = crate::mcp::server::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let ask = |extra: serde_json::Value| -> AgentRequest {
        let mut request = serde_json::json!({
            "action": "message",
            "target": "operator",
            "kind": "ask",
            "summary": "approve the cut",
            "message": "Cut 3.54 now?",
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(request).expect("operator ask request")
    };

    let refused = service
        .message_send(ask(serde_json::json!({ "remind_delay_secs": 900 })))
        .await
        .expect_err("a deadline without a default is refused");
    assert!(refused.message.contains("remind_message"), "{refused:?}");

    let default_instruction = "cut 3.54 from release-flow/d-354";
    let response = response_text(
        service
            .message_send(ask(serde_json::json!({
                "remind_delay_secs": 900,
                "remind_message": default_instruction,
            })))
            .await
            .expect("ask with a deadline queues"),
    );

    let reminders = crate::store::open_reminder_store(&cas_root)
        .expect("reminder store")
        .list_pending("supervisor-id")
        .expect("pending reminders");
    assert_eq!(reminders.len(), 1);
    let reminder = &reminders[0];
    assert_eq!(reminder.trigger_type, cas_store::ReminderTriggerType::Time);
    assert!(reminder.message.contains(default_instruction));
    assert!(
        reminder
            .trigger_filter
            .as_ref()
            .is_some_and(|f| f.get("operator_ask").is_some())
    );
    let due_in = reminder.trigger_at.unwrap() - chrono::Utc::now();
    assert!(
        due_in > chrono::Duration::seconds(890) && due_in <= chrono::Duration::seconds(900)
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

    let core = crate::mcp::server::CasCore::with_daemon(cas_root, None, None);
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
