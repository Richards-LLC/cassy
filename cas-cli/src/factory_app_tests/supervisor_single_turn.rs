//! GH #1231: real queue, Teams tree and PTY input, with a private harness.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/supervisor_single_turn_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{self, *};
use cas_store::SurfacingSource;
use crate::ui::factory::daemon::mcp_hooks::mcp;
use crate::ui::factory::daemon::runtime::test_mcp_hooks::{LifecycleTransition, test_hooks};
use std::time::{Duration, Instant};

/// GH #2264: successor mail can be polled after a transport job took its
/// claim but before the control loop uses the returned selection.
#[tokio::test(flavor = "current_thread")]
async fn commander_polled_after_relay_claim_does_not_start_another_turn_cas_4f19() {
    use rmcp::handler::server::wrapper::Parameters;
    if !fixture_child("factory_app_tests::supervisor_single_turn::commander_polled_after_relay_claim_does_not_start_another_turn_cas_4f19") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for handling in ["unread", "polled", "acknowledged"] {
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let session = daemon.session_name.clone();
        env.set("CAS_ROOT", &cas);
        env.set("CAS_FACTORY_SESSION", &session);
        let attribution = cas_delivery::factory_wire::protocol::MessageAttribution {
            device_id: Some("fixture-device".into()), credential_id: Some("fixture-credential".into()),
            device_label: Some("Fixture".into()), operator_label: Some("Operator".into()),
            request_id: Some(format!("claim-{handling}")), scopes: vec!["message:send".into()],
            operator_verified: true, ..Default::default()
        };
        let id = cas_sessions::commander_message::enqueue_commander_message(&cas, "ended-session", "ended-supervisor",
            "COMMANDER-CLAIM-4F19", None, false, None, &attribution).unwrap().id();
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        assert_eq!(queue.retarget_operator_rows_to_successor("ended-supervisor", Some("ended-session"),
            &name, Some(&session)).unwrap(), [id]);
        daemon.queue_jobs = crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueJobs::start_with_private_writer(
            cas.clone(), daemon.app.project_scope(),
        );
        daemon.queue_jobs.store(&cas).unwrap();
        // Run the real selection AND readiness preparation. Stop at the
        // asynchronous claim boundary, before any physical payload starts.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !daemon.queue_jobs.has_claim(id, &name) {
                daemon.process_prompt_queue().await.unwrap();
                tokio::task::yield_now().await;
            }
            assert!(!daemon.app.mux.has_pending_injects());
            while !daemon.queue_jobs.claim_ready(id, &name) {
                daemon.queue_jobs.apply_completions();
                tokio::task::yield_now().await;
            }
        }).await.expect("relay selection and claim complete before the inbox poll");
        if handling != "unread" {
            let service = test_hooks().service_for(&cas, "single-sup".into());
            for action in if handling == "acknowledged" { vec!["inbox_poll", "message_ack"] } else { vec!["inbox_poll"] } {
                let result = service.coordination(Parameters(serde_json::from_value(serde_json::json!({
                    "action":action,"notification_id":id,
                })).unwrap())).await.unwrap();
                assert_ne!(result.is_error, Some(true), "{result:?}");
            }
            assert_eq!(queue.recipient_receipt(id, &name).unwrap(), Some(SurfacingSource::InboxPoll));
        }
        let control = cas_sessions::commander_message::enqueue_commander_message(&cas, &session, &name,
            "COMMANDER-CONTROL-4F19", None, false, None,
            &cas_delivery::factory_wire::protocol::MessageAttribution { request_id:Some(format!("control-{handling}")), ..attribution }).unwrap().id();
        let typed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                daemon.process_prompt_queue().await.unwrap();
                let typed = std::fs::read_to_string(root.path().join("input")).unwrap();
                if typed.contains("COMMANDER-CONTROL-4F19") && typed.ends_with('\r')
                    && !daemon.app.mux.has_pending_injects()
                    && !daemon.queue_jobs.has_claim(id, &name) { break typed; }
                tokio::task::yield_now().await;
            }
        }).await.expect("the unobserved control reaches the real consumer");
        assert!(daemon.queue_jobs.drain_for_shutdown(&cas, Duration::from_secs(5)));
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(typed.contains("COMMANDER-CLAIM-4F19"), handling == "unread", "{handling}: {typed:?}; {report:?}");
        if handling != "unread" {
            assert_eq!(report.recipient_receipt, Some(SurfacingSource::InboxPoll));
            assert_eq!(report.confirmation_source, if handling == "acknowledged" {
                cas_store::ConfirmationSource::ExplicitAck
            } else { cas_store::ConfirmationSource::Unconfirmed });
        }
        assert!(queue.message_delivery_report(control).unwrap().unwrap().delivered_at.is_some());
    }
}

/// The real hub must reach the live composer while its local viewer reads history.
#[tokio::test(flavor = "current_thread")]
async fn cas_3cd4_real_hub_reaches_scrolled_idle_supervisor_and_receives_its_reply() {
    use crate::ui::factory::{ClientMessage, DaemonMessage, MessageAttribution};
    use crate::ui::factory::supervisor_commands::{SupervisorCommand, SupervisorCommandPhase};
    use cas_store::HistoryStore;
    use chrono::Utc;
    use futures_util::{SinkExt, StreamExt};
    use std::io::Write;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

    if !fixture_child("factory_app_tests::supervisor_single_turn::cas_3cd4_real_hub_reaches_scrolled_idle_supervisor_and_receives_its_reply") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = supervisor_single_turn_tests::fixture().await;
    daemon.teams = None;
    let name = daemon.app.supervisor_name().to_owned();
    let session = daemon.session_name.clone();
    let cas = daemon.app.cas_dir().to_path_buf();
    let agents = crate::store::open_agent_store(&cas).unwrap();
    let mut agent = agents.get("single-sup").unwrap();
    agent.cc_session_id = Some("idle-hub".into());
    agent.pid = Some(std::process::id());
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
    agents.update(&agent).unwrap();
    let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), known_build_hash());
    epoch.pid = Some(std::process::id().into());
    cas_store::SqliteHistoryStore::open(&cas).unwrap().record_epoch(&epoch).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let transcript = projects.join("idle-hub.jsonl");
    let now = Utc::now();
    std::fs::write(&transcript, format!("{}\n{}\n",
        serde_json::json!({"type":"user","version":"2.1.318","timestamp":now-chrono::Duration::seconds(2),"message":{"role":"user","content":"Prior turn"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration","timestamp":now-chrono::Duration::seconds(1)}),
    )).unwrap();
    let pane = daemon.app.mux.get_mut(&name).unwrap();
    pane.feed(format!("{}\x1b[2J\x1b[19;1H────────────────────\r\n❯\r\n────────────────────", "historical output\r\n".repeat(60)).as_bytes()).unwrap();
    pane.scroll(-40).unwrap();
    let offset = pane.scroll_offset();
    assert!(offset > 0);

    let daemon_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_port = daemon_listener.local_addr().unwrap().port();
    daemon.ws_listener = Some(daemon_listener);
    let origin = "https://controller.example";
    let endpoint = format!("/v1/sessions/{session}/attach");
    let (relay_token, ticket, app) = test_hooks().idle_hub(
        &session, &name, root.path(), daemon_port, now, origin, &endpoint,
    );
    daemon.relay_token = Some(relay_token);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_address = listener.local_addr().unwrap();
    let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let stopped = Arc::new(AtomicBool::new(false));
    let driver_stop = Arc::clone(&stopped);
    let driver = async {
        while !driver_stop.load(Ordering::Acquire) {
            daemon.accept_ws_clients().await;
            daemon.process_ws_client_input().await;
            daemon.last_commander_mirror_scan = None;
            daemon.process_prompt_queue().await.unwrap();
            daemon.serve_ws_clients().await;
            tokio::task::yield_now().await;
        }
    };
    let client = async {
        async fn next(socket: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>) -> DaemonMessage {
            loop {
                let frame = tokio::time::timeout(Duration::from_secs(10), socket.next()).await.unwrap().unwrap().unwrap();
                if frame.is_text() || frame.is_binary() {
                    return serde_json::from_slice(&frame.into_data()).unwrap();
                }
            }
        }
        let mut request = format!("ws://{hub_address}{endpoint}?ticket={ticket}").into_client_request().unwrap();
        request.headers_mut().insert("origin", origin.parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        while !matches!(next(&mut socket).await, DaemonMessage::Welcome { .. }) {}
        socket.send(Message::Text(serde_json::to_string(&ClientMessage::SupervisorCommand {
            command: SupervisorCommand::ReloadCassy, client_ref: "idle-command".into(), confirmed: false, input: None, model: None,
            attribution: MessageAttribution::default(),
        }).unwrap().into())).await.unwrap();
        let command_accepted = loop {
            match next(&mut socket).await {
                DaemonMessage::SupervisorCommandReceipt { receipt } => break receipt.phase == SupervisorCommandPhase::Submitted,
                DaemonMessage::Error { message, .. } => { eprintln!("command_refusal={message}"); break false; }
                _ => {}
            }
        };
        let sent = Instant::now();
        socket.send(Message::Text(serde_json::to_string(&ClientMessage::SendMessage {
            target: name.clone(), text: "idle-hub-probe".into(), summary: None, urgent: false,
            client_ref: Some("idle-message".into()), in_reply_to: None, attribution: MessageAttribution::default(),
        }).unwrap().into())).await.unwrap();
        while !matches!(next(&mut socket).await, DaemonMessage::MessageQueued { .. }) {}
        let reached_pane = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if std::fs::read(root.path().join("input")).unwrap().windows(b"idle-hub-probe".len()).any(|part| part == b"idle-hub-probe") { break; }
                tokio::task::yield_now().await;
            }
        }).await.is_ok();
        let elapsed = sent.elapsed();
        let at = Utc::now();
        let mut file = std::fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        // Real Claude settles every answer with Stop-hook verdict records.
        writeln!(file, "{}\n{}\n{}", serde_json::json!({"type":"user","uuid":"terminal-checkpoint","timestamp":at,"message":{"role":"user","content":"Terminal checkpoint"}}),
            serde_json::json!({"type":"assistant","timestamp":at+chrono::Duration::milliseconds(1),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Fixture supervisor answer"}]}}),
            serde_json::json!({"type":"system","subtype":"turn_duration","timestamp":at+chrono::Duration::milliseconds(2)})).unwrap();
        let reply = loop {
            if let DaemonMessage::OperatorReply { notification_id, device_id, message, .. } = next(&mut socket).await {
                assert_eq!(device_id, "*");
                assert_eq!(message, "Fixture supervisor answer");
                break notification_id;
            }
        };
        socket.send(Message::Text(serde_json::json!({"OperatorReplyPersisted":{"notification_id":reply,"device_id":""}}).to_string().into())).await.unwrap();
        // Wildcard receipt settlement is owned by cas-c271 on the train.
        stopped.store(true, Ordering::Release);
        (command_accepted, reached_pane, elapsed)
    };
    let (_, (command_accepted, reached_pane, elapsed)) = tokio::join!(driver, client);
    hub.abort();
    assert_eq!(daemon.app.mux.get(&name).unwrap().scroll_offset(), offset);
    eprintln!("command_accepted={command_accepted}; reached_pane={reached_pane}; message_elapsed={elapsed:?}");
    assert!(command_accepted, "command admission must use the live input screen");
    assert!(reached_pane && elapsed < Duration::from_secs(10), "operator message must reach the live composer within 10 seconds");
    let input = std::fs::read_to_string(root.path().join("input")).unwrap();
    assert_eq!(input.matches("/mcp reconnect cas").count(), 1);
    assert_eq!(input.matches("idle-hub-probe").count(), 1);
}

/// cas-dd2e: sturdy-lion-37 wrote its startup brief while Claude was still
/// starting. Its transport reservation then hid the pending wake forever.
/// The private PTY only captures input: it never reads Teams or replies for us.
#[tokio::test(flavor = "current_thread")]
async fn claude_startup_retries_the_deferred_wake_when_the_pane_becomes_ready() {
    if !fixture_child("factory_app_tests::supervisor_single_turn::claude_startup_retries_the_deferred_wake_when_the_pane_becomes_ready") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // The operator selected a named Claude profile. That launch includes the
    // real SessionStart fallback bundle, too large for the inline-body path.
    let profile = env.home().join("claude-profile");
    std::fs::create_dir_all(&profile).unwrap();
    env.set("CLAUDE_CONFIG_DIR", &profile);
    let (root, mut daemon) = fixture_with_readiness(cas_mux::SupervisorCli::Claude, false).await;
    let cas = daemon.app.cas_dir().to_path_buf();
    let name = daemon.app.supervisor_name().to_string();
    // Keep the first pass inside the real harness startup-readiness window.
    daemon.queue_jobs = crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueJobs::start_with_private_writer(
        cas.clone(), daemon.app.project_scope(),
    );
    // The real incident's startup contained project context (11,962 chars).
    // A saved handoff exercises the same context builder without copying the
    // operator's private project text into the regression.
    let mut handoff = cas_types::Entry::new(
        "startup-handoff".into(), cas_mux::claude_supervisor_contract("(none)"),
    );
    handoff.tags = vec!["handoff".into(), "role:supervisor".into()];
    let author = cas_types::Agent::new_with_role(name.clone(), name.clone(), cas_types::AgentRole::Supervisor);
    cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut handoff);
    crate::store::open_store(&cas).unwrap().add(&handoff).unwrap();
    crate::ui::factory::queue_supervisor_intro_prompt(
        &cas, &name, cas_mux::SupervisorCli::Claude, &[], None, None,
    );
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let row = queue.peek_for_targets(&[&name], None, 10).unwrap().remove(0);
    assert!(row.prompt.contains("<cas-session-start-fallback>"), "named-profile startup carries context: {}", row.prompt);
    assert!(!cas_store::fits_hook_surface(&row.prompt), "startup with its handoff takes the Teams body path ({} chars)", row.prompt.chars().count());
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            daemon.process_prompt_queue().await.unwrap();
            if queue.deferred_inbox_state(row.id).unwrap().is_some() { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("startup must reach Teams while its pane is not ready");
    assert!(queue.queued_prompt(row.id).unwrap().unwrap().processed_at.is_none());
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    let held = teams_messages(&daemon);
    assert_eq!(held.len(), 1);
    assert!(held[0]["text"].as_str().unwrap().contains(&row.prompt));

    // Claude's file watcher can ingest the Teams copy before its composer
    // is ready. Ingestion is not a turn. Advance the existing observation
    // window explicitly, rather than making the test sleep for 15 seconds.
    std::fs::write(daemon.teams.as_ref().unwrap().teams_dir().join("inboxes/supervisor.json"), "[]").unwrap();
    daemon.inbox_deferred_writes.get_mut(&row.id).unwrap().written_at =
        Instant::now() - Duration::from_secs(16);
    // The normal Claude retry cadence is durable wall-clock state. Make its
    // existing next offer due as well, without a 30-second test sleep.
    rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute(
        "UPDATE prompt_queue SET wake_attempt_at = ?1 WHERE id = ?2",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(), row.id],
    ).unwrap();
    daemon.app.mux.get_mut(&name).unwrap().backdate_spawn_for_test(Duration::from_secs(6));
    let retried = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.process_prompt_queue().await.unwrap();
            let typed = std::fs::read_to_string(root.path().join("input")).unwrap();
            if typed.ends_with('\r') && queue.queued_prompt(row.id).unwrap().unwrap().processed_at.is_some() {
                break typed;
            }
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(retried.is_ok(), "a ready supervisor must receive its deferred startup wake: {:?}",
        queue.message_delivery_report(row.id).unwrap().map(|report|
            (report.stage, report.pending_detail, report.recipient_receipt)));
    let typed = retried.unwrap();
    assert_eq!(typed.matches('\r').count(), 1, "exactly one submitted wake");
    assert!(typed.contains(&format!("inbox_poll notification_id={}", row.id)), "wake identifies its startup body: {typed:?}");
    assert!(teams_messages(&daemon).is_empty(), "retry must not append another Teams body after ingestion");
}

#[tokio::test(flavor = "current_thread")]
async fn cas_7aca_bounded_event_has_one_wake_turn_and_no_relay_copy() {
    if !fixture_child("factory_app_tests::supervisor_single_turn::cas_7aca_bounded_event_has_one_wake_turn_and_no_relay_copy") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = supervisor_single_turn_tests::fixture().await;
    let id = event(&daemon, BODY);
    daemon.process_prompt_queue().await.unwrap();
    // cas-7aca: one wake line naming the row; the body stays in the store.
    let typed = typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
    assert!(!typed.contains(BODY), "{typed:?}");
    assert!(typed.chars().count() <= 120 + "\x1b[200~\x1b[201~\r".len(), "{typed:?}");
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let receipt = || queue.message_delivery_report(id).unwrap().unwrap().recipient_receipt;
    assert!(!receipt().is_some_and(SurfacingSource::is_surfaced), "typing is not proof of rendering");
    // A full-body PTY handoff must never enter the timed Teams-pointer
    // fallback, even if no hook has run and the transport receipt ages.
    rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db"))
        .unwrap()
        .execute(
            "UPDATE prompt_queue_recipient_seen SET seen_at = ?1 WHERE prompt_id = ?2",
            rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(2)).to_rfc3339(), id],
        )
        .unwrap();
    daemon.fallback_unsurfaced_teams_pointers(&*queue).await;
    assert!(teams_messages(&daemon).is_empty(), "inline delivery is not a Teams pointer");
    // The actual prompt hook receipts the body already in the submitted
    // turn. It must not add that body again or leave it for the next turn.
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", daemon.app.supervisor_name());
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    let hook = cas_core::hooks::types::HookInput {
        session_id: "single-turn-supervisor".into(),
        cwd: root.path().to_string_lossy().into_owned(),
        hook_event_name: "UserPromptSubmit".into(),
        user_prompt: Some(format!("<pasted_content id=\"1\">{}</pasted_content>",
            typed.trim_end_matches('\r').trim_start_matches("\x1b[200~").trim_end_matches("\x1b[201~"))),
        agent_role: Some("supervisor".into()),
        ..Default::default()
    };
    let context =
        test_hooks().handle_user_prompt_submit(&hook, Some(daemon.app.cas_dir())).unwrap();
    let rendered = context.user_prompt_context().unwrap_or_default();
    assert!(!rendered.contains(BODY), "a carried wake must not render its body: {rendered}");
    assert!(rendered.contains("<cas-state>"), "the hook adds the snapshot: {rendered}");
    assert_eq!(receipt(), Some(SurfacingSource::HookSurfaced));
    assert!(queue.poll_unseen_for_recipient("supervisor", Some(&daemon.session_name), 20).unwrap().is_empty());
    daemon.process_prompt_queue().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap(), typed, "no second turn");
    assert_eq!(receipt(), Some(SurfacingSource::HookSurfaced));
}

#[tokio::test(flavor = "current_thread")]
async fn cas_4760_replayed_close_reaches_idle_and_busy_supervisors() {
    use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};

    if !fixture_child("factory_app_tests::supervisor_single_turn::cas_4760_replayed_close_reaches_idle_and_busy_supervisors") { return; }
    for (busy, late) in [(false, false), (true, false), (true, true)] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let agents = crate::store::open_agent_store(&cas).unwrap();
        let mut worker = Agent::new_with_role("closing-worker".into(), "closer".into(), AgentRole::Worker);
        worker.factory_session = Some(daemon.session_name.clone());
        agents.register(&worker).unwrap();
        if busy {
            let mut supervisor = agents.get("single-sup").unwrap();
            let native = "019f84af-3121-7950-ba14-b01db2daa152";
            let account = root.path().canonicalize().unwrap().join("codex-account");
            supervisor.status = AgentStatus::Active;
            supervisor.cc_session_id = Some(native.into());
            supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
            supervisor.metadata.insert("supervisor_account_dir".into(), account.display().to_string());
            agents.register(&supervisor).unwrap();
            let transcript = account.join("sessions/rollout-lifecycle.jsonl");
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            let now = chrono::Utc::now();
            std::fs::write(&transcript, format!("{}\n{}\n{}\n",
                serde_json::json!({"timestamp":now,"type":"session_meta","payload":{"session_id":native,"cwd":root.path(),"originator":"codex-tui","source":"cli","thread_source":"user"}}),
                serde_json::json!({"timestamp":now,"type":"event_msg","payload":{"type":"task_started","turn_id":"busy"}}),
                serde_json::json!({"timestamp":now,"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"still-running","arguments":"{}"}}),
            )).unwrap();
            assert!(cas_observe::transcript_evidence::transcript_has_in_flight_tool_call(&transcript, cas_mux::SupervisorCli::Codex));
            assert_eq!(crate::ui::factory::daemon::runtime::supervisor_commands::supervisor_transcript(&cas, &daemon.session_name, &name, cas_mux::SupervisorCli::Codex), Some(transcript));
            daemon.app.refresh_data().unwrap();
        }
        let mut task = Task::new("cas-replayed-lifecycle".into(), "Lifecycle replay".into());
        let (old, new) = (TaskStatus::InProgress, TaskStatus::Closed);
        task.status = new;
        if late { task.updated_at -= chrono::Duration::seconds(65); }
        crate::store::open_task_store_local(&cas).unwrap().add(&task).unwrap();
        let outbox = crate::store::open_supervisor_queue_store(&cas).unwrap();
        assert!(test_hooks().emit_task_lifecycle_transition(outbox.as_ref(), None, agents.as_ref(),
            &task.id, &task.title, old, new, &worker.id,
            None, LifecycleTransition::Closed, &task.updated_at.to_rfc3339(),
        ).is_err());
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        assert_eq!(mcp().drain_lifecycle_outbox_with_agents(outbox.as_ref(), queue.as_ref(), agents.as_ref(), 10).unwrap().recovered, 1);
        let [row]: [cas_store::QueuedPrompt; 1] = queue.peek_for_targets(&["supervisor", &name], Some(&daemon.session_name), 10).unwrap().try_into().unwrap();
        if late {
            daemon.app.mux.get_mut(&name).unwrap()
                .feed("\x1b[2J\x1b[1;1H›\r\nPress Enter to continue".as_bytes()).unwrap();
            daemon.process_prompt_queue().await.unwrap();
            assert!(!daemon.app.mux.has_pending_injects());
            let report = queue.message_delivery_report(row.id).unwrap().unwrap();
            assert_eq!(report.pending_reason, Some(cas_store::PendingReason::GatedNotReady));
            assert!(report.holding_detail.is_some());
            assert!(report.delivered_at.is_none());
            daemon.app.mux.get_mut(&name).unwrap().feed("\x1b[2J\x1b[1;1H›".as_bytes()).unwrap();
        }
        typed_once(&root, &mut daemon, &format!("(msg {})", row.id)).await;
        let report = queue.message_delivery_report(row.id).unwrap().unwrap();
        let elapsed = report.delivered_at.unwrap() - task.updated_at;
        assert_eq!(elapsed.num_seconds() >= 60, late);
        let shown = queue.poll_named_for_recipient(&row.target, Some(&daemon.session_name), &[row.id]).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].prompt, row.prompt);
        assert_eq!(shown[0].summary != row.summary, late);
        if late { assert!(report.holding_detail.is_some()); }
        daemon.app.mux.get_mut(&name).unwrap().kill_tree(true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cas_1e7e2_directed_burst_debounces_into_one_body_turn() {
    if !fixture_child("factory_app_tests::supervisor_single_turn::cas_1e7e2_directed_burst_debounces_into_one_body_turn") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // Both harnesses use the same body, claim and completion path.
    for cli in [
        cas_mux::SupervisorCli::Claude,
        cas_mux::SupervisorCli::Codex,
    ] {
        let (root, mut daemon) = fixture_for(cli).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        if cli == cas_mux::SupervisorCli::Codex {
            daemon.queue_jobs = crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueJobs::start_with_private_writer(cas.clone(), daemon.app.project_scope());
            daemon.queue_jobs.store(&cas).unwrap();
        }
        let peer = cas_types::Agent::new_with_role(
            "burst-peer".into(),
            "peer".into(),
            cas_types::AgentRole::Supervisor,
        );
        crate::store::open_agent_store(&cas)
            .unwrap()
            .register(&peer)
            .unwrap();
        let bodies = [
            "First field report",
            "Second field report",
            "Third field report",
        ];
        let ids: Vec<_> = bodies
            .iter()
            .map(|body| {
                enqueue(
                    &daemon,
                    "peer",
                    body,
                    cas_store::QueueOrigin::RegisteredAgent {
                        agent_id: peer.id.clone(),
                    },
                )
            })
            .collect();
        let queue=crate::store::open_prompt_queue_store(&cas).unwrap();
        tokio::time::timeout(Duration::from_secs(5),async {
            loop {
                daemon.process_prompt_queue().await.unwrap();
                if ids.iter().all(|id|queue.message_delivery_report(*id).unwrap().unwrap().pending_detail.as_deref()==Some("directed supervisor message burst debounce")) { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("fresh burst reaches debounce without typing");
        nothing_typed_or_relayed(&root, &daemon);
        // Advance the durable queue clock, without sleeping for the debounce.
        rusqlite::Connection::open(cas.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at=?1,next_attempt_at=?1",
                [(chrono::Utc::now() - chrono::Duration::seconds(21)).to_rfc3339()],
            )
            .unwrap();
        let typed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.process_prompt_queue().await.unwrap();
                settle_injected_writes(&mut daemon).await;
                let text = std::fs::read_to_string(root.path().join("input")).unwrap();
                if text.ends_with('\r') && ids.iter().all(|id|
                    queue.message_delivery_report(*id).unwrap().unwrap().stage == cas_store::DeliveryStage::Delivered) {
                    break text;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("one submitted burst body");
        assert_eq!(typed.matches('\r').count(), 1, "one turn: {typed:?}");
        for body in bodies {
            assert!(!typed.contains(body), "cas-7aca: wake lines, not bodies: {typed:?}");
        }
        assert!(
            teams_messages(&daemon).is_empty(),
            "no duplicate Teams copy"
        );
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        for id in &ids {
            assert_eq!(
                typed.matches(&format!("(msg {id})")).count(),
                1,
                "each row retains its identity"
            );
            assert_eq!(
                queue.message_delivery_report(*id).unwrap().unwrap().stage,
                cas_store::DeliveryStage::Delivered
            );
        }
        assert!(
            crate::supervisor_message_wakes::report(&cas, daemon.app.supervisor_name())
                .unwrap()
                .contains("directed_message_wakes_last_hour: 1")
        );
        daemon.process_prompt_queue().await.unwrap();
        settle_injected_writes(&mut daemon).await;
        assert_eq!(
            std::fs::read_to_string(root.path().join("input")).unwrap(),
            typed,
            "no second turn for batch passengers"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn codex_dirty_composer_keeps_relay_and_escalates_without_touching_draft() {
    use crate::ui::factory::{DaemonMessage, OperatorTurnKind};

    if !fixture_child("factory_app_tests::supervisor_single_turn::codex_dirty_composer_keeps_relay_and_escalates_without_touching_draft") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for unread_watchdog in [false, true] {
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        env.set("CAS_FACTORY_SESSION", &daemon.session_name);
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let draft = "operator draft: keep this text";
        daemon.app.mux.get(&name).unwrap()
            .deliver_user_input(draft.as_bytes(), cas_mux::UserInputKind::KeyStream).await.unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let id = if unread_watchdog {
            assert!(matches!(crate::ui::factory::daemon::runtime::lifecycle::attention_relays::enqueue_supervisor_unread_relay(
                &cas, "waiting-worker", 1400, 1,
            ), crate::ui::factory::daemon::runtime::lifecycle::attention_relays::WorkerAttentionRelayOutcome::Persisted { .. }));
            queue.peek_all(10).unwrap().into_iter()
                .find(|row| row.source.starts_with("lifecycle-wake:worker-attention:")).unwrap().id
        } else {
            let body = lifecycle_body(&daemon, cas_types::TaskStatus::AwaitingMerge,
                "task_awaiting_merge", "in_progress", 2231, "Waiting for merge.");
            enqueue(&daemon, "lifecycle-wake:2231", &body, cas_store::QueueOrigin::Daemon)
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while queue.message_delivery_report(id).unwrap().unwrap().stage != cas_store::DeliveryStage::Gated {
                daemon.process_prompt_queue().await.unwrap();
                settle_injected_writes(&mut daemon).await;
                tokio::task::yield_now().await;
            }
        }).await.expect("the live draft reaches its durable hold");

        daemon.escalate_undelivered_supervisor_relays();
        assert!(daemon.app.supervisor_draft_hold_notice().is_none());
        assert!(queue.peek_operator_replies(&daemon.session_name, 10).unwrap().is_empty());

        let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
        for age in [3, 16] {
            let now = chrono::Utc::now();
            let created = now - chrono::Duration::minutes(age);
            conn.execute(
                "UPDATE prompt_queue SET created_at=?1, first_attempt_at=?1, next_attempt_at=?2,
                    delivery_attempts=119 WHERE id=?3",
                rusqlite::params![created.to_rfc3339(), now.to_rfc3339(), id],
            ).unwrap();
            daemon.queue_jobs.inline_parked.get_mut(&id).unwrap().1 = created;
            daemon.last_prompt_poison_sweep = Some(Instant::now() - Duration::from_secs(61));
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    daemon.process_prompt_queue().await.unwrap();
                    settle_injected_writes(&mut daemon).await;
                    if daemon.app.supervisor_draft_hold_notice().is_some()
                        && daemon.queue_jobs.inline_parked.contains_key(&id)
                        && daemon.relay_jobs.idle()
                        && !queue.peek_operator_replies(&daemon.session_name, 10).unwrap().is_empty()
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap_or_else(|_| {
                let notice_visible = daemon.app.supervisor_draft_hold_notice().is_some();
                let replies = queue.peek_operator_replies(&daemon.session_name, 10).unwrap().len();
                let report = queue.message_delivery_report(id).unwrap();
                panic!("wake {id} at {age}m, unread watchdog {unread_watchdog}: pane notice {notice_visible}, Commander replies {replies}, delivery {report:?}");
            });
            let DaemonMessage::ConversationHistory { replies, .. } =
                daemon.conversation_history_page("history".into(), "device", None, 10).unwrap()
            else { panic!("expected Commander history"); };
            assert_eq!(replies.len(), 1, "one escalation for the same pending wake across sweeps");
            assert_eq!(replies[0].kind, OperatorTurnKind::Blocker);
            let notice = replies[0].notice.as_ref().unwrap();
            assert_eq!(notice.subject, Some(id));
            assert!(!notice.resolved);

            let report = queue.message_delivery_report(id).unwrap().unwrap();
            assert_eq!(report.stage, cas_store::DeliveryStage::Gated, "{report:?}");
            assert!(report.delivered_at.is_none() && report.confirmed_at.is_none());
            assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none());
            let (attempts, next): (i64, Option<String>) = conn.query_row(
                "SELECT delivery_attempts,next_attempt_at FROM prompt_queue WHERE id=?", [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(attempts, 119, "a draft hold spends no transport attempts");
            assert!(next.is_some(), "the durable hold must schedule its next check");
        }
        assert_eq!(daemon.lifecycle_redelivery_counts.get(&id).copied().unwrap_or(0), 0);
        tokio::time::timeout(Duration::from_secs(5), async {
            while std::fs::read_to_string(root.path().join("input")).unwrap() != draft {
                tokio::task::yield_now().await;
            }
        }).await.expect("only the operator's draft reaches the PTY while held");
        assert!(daemon.app.mux.get(&name).unwrap().is_composer_dirty());

        daemon.app.mux.get(&name).unwrap()
            .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
        typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
        settle_injected_writes(&mut daemon).await;
        assert!(daemon.app.supervisor_draft_hold_notice().is_none());
        let delivered = queue.message_delivery_report(id).unwrap().unwrap();
        assert!(delivered.delivered_at.is_some());
        assert!(delivered.confirmed_at.is_none(), "PTY submit is not an observed Codex model turn");
    }
}
