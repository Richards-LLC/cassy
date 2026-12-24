//! MCP tests from `crates/cas-mcp-server/src/tools/service/agent_search_system/message/operator_delivery_tests.rs` that need the `cas` application.

use cas_types::{Agent, AgentRole};
use rmcp::model::ErrorCode;

use crate::cli::coordination::message_test_hooks::MessageTestHooks;
use crate::mcp::CasService;
use crate::mcp::tools::service::agent_search_system::message::{
    COMMANDER_REPLY_CONTRACT_POINTER, response_text,
};
use crate::mcp::tools::service::{AgentRequest, Application};
use crate::test_env_guard::TestEnvGuard;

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

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let payload = Application::decode_operator_reply(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(commander));
    assert_eq!(payload.kind, Application::OPERATOR_ANSWER);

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
        let error_core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    // cas-2f55: a secret saved to delete after use, bound to this
    // Commander message, is removed by the supervisor's reply to it.
    let secret = temp.path().join("DEPLOY_KEY");
    std::fs::write(&secret, "dk-value").unwrap();
    Application::schedule_secret_after_use(
        &cas_root,
        "DEPLOY_KEY",
        &secret,
        "factory-operator",
        commander - 1,
        commander,
    )
    .unwrap();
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
    let payload = Application::decode_operator_reply(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(commander));
    assert_eq!(payload.device_id, "phone-7");

    assert_eq!(payload.schema_version, 2);
    assert_eq!(payload.kind, Application::OPERATOR_ANSWER);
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

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let payload = Application::decode_operator_reply(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, Some(earlier), "the earlier turn is still referenced");
    assert_eq!(payload.reply_to_session.as_deref(), Some("acct-wise-lion-31"));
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

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let payload = Application::decode_operator_reply(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.reply_to, None);
    assert_eq!(payload.device_id, "*");
    assert_eq!(payload.kind, Application::OPERATOR_STATUS);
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

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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
    let payload = Application::decode_operator_reply(&reply.prompt).expect("operator reply payload");
    assert_eq!(payload.task_id.as_deref(), Some("cas-operator-decision"));
    assert_eq!(payload.reply_to, None);
    assert_eq!(payload.device_id, "phone-9");
    assert_eq!(payload.kind, Application::OPERATOR_ASK);
    assert_eq!(payload.options, ["Approve", "Keep testing"]);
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
    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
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

    // Threading our own progress under a held ask cannot answer it.
    let mut ask = request();
    ask.kind = Some("ask".into());
    ask.message = Some("Ship the build?".into());
    service.message_send(ask).await.expect("held ask");
    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let pending = || queue.peek_operator_replies("factory-no-commander", 10).unwrap();
    let ask_id = pending().iter().find(|row| row.kind.as_deref() == Some("ask")).unwrap().id;
    let mut update = request();
    update.in_reply_to = Some(ask_id);
    service.message_send(update).await.expect("threaded progress");

    write_clients(Some(1));
    assert!(pending().iter().any(|row| row.id == ask_id && row.acked_at.is_none()));
    let response = response_text(service.message_send(request()).await.expect("queued"));
    assert!(response.contains("Commander status queued"), "{response}");
    assert_eq!(queued(), 4);

    std::fs::remove_file(crate::factory_daemon_health::status_path(
        &cas_root,
        "factory-no-commander",
    ))
    .expect("remove loop.json");
    let response = response_text(service.message_send(request()).await.expect("queued"));
    assert!(response.contains("Commander status queued"), "unknown state still queues: {response}");
}

/// cas-8069: explicit MCP `kind=answer in_reply_to=<id>` authorizes inherited
/// verified Commander asks (even when originally targeting a predecessor's name)
/// and inherited processed terminal asks, while refusing foreign-session,
/// unverified, non-predecessor, and non-operator rows.
#[tokio::test(flavor = "current_thread")]
async fn cas_8069_explicit_mcp_answer_allows_inherited_asks_and_rejects_foreign_or_unverified() {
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
    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let machine = "mcp-machine-8069";
    let base = chrono::Utc::now() - chrono::Duration::minutes(5);
    let stamp = cas_store::OperatorStamp {
        operator: "Fixture".into(),
        device_id: "phone-1".into(),
        device_label: "Phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };

    let mut pred = Agent::new("pred-id".into(), "pred-unique-name".into());
    pred.role = AgentRole::Supervisor;
    pred.machine_id = Some(machine.into());
    pred.factory_session = Some("factory-prev".into());
    pred.registered_at = base;
    agents.register(&pred).unwrap();

    let cmd_inherited = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "pred-unique-name",
            "Check deployment status.",
            Some("factory-prev"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(cmd_inherited).unwrap();

    let term_inherited = queue
        .record_terminal_transcript_turn(
            "factory-prev",
            "pane-prev",
            "turn-prev-1",
            "Export the audit log.",
            base + chrono::Duration::seconds(10),
        )
        .unwrap();

    let cmd_unverified = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "pred-unique-name",
            "Unverified request.",
            Some("factory-prev"),
            None,
            None,
            false,
            None,
            &cas_store::OperatorStamp {
                verified: false,
                ..stamp.clone()
            },
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(cmd_unverified).unwrap();

    let term_foreign = queue
        .record_terminal_transcript_turn(
            "factory-other",
            "pane-other",
            "turn-other-1",
            "Foreign session question.",
            base + chrono::Duration::seconds(15),
        )
        .unwrap();
    let cmd_foreign = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "other-supervisor",
            "Foreign supervisor question.",
            Some("factory-other"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let worker_msg = queue
        .enqueue_urgent_with_outcome(
            "worker-1",
            "s2-renamed",
            "Worker ping",
            Some("factory-now"),
            None,
            None,
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
        .id();

    agents.graceful_shutdown(&pred.id).unwrap();

    let mut succ = Agent::new("succ-id".into(), "s2-renamed".into());
    succ.role = AgentRole::Supervisor;
    succ.machine_id = Some(machine.into());
    succ.factory_session = Some("factory-now".into());
    succ.registered_at = base + chrono::Duration::minutes(1);
    agents.register(&succ).unwrap();
    let sqlite_agents = cas_store::SqliteAgentStore::open(&cas_root).expect("sqlite agent store");
    let claimed = sqlite_agents.claim_supervisor_handoffs(&succ).unwrap();
    assert_eq!(claimed.len(), 1);
    sqlite_agents
        .mark_supervisor_handoff_queued(&claimed[0].id, &succ)
        .unwrap();

    // Enqueue a newer same-text repeat in the successor session so unified
    // deduplication picks the newer ID while still preserving explicit
    // `in_reply_to` authorization for `cmd_inherited`.
    let _cmd_repeat = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "s2-renamed",
            "Check deployment status.",
            Some("factory-now"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();

    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(succ.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let send = |reply_to: i64, message: &str| -> AgentRequest {
        serde_json::from_value(serde_json::json!({
            "action": "message",
            "target": "operator",
            "kind": "answer",
            "in_reply_to": reply_to,
            "summary": "answer",
            "message": message,
        }))
        .expect("operator reply request")
    };

    // Positive: inherited Commander ask (predecessor-named) and inherited terminal ask.
    let cmd_resp = response_text(
        service
            .message_send(send(cmd_inherited, "Deployment is healthy."))
            .await
            .expect("inherited verified Commander ask is authorized"),
    );
    assert!(cmd_resp.contains("Device: phone-1"), "{cmd_resp}");
    assert!(queue.supervisor_answered("factory-prev", cmd_inherited).unwrap());

    let term_resp = response_text(
        service
            .message_send(send(term_inherited, "Exported audit.csv."))
            .await
            .expect("inherited terminal ask is authorized"),
    );
    assert!(term_resp.contains("Device: *"), "{term_resp}");
    assert!(queue.supervisor_answered("factory-prev", term_inherited).unwrap());

    let replies = queue.peek_operator_replies("factory-now", 10).unwrap();
    assert_eq!(replies.len(), 2);
    for (row, expected_id) in replies.iter().zip([cmd_inherited, term_inherited]) {
        let payload: serde_json::Value = serde_json::from_str(&row.prompt).unwrap();
        assert_eq!(payload["reply_to"], expected_id);
        assert_eq!(payload["reply_to_session"], "factory-prev");
    }

    // Negative controls: unverified, foreign terminal, foreign supervisor, and non-operator rows.
    for (id, session) in [
        (cmd_unverified, "factory-prev"),
        (term_foreign, "factory-other"),
        (cmd_foreign, "factory-other"),
        (worker_msg, "factory-now"),
    ] {
        let err = service
            .message_send(send(id, "Should be refused."))
            .await
            .expect_err(&format!("row {id} must be refused"));
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_PARAMS, "row {id}");
        assert!(
            !queue.supervisor_answered(session, id).unwrap(),
            "refused row {id} must stay unanswered"
        );
    }
    assert_eq!(
        queue.peek_operator_replies("factory-now", 10).unwrap().len(),
        2,
        "refused replies must not queue anything"
    );
}
