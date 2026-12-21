use cas_store::DeliveryStage;
use cas_types::Task;
use std::sync::Arc;
use std::time::Duration;

// app-test #[tokio::test]
pub async fn cas_3f40_accepted_send_keeps_live_receipt_on_both_devices_history_cab9() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    let attribution = crate::factory::protocol::MessageAttribution {
        device_id: Some("phone".into()),
        credential_id: Some("phone-credential".into()),
        device_label: Some("Ben's phone".into()),
        operator_label: Some("Ben".into()),
        controller_origin: None,
        request_id: None,
        scopes: vec!["message:send".into()],
        operator_verified: true,
    };
    let send = super::super::delivery::CommanderControl::SendMessage {
        target: "supervisor".into(),
        text: "Yes please, reconcile it.".into(),
        summary: None,
        urgent: false,
        client_ref: Some("ben-send".into()),
        in_reply_to: None,
        attribution,
    };
    let receipt = daemon.dispatch_commander_control(send.clone()).await.unwrap().unwrap();
    let receipt_json = serde_json::to_value(&receipt).unwrap();
    assert_eq!(receipt_json["MessageQueued"]["operator_label"], "Ben",
        "the origin's receipt must name the person, not just the hardware");
    let crate::factory::DaemonMessage::MessageQueued { notification_id: id, .. } = receipt
    else { panic!("expected queued receipt"); };
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    assert!(
        queue
            .queued_prompt(id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_none()
    );
    let live = daemon.live_operator_message(id).unwrap().unwrap();
    assert_eq!(serde_json::to_value(&live).unwrap()["client_ref"], "ben-send",
        "a lost live ACK must remain correlatable through the durable turn");
    let retried = daemon.dispatch_commander_control(send.clone()).await.unwrap().unwrap();
    assert_eq!(serde_json::to_value(retried).unwrap()["MessageQueued"]["notification_id"], id,
        "retrying the same client_ref must return the original row");
    assert_eq!(live.state, "acknowledged");
    assert_eq!(live.operator_label.as_deref(), Some("Ben"));
    // The inert supervisor has not consumed the row. A reload and another
    // pairing still see the same durable acceptance, not Sending again.
    // cas-cab9: daemon writes may own the pooled mutex after the UI pass
    // budget is spent. History must still read the committed WAL snapshot.
    let shared = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::sync_channel(0);
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let conn = shared.lock().unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute("UPDATE prompt_queue SET prompt = 'uncommitted' WHERE id = ?", [id]).unwrap();
        held_tx.send(()).unwrap();
        // Dropping the sender on assertion failure releases the fixture too.
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
        tx.rollback().unwrap();
    });
    held_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    for device in ["phone", "desktop"] {
        let _spent = cas_store::wait_budget::bound_waits_until(std::time::Instant::now());
        let crate::factory::DaemonMessage::ConversationHistory { messages, .. } = daemon
            .conversation_history_page(format!("history-{device}"), device, None, 20)
            .unwrap()
        else {
            panic!("expected conversation history");
        };
        assert_eq!(messages.len(), 1, "{device}'s accepted turn");
        assert_eq!(messages[0].notification_id, live.notification_id);
        assert_eq!(serde_json::to_value(&messages[0]).unwrap()["client_ref"], "ben-send",
            "{device}'s durable history must retain send identity after ACK loss");
        assert_eq!(messages[0].text, live.text);
        assert_eq!(messages[0].operator_label.as_deref(), Some("Ben"),
            "both people must see Ben's name on reload");
        assert_eq!(
            messages[0].state, live.state,
            "{device}'s receipt regressed on history"
        );
    }
    release_tx.send(()).unwrap();
    writer.join().unwrap();
    assert!(
        queue
            .queued_prompt(id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_none(),
        "reading a receipt must not claim supervisor consumption"
    );
    queue.mark_processed(id).unwrap();
    assert_eq!(daemon.live_operator_message(id).unwrap().unwrap().state, "acknowledged",
        "processed metadata alone cannot earn Delivered");
    daemon.queue_jobs.stamp(&root, id, "supervisor",
        super::super::prompt_queue_jobs::QueueStamp::TransportDelivered);
    daemon.queue_jobs.apply_completions();
    let updates = daemon.queue_jobs.take_operator_messages();
    assert_eq!(updates.len(), 1, "persisted transport publishes one live update");
    assert_eq!(updates[0].state, "delivered");
    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_some());
    for device in ["phone", "desktop"] {
        let crate::factory::DaemonMessage::ConversationHistory { messages, .. } = daemon
            .conversation_history_page(format!("delivered-{device}"), device, None, 20).unwrap()
        else { panic!("expected conversation history"); };
        assert_eq!(messages[0].state, updates[0].state,
            "{device}'s history must agree with actual supervisor transport");
    }
    // A recipient can read a queued send before daemon transport. That
    // stronger receipt must clear Queued on both devices and live views.
    for receipt_kind in ["read", "ack"] {
        let mut read_send = send.clone();
        if let super::super::delivery::CommanderControl::SendMessage { client_ref, .. } = &mut read_send {
            *client_ref = Some(format!("ben-{receipt_kind}"));
        }
        let Some(crate::factory::DaemonMessage::MessageQueued { notification_id: read_id, .. }) =
            daemon.dispatch_commander_control(read_send).await.unwrap()
        else { panic!("expected read-case receipt"); };
        daemon.conversation_history_page("watch-read".into(), "phone", None, 20).unwrap();
        let target = queue.queued_prompt(read_id).unwrap().unwrap().target;
        if receipt_kind == "read" {
            queue.poll_unseen_for_recipient(&target, Some("provision-test"), 20).unwrap();
            assert!(queue.message_delivery_report(read_id).unwrap().unwrap().recipient_receipt
                .is_some_and(cas_store::SurfacingSource::is_surfaced));
        } else {
            queue.ack(read_id).unwrap();
            assert!(queue.message_delivery_report(read_id).unwrap().unwrap()
                .confirmation_source.is_recipient_claim());
        }
        assert_eq!(daemon.live_operator_message(read_id).unwrap().unwrap().state, "delivered");
        let root_for_scan = root.clone();
        daemon.queue_jobs.submit_mirror_scan(move |state| {
            let queue = super::super::prompt_queue_jobs::job_thread_prompt_queue(&root_for_scan).unwrap();
            super::super::commander_mirror::scan_supervisor_replies(
                &root_for_scan, root_for_scan.parent().unwrap(), "provision-test", queue.as_ref(), &[], state,
            );
        });
        daemon.queue_jobs.apply_completions();
        let updates = daemon.queue_jobs.take_operator_messages();
        assert!(updates.iter().any(|message| message.notification_id == read_id && message.state == "delivered"),
            "a read must publish a live delivery-state update without a reply or page reload");
        for device in ["phone", "desktop"] {
            let crate::factory::DaemonMessage::ConversationHistory { messages, .. } = daemon
                .conversation_history_page(format!("read-{device}"), device, None, 20).unwrap()
            else { panic!("expected read history"); };
            assert_eq!(messages.iter().find(|message| message.notification_id == read_id).unwrap().state, "delivered");
        }
    }
}

// app-test #[tokio::test]
pub async fn cas_7bcb_operator_reply_backoff_caps_and_resets() {
    use crate::factory::daemon::WsConnection;
    use futures_util::{FutureExt, StreamExt};
    use std::{
        sync::{Arc, Mutex},
        time::Duration};
    use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let (sink, stream) = WebSocketStream::from_raw_socket(server, Role::Server, None)
        .await
        .split();
    let mut client = WebSocketStream::from_raw_socket(tcp, Role::Client, None).await;
    daemon.ws_clients.insert(
        0,
        WsConnection {
            sink,
            stream: stream.peekable(),
            pane_sizes: Default::default(),
            relay_trusted: true,
        },
    );
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let terminal = queue.record_terminal_operator_turn("provision-test", "Status?").unwrap();
    let send = |text| queue.enqueue_operator_message("commander:Alice@phone", "supervisor",
        text, Some("provision-test"), None, None, false, None,
        &cas_store::OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
            device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true }
    ).unwrap().id();
    let earlier = send("Also check CI");
    let latest = send("And tests");
    let payload = serde_json::json!({"schema_version":2,"kind":"answer","message":"pending reply",
        "summary":"reply","device_id":"*","reply_to":latest,"answered_ids":[terminal,earlier]});
    let id = queue
        .enqueue_with_session(
            "supervisor",
            "operator",
            &payload.to_string(),
            "provision-test",
        )
        .unwrap();
    // Completed supervisor mirrors persist the broadcast marker explicitly.
    queue.stamp_recipient_device(id, "*").unwrap();
    let reply = super::commander::read_operator_replies(
        &root,
        queue.as_ref(),
        "provision-test",
        false,
        &Default::default(),
    )
    .unwrap()
    .remove(0);
    let crate::factory::DaemonMessage::ConversationHistory { messages, .. } = daemon
        .conversation_history_page("earlier".into(), "phone", Some(id), 3).unwrap()
    else { panic!("expected older page") };
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|message| message.state == "replied"));
    let crate::factory::DaemonMessage::ConversationHistory { replies, .. } = daemon
        .conversation_history_page("latest".into(), "phone", None, 1).unwrap()
    else { panic!("expected reply page") };
    assert_eq!(replies[0].answered_ids, [terminal, earlier]);
    // Selection may finish after its Commander client disconnects.
    let disconnected = daemon.ws_clients.remove(&0).unwrap();
    daemon.forward_operator_replies(vec![reply.clone()]);
    daemon.queue_jobs.apply_completions();
    let returned = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(returned.stage, cas_store::DeliveryStage::Gated);
    assert!(returned.retry.next_attempt_at.is_some());
    assert_eq!(returned.retry.delivery_attempts, 0);
    daemon.ws_clients.insert(0, disconnected);
    let output = Arc::new(Mutex::new(Vec::new()));
    let sink = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || Capture(sink.clone()))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let log_count = || {
        String::from_utf8(output.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains("stage=\"operator_reply_forwarded\""))
            .count()
    };
    tokio::time::pause();
    daemon.forward_operator_replies(vec![reply.clone()]);
    daemon.flush_ws_client_output().await;
    let wire = client.next().await.unwrap().unwrap().into_data();
    let crate::factory::DaemonMessage::OperatorReply { reply_to, answered_ids, .. } =
        serde_json::from_slice(&wire).unwrap() else { panic!("expected live reply") };
    assert_eq!(reply_to, Some(latest));
    assert_eq!(answered_ids, [terminal, earlier]);
    assert_eq!(log_count(), 1);
    let forwarded = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(forwarded.retry.delivery_attempts, 1);
    assert!(forwarded.retry.next_attempt_at.is_some());
    // Independently specified intervals, including repeated capped retries.
    let mut attempts = 1;
    for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
        tokio::time::advance(Duration::from_millis(seconds * 1000 - 100)).await;
        daemon.forward_operator_replies(vec![reply.clone()]);
        assert_eq!(
            log_count(),
            attempts,
            "reply retried before {seconds}s deadline"
        );
        daemon.flush_ws_client_output().await;
        assert!(client.next().now_or_never().is_none());
        tokio::time::advance(Duration::from_millis(100)).await;
        daemon.forward_operator_replies(vec![reply.clone()]);
        daemon.flush_ws_client_output().await;
        assert!(client.next().await.unwrap().unwrap().is_binary());
        attempts += 1;
        assert_eq!(
            log_count(),
            attempts,
            "one log per scheduled backoff attempt"
        );
    }
    // A newly connected device asks for its first history page through the
    // existing hub socket. It must not inherit the offline device's delay.
    daemon
        .conversation_history_page("new-device".into(), "paired-device", None, 20)
        .unwrap();
    daemon.forward_operator_replies(vec![reply.clone()]);
    attempts += 1;
    assert_eq!(log_count(), attempts, "new device resets the pending retry");
    tokio::time::advance(Duration::from_secs(1)).await;
    daemon.forward_operator_replies(vec![reply.clone()]);
    attempts += 1;
    assert_eq!(
        log_count(),
        attempts,
        "reconnected device starts at one second"
    );
    // Broadcast replies accept any paired device. Use an addressed row
    // to check that a misrouted receipt cannot reset another row's retry.
    let other = queue
        .enqueue_with_session(
            "supervisor",
            "operator",
            &crate::supervisor_notices::operator_prompt("received reply", "reply").unwrap(),
            "provision-test",
        )
        .unwrap();
    queue.stamp_recipient_device(other, "paired-device").unwrap();
    daemon
        .acknowledge_operator_reply(other, "wrong-device")
        .unwrap_err();
    daemon.forward_operator_replies(vec![reply.clone()]);
    assert_eq!(
        log_count(),
        attempts,
        "invalid receipts cannot reset retries"
    );
    daemon
        .persist_operator_reply_receipt(other, "*")
        .unwrap_err();
    daemon.forward_operator_replies(vec![reply.clone()]);
    assert_eq!(
        log_count(),
        attempts,
        "invalid persistence receipt cannot reset retries"
    );
    // cas-59da: a row addressed to an away phone, viewed by this desktop.
    // The desktop's stored receipts leave the row pending, so they must not
    // clear its backoff (that re-forwarded it at the select-loop rate).
    let mut phone_payload: serde_json::Value = serde_json::from_str(
        &crate::supervisor_notices::operator_prompt("phone reply", "reply").unwrap(),
    )
    .unwrap();
    phone_payload["device_id"] = "phone".into();
    let addressed = queue
        .enqueue_with_session("supervisor", "operator", &phone_payload.to_string(), "provision-test")
        .unwrap();
    queue.stamp_recipient_device(addressed, "phone").unwrap();
    let cas_store::EnqueueIdempotentResult::Created(notice) = queue
        .enqueue_idempotent(
            "relay-watchdog", "operator", "notice", Some("provision-test"), None, None,
            "notice", Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
    else {
        panic!("expected a new notice");
    };
    queue.stamp_recipient_device(notice, "phone").unwrap();
    let addressed_reply = super::commander::read_operator_replies(
        &root, queue.as_ref(), "provision-test", false, &Default::default(),
    )
    .unwrap()
    .into_iter()
    .find(|row| row.queued.id == addressed)
    .unwrap();
    daemon.forward_operator_replies(vec![addressed_reply.clone()]);
    attempts += 1;
    daemon.persist_operator_reply_receipt(addressed, "paired-device").unwrap();
    daemon.persist_operator_notice_receipt(notice, "paired-device").unwrap();
    daemon.forward_operator_replies(vec![addressed_reply.clone()]);
    assert_eq!(log_count(), attempts, "non-addressee receipts keep the backoff");
    daemon.persist_operator_reply_receipt(addressed, "phone").unwrap();
    assert!(queue.queued_prompt(addressed).unwrap().unwrap().processed_at.is_some());
    assert!(
        !super::commander::read_operator_replies(&root, queue.as_ref(), "provision-test", false, &Default::default())
            .unwrap()
            .iter()
            .any(|row| row.queued.id == addressed),
        "the addressee's receipt closes the row: it is never forwarded again"
    );
    daemon
        .persist_operator_reply_receipt(other, "paired-device")
        .unwrap();
    daemon.forward_operator_replies(vec![reply.clone()]);
    attempts += 1;
    assert_eq!(
        log_count(),
        attempts,
        "valid receipt resets pending retries"
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    daemon.forward_operator_replies(vec![reply]);
    assert_eq!(log_count(), attempts + 1);
    assert!(
        queue
            .queued_prompt(other)
            .unwrap()
            .unwrap()
            .processed_at
            .is_some()
    );
    // An answer can commit after QueueSelect but before the saved batch is forwarded.
    let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "supervisor", target: "operator", factory_session: Some("provision-test"),
        prompt: r#"{"schema_version":2,"kind":"ask","message":"Proceed?","summary":"ask","device_id":"*"}"#,
        metadata: cas_store::OperatorTurnMetadata { kind: Some("ask"), ..Default::default() },
    }).unwrap().id();
    let saved = super::commander::read_operator_replies(
        &root, queue.as_ref(), "provision-test", false, &Default::default(),
    ).unwrap().into_iter().find(|row| row.queued.id == ask).unwrap();
    answer_ask(&root, "provision-test", ask, "Yes");
    let before = log_count();
    daemon.forward_operator_replies(vec![saved]);
    assert_eq!(log_count(), before, "a saved batch must skip an answered ask");
    // A receipt must survive the daemon pass spending its SQLite budget.
    let writer = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        daemon.handle_ws_message(0, crate::factory::ClientMessage::OperatorReplyPersisted {
            notification_id: id,
            device_id: "paired-device".into(),
        }).await;
    }
    writer.execute_batch("ROLLBACK").unwrap();
    assert!(super::super::store_worker::global().wait_idle(Duration::from_secs(5)));
    assert!(
        queue
            .queued_prompt(id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_some()
    );
    daemon.queue_jobs.apply_completions();
    let delivered = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(delivered.stage, cas_store::DeliveryStage::Delivered);
    assert!(delivered.retry.delivery_attempts > 0);
}

// app-test #[tokio::test]
pub async fn cas_5c2c_review_operator_fallback_is_consumed_and_acknowledged() {
    use crate::factory::daemon::WsConnection;
    use futures_util::StreamExt;
    use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_SESSION",
        "provision-test",
    )]);
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let (sink, stream) = WebSocketStream::from_raw_socket(server, Role::Server, None)
        .await
        .split();
    let _client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    daemon.ws_clients.insert(
        0,
        WsConnection {
            sink,
            stream: stream.peekable(),
            pane_sizes: Default::default(),
            relay_trusted: true,
        },
    );
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&Task::new("cas-ejected".into(), "Ejected".into()))
        .unwrap();
    assert!(matches!(
        super::super::lifecycle::enqueue_merge_queue_ejection_relay(
            &root,
            "cas-ejected",
            "",
            42,
            Some(7),
            "once",
            None, super::super::lifecycle::MergeQueueExit::default()
        ),
        super::super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. }
    ));
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    daemon.process_operator_replies(queue.as_ref()).unwrap();
    let rows = queue
        .conversation_history("provision-test", "*", None, 20)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        queue.message_delivery_report(rows[0].id).unwrap().unwrap().stage,
        DeliveryStage::Selected
    );
    assert!(
        queue
            .queued_prompt(rows[0].id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_none(),
        "consumer must select, not drop, the notice"
    );
    let payload: crate::factory::OperatorReplyPayload =
        serde_json::from_str(&rows[0].prompt).unwrap();
    assert!(payload.message.contains("cas-ejected"));
    daemon.acknowledge_operator_reply(rows[0].id, "*").unwrap();
    assert!(
        queue
            .queued_prompt(rows[0].id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_some()
    );
    let mut ending = cas_types::Agent::new_with_role(
        "ending".into(),
        "ending".into(),
        cas_types::AgentRole::Supervisor,
    );
    ending.factory_session = Some(daemon.session_name.clone());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&ending)
        .unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = Task::new("cas-orphan".into(), "Orphan".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.epic_verification_owner = Some(ending.id.clone());
    tasks.add(&epic).unwrap();
    crate::supervisor_notices::orphan_epics(&root, &ending).unwrap();
    daemon
        .shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    daemon.process_operator_replies(queue.as_ref()).unwrap();
    assert_eq!(
        queue
            .conversation_history("provision-test", "*", None, 20)
            .unwrap()
            .len(),
        1,
        "a shutting-down daemon leaves adoption to another daemon"
    );
    daemon
        .shutdown
        .store(false, std::sync::atomic::Ordering::SeqCst);
    daemon.process_operator_replies(queue.as_ref()).unwrap();
    let rows = queue
        .conversation_history("provision-test", "*", None, 20)
        .unwrap();
    assert_eq!(
        rows.len(),
        2,
        "a live daemon adopts the peerless orphan notice"
    );
    let orphan = rows
        .iter()
        .find(|row| row.prompt.contains("cas-orphan"))
        .unwrap();
    assert_eq!(
        queue.message_delivery_report(orphan.id).unwrap().unwrap().stage,
        DeliveryStage::Selected
    );
    assert!(
        queue
            .queued_prompt(orphan.id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_none()
    );
    daemon.acknowledge_operator_reply(orphan.id, "*").unwrap();
    assert!(
        queue
            .queued_prompt(orphan.id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_some()
    );
    let sq = crate::store::open_supervisor_queue_store(&root).unwrap();
    let broken = sq
        .notify(
            "operator",
            "supervisor_notice",
            "{",
            cas_store::NotificationPriority::High,
        )
        .unwrap();
    let valid = queue
        .enqueue_with_session(
            "supervisor",
            "operator",
            &crate::supervisor_notices::operator_prompt("ordinary reply", "reply").unwrap(),
            "provision-test",
        )
        .unwrap();
    daemon.process_operator_replies(queue.as_ref()).unwrap();
    assert_eq!(
        queue.message_delivery_report(valid).unwrap().unwrap().stage,
        DeliveryStage::Selected,
        "an adoption failure cannot block ordinary Commander replies"
    );
    sq.ack(broken).unwrap();
}

// app-test #[tokio::test]
pub async fn notice_receipt_frames_drain_only_the_attention_lane_after_reconnect() {
    use cas_store::QueueOrigin;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let payload = crate::supervisor_notices::operator_prompt("notice", "notice").unwrap();
    let cas_store::EnqueueIdempotentResult::Created(notice) = queue.enqueue_idempotent("relay-watchdog", "operator", &payload,
        Some("provision-test"), None, None, "notice-receipt", Some(&QueueOrigin::Daemon)).unwrap() else { panic!("expected a new notice"); };
    let reply = queue.enqueue_with_session("supervisor", "operator", &payload, "provision-test").unwrap();
    for id in [reply, notice, notice] {
        let frame = serde_json::from_value(serde_json::json!({ "OperatorNoticePersisted": {
            "notification_id": id, "device_id": "phone"
        }})).unwrap();
        daemon.handle_ws_message(0, frame).await;
    }
    let reconnected = crate::store::open_prompt_queue_store(&root).unwrap();
    assert_eq!(reconnected.peek_operator_replies("provision-test", 10).unwrap()
        .iter().map(|row| row.id).collect::<Vec<_>>(), vec![reply]);
    let row = reconnected.queued_prompt(notice).unwrap().unwrap();
    assert!(row.processed_at.is_some());
    assert!(row.acked_at.is_none(), "persistence is not an operator read");
}

/// cas-e829: a relay-watchdog alert reaches Commander as a notice that
/// names the relay it is about and whether that relay has since been
/// seen; a supervisor turn carries no notice.
// app-test #[test]
pub fn operator_notices_mark_daemon_alerts_and_follow_their_relay() {
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    cas_store::PromptQueueStore::init(&store).unwrap();
    let queue: &dyn cas_store::PromptQueueStore = &store;
    let payload = r#"{"schema_version":2,"reply_to":null,"message":"m","summary":"s","device_id":"*","kind":"blocker","attachments":[]}"#;
    let relay = queue
        .enqueue_with_session("lifecycle-wake:worker-died:9", "supervisor", "worker died", "acct-52")
        .unwrap();
    let cas_store::EnqueueIdempotentResult::Created(alert) = queue
        .enqueue_idempotent(
            "relay-watchdog",
            "operator",
            payload,
            Some("acct-52"),
            Some("s"),
            None,
            &format!("{}{relay}", cas_store::RELAY_OPERATOR_ESCALATION_DEDUPE_PREFIX),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
    else {
        panic!("alert not created");
    };
    let reply = queue
        .enqueue_urgent_with_outcome("supervisor", "operator", payload, Some("acct-52"), None, None, false, Some(&cas_store::QueueOrigin::Daemon))
        .unwrap()
        .id();
    let rows: Vec<_> = [alert, reply]
        .into_iter()
        .map(|id| queue.queued_prompt(id).unwrap().unwrap())
        .collect();
    let notices = super::commander::operator_notices(queue, "acct-52", &rows);
    assert_eq!(
        notices.get(&alert),
        Some(&crate::factory::OperatorNotice {
            source: "relay-watchdog".into(),
            subject: Some(relay),
            resolved: false,
        })
    );
    assert!(!notices.contains_key(&reply));
    queue.mark_transport_delivered(relay).unwrap();
    assert!(super::commander::operator_notices(queue, "acct-52", &rows)[&alert].resolved);
    let (_, replies) = super::commander::commander_history_turns(queue, rows, "acct-52", &notices).unwrap();
    assert_eq!(replies.iter().filter(|reply| reply.notice.is_some()).count(), 1);
}

/// cas-948d7: a secret request identical to one an earlier answer settled
/// never reaches the live rail, however long the session has run; a new
/// reason still does.
// app-test #[test]
pub fn cas_948d7_a_repeat_of_a_settled_secret_request_is_not_forwarded_live() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let request = |why: &str| {
        let payload = format!(
            r#"{{"schema_version":2,"reply_to":null,"message":"{why}","summary":"SOB_KEY","device_id":"*","kind":"secret","attachments":[]}}"#
        );
        queue.enqueue_with_session("supervisor", "operator", &payload, "factory-1").unwrap()
    };
    let forwarded = || -> Vec<i64> {
        super::commander::read_operator_replies(&root, queue.as_ref(), "factory-1", false, &Default::default())
            .unwrap()
            .into_iter()
            .map(|read| read.queued.id)
            .collect()
    };
    let first = request("Prod needs it.");
    assert_eq!(forwarded(), [first]);
    let attribution = crate::factory::protocol::MessageAttribution {
        device_id: Some("phone".into()),
        credential_id: Some("phone-credential".into()),
        device_label: Some("Ben's phone".into()),
        operator_label: Some("Ben".into()),
        controller_origin: None,
        request_id: None,
        scopes: vec!["message:send".into()],
        operator_verified: true,
    };
    super::super::delivery::enqueue_commander_message(
        &root, "factory-1", "supervisor", "Declined the secret SOB_KEY. Nothing was saved.",
        Some("Secret SOB_KEY declined"), false, Some(first), &attribution,
    )
    .unwrap();
    let repeat = request("Prod needs it.");
    let new_reason = request("Staging needs it too.");
    let rail = forwarded();
    assert!(rail.contains(&new_reason), "a new reason is a new request: {rail:?}");
    assert!(!rail.contains(&repeat), "the settled repeat never reaches the rail: {rail:?}");
    assert!(queue.queued_prompt(repeat).unwrap().unwrap().processed_at.is_some(), "and is not retried");
}

/// cas-55a4: an earlier-session row keeps the session it was written in,
/// and a row with no session never borrows the session asking for history.
// app-test #[test]
pub fn commander_history_turns_keep_each_rows_own_session() {
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    cas_store::PromptQueueStore::init(&store).unwrap();
    let reply = |message: &str| {
        format!(
            r#"{{"schema_version":2,"reply_to":null,"message":"{message}","summary":"","device_id":"*","kind":"status","attachments":[]}}"#
        )
    };
    let queue: &dyn cas_store::PromptQueueStore = &store;
    queue
        .enqueue_with_session("supervisor", "operator", &reply("old"), "acct-wise-lion-31")
        .unwrap();
    // A legacy row written before the store required a session
    // (cas-e829 refuses new ones), seeded directly.
    rusqlite::Connection::open(temp.path().join("cas.db"))
        .unwrap()
        .execute(
            "INSERT INTO prompt_queue (source, target, prompt, created_at)
                 VALUES ('relay-watchdog', 'operator', ?1, ?2)",
            rusqlite::params![reply("unbound"), chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
    queue
        .record_terminal_operator_turn("acct-wise-lion-31", "typed")
        .unwrap();
    let mut rows = queue
        .earlier_session_history("acct-rapid-gazelle-52", "phone", 10)
        .unwrap();
    rows.reverse();
    let (messages, replies) =
        super::commander::commander_history_turns(queue, rows, "", &std::collections::HashMap::new()).unwrap();
    assert_eq!(
        replies
            .iter()
            .map(|reply| (reply.message.as_str(), reply.session.as_str()))
            .collect::<Vec<_>>(),
        vec![("old", "acct-wise-lion-31"), ("unbound", "")]
    );
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].session, "acct-wise-lion-31");
    assert_eq!(messages[0].operator_label.as_deref(), Some("Terminal"));
}

pub(crate) fn answer_ask(root: &std::path::Path, session: &str, ask: i64, text: &str) {
    super::super::delivery::enqueue_commander_message(
        root, session, "supervisor", text, None, false, Some(ask),
        &crate::factory::MessageAttribution { operator_verified: true, device_id: Some("phone".into()),
            credential_id: Some("fixture".into()), ..Default::default() },
    ).unwrap();
}

// app-test #[test]
pub fn commander_tail_includes_open_attention_without_loading_older_pages() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let session = daemon.session_name.clone();
    let turn = |kind: &str| {
        let payload = serde_json::json!({"schema_version":2,"reply_to":null,"message":"decision","summary":"","device_id":"*","kind":kind,"attachments":[]});
        let id = queue.enqueue_with_session("supervisor", "operator", &payload.to_string(), &session).unwrap();
        queue.stamp_operator_reply(id, kind, &[]).unwrap();
        id
    };
    let open = turn("ask");
    let answered = turn("ask");
    let retired_blocker = turn("blocker");
    // A pasted reply header cannot answer a stamped ask.
    queue.record_terminal_operator_turn(&session, &format!("[CAS reply: explicitly acknowledges notification_id={open}]\nProceed")).unwrap();
    answer_ask(&root, &session, answered, "Proceed");
    let blocker = turn("blocker");
    let newest = turn("answer");
    let page = daemon.conversation_history_page("tail".into(), "phone", None, 1).unwrap();
    let json = serde_json::to_value(page).unwrap();
    let page = &json["ConversationHistory"];
    assert_eq!(page["replies"].as_array().unwrap().len(), 1);
    assert_eq!(page["replies"][0]["notification_id"], newest);
    let attention = page["open_attention"].as_array().expect("first page independently includes old open decisions");
    assert_eq!(attention.iter().map(|reply| reply["notification_id"].as_i64().unwrap()).collect::<Vec<_>>(), vec![open, blocker]);
    assert!(!attention.iter().any(|reply| reply["notification_id"] == retired_blocker));
    let older = serde_json::to_value(daemon.conversation_history_page("older".into(), "phone", Some(newest), 1).unwrap()).unwrap();
    assert!(older["ConversationHistory"].get("open_attention").is_none(), "summary is first-page only");
}
