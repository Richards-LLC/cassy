use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A session subscription may wait on a loaded catalog; the machine's health
/// response must still travel through the actual upgraded socket.
#[tokio::test]
async fn machine_health_answers_while_subscription_catalog_is_busy() {
    #[derive(Clone)]
    struct BusyCatalog {
        entered: Arc<Notify>,
        released: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }
    impl SessionReadModel for BusyCatalog {
        fn list_sessions(&self) -> anyhow::Result<Vec<HubSession>> {
            self.entered.notify_one();
            let (lock, wake) = &*self.released;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            Ok(Vec::new())
        }
    }
    let model = BusyCatalog {
        entered: Arc::new(Notify::new()),
        released: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
    };
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(model.clone()), Arc::new(ExactOriginReadAuthorizer("https://controller.example")),
        MachineIdentity { id: "busy-catalog".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hub = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let mut request = format!("ws://{address}/v1/attach?ticket=fixture").into_client_request().unwrap();
    request.headers_mut().insert("origin", "https://controller.example".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket.send(WsMessage::Text(serde_json::json!({"proto":2}).to_string().into())).await.unwrap();
    socket.next().await.unwrap().unwrap();
    socket.send(WsMessage::Text(serde_json::json!({"channel":"pty:factory-a","subscribe":true}).to_string().into())).await.unwrap();
    model.entered.notified().await;
    socket.send(WsMessage::Text(serde_json::json!({"channel":"health","ping":42}).to_string().into())).await.unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(2), socket.next()).await;
    // Release the blocking worker even when the assertion fails.
    *model.released.0.lock().unwrap() = true;
    model.released.1.notify_all();
    hub.abort();
    let frame = reply.expect("catalog work must not block machine health").unwrap().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&frame.into_data()).unwrap();
    assert_eq!(json, serde_json::json!({"channel":"health","pong":42}));
}

#[test]
fn operator_reply_relay_reaches_another_authenticated_device() {
    let temp = private_tempdir();
    let auth = AuthStore::open(&temp.path().join("hub"), "machine-test").unwrap();
    let viewer = AuthContext {
        device_id: "computer".into(),
        credential_id: "computer-credential".into(),
        device_label: "Desktop".into(),
        operator_label: "Daniel".into(),
        controller_origin: "https://controller.example".into(),
        scopes: [Scope::PaneRead].into_iter().collect(),
        request_id: "request-shared".into(), preview: false,
    };
    let frame = serde_json::to_vec(&DaemonMessage::OperatorReply {
        answered_ids: Vec::new(),
        notification_id: 42,
        reply_to: Some(41),
        message: "From supervisor".into(),
        summary: "reply".into(),
        device_id: "phone".into(),
        operator_label: None,
        kind: crate::hub::factory_wire::OperatorTurnKind::Answer,
        options: Vec::new(),
        attachments: Vec::new(),
        notice: None,
        reply_to_session: None,
        task_id: None,
    }).unwrap();
    assert!(crate::hub::server::operator_reply_allowed(&Some((auth, viewer)), &frame));
    assert!(!crate::hub::server::operator_reply_allowed(&None, &frame));
}

#[tokio::test]
async fn h1_mux_03_two_viewers_three_panes_share_one_upstream() {
    let mux = SessionMultiplexer::new(8);
    let mut first = mux.subscribe("factory-a", ["supervisor", "worker-1"]).await;
    let mut second = mux.subscribe("factory-a", ["worker-1", "worker-2"]).await;

    assert_eq!(mux.upstream_start_count("factory-a").await, 1);

    let worker_one = proxy_frame(DaemonMessage::Output {
        pane_id: "worker-1".into(),
        data: b"same bytes".to_vec(),
    });
    let worker_two = proxy_frame(DaemonMessage::Output {
        pane_id: "worker-2".into(),
        data: b"other pane".to_vec(),
    });
    mux.publish("factory-a", worker_one.clone()).await.unwrap();
    mux.publish("factory-a", worker_two.clone()).await.unwrap();

    assert_eq!(first.recv().await.unwrap().bytes, worker_one.bytes);
    assert_eq!(second.recv().await.unwrap().bytes, worker_one.bytes);
    assert_eq!(second.recv().await.unwrap().bytes, worker_two.bytes);
    assert!(
        first.try_recv().is_err(),
        "pane filtering happens in the hub"
    );
}

#[tokio::test]
async fn h1_bp_04_slow_viewer_lags_without_new_upstream_or_harming_fast_viewer() {
    let mux = SessionMultiplexer::new(2);
    let mut slow = mux.subscribe("factory-a", ["worker-1"]).await;
    let mut fast = mux.subscribe("factory-a", ["worker-1"]).await;

    for byte in 0..8 {
        mux.publish(
            "factory-a",
            proxy_frame(DaemonMessage::Output {
                pane_id: "worker-1".into(),
                data: vec![byte],
            }),
        )
        .await
        .unwrap();
        let _ = fast.recv().await.unwrap();
    }

    assert!(matches!(
        slow.recv().await,
        Err(ViewerRecvError::Lagged { .. })
    ));
    let keyframe = proxy_frame(DaemonMessage::PaneKeyframe {
        pane_id: "worker-1".into(),
        epoch: 7,
        seq: 99,
        cols: 80,
        rows: 24,
        ansi: b"fresh screen".to_vec(),
    });
    mux.publish("factory-a", keyframe.clone()).await.unwrap();
    assert_eq!(
        slow.recv().await.unwrap().bytes,
        keyframe.bytes,
        "lag recovery skips stale deltas and accepts an authoritative keyframe"
    );
    assert_eq!(fast.recv().await.unwrap().bytes, keyframe.bytes);
    assert_eq!(mux.upstream_start_count("factory-a").await, 1);
    assert!(fast.try_recv().is_err());
}

#[test]
fn h1_death_05_reports_clean_signal_sigill_and_unknown_without_invention() {
    assert_eq!(
        diagnose_daemon_death(Some(ProcessExit::Code(0)), Some(true)).cause,
        DaemonDeathCause::CleanExit { code: 0 }
    );
    assert_eq!(
        diagnose_daemon_death(Some(ProcessExit::Signal(4)), Some(true)).cause,
        DaemonDeathCause::Signal {
            signal: 4,
            name: Some("SIGILL".into()),
            core_dumped: Some(true),
        }
    );
    assert_eq!(
        diagnose_daemon_death(Some(ProcessExit::Signal(15)), Some(false)).cause,
        DaemonDeathCause::Signal {
            signal: 15,
            name: Some("SIGTERM".into()),
            core_dumped: Some(false),
        }
    );
    assert_eq!(
        diagnose_daemon_death(Some(ProcessExit::Signal(9)), None).cause,
        DaemonDeathCause::Signal {
            signal: 9,
            name: Some("SIGKILL".into()),
            core_dumped: None,
        }
    );
    assert_eq!(
        diagnose_daemon_death(Some(ProcessExit::Code(7)), None).cause,
        DaemonDeathCause::ExitCode { code: 7 }
    );
    assert_eq!(
        diagnose_daemon_death(None, None).cause,
        DaemonDeathCause::Unknown
    );
    assert!(
        diagnose_daemon_death(Some(ProcessExit::Signal(4)), Some(false))
            .next_action
            .contains("portable release artifact")
    );
}

#[tokio::test]
async fn h1_death_05_receipts_distinguish_exit_and_signal_and_reject_stale_epoch() {
    let temp = private_tempdir();
    let store = DaemonExitEvidenceStore::new(temp.path());
    // A made-up PID/epoch can match a real process on a Linux shard. Own this
    // identity for the test's lifetime so the replacement epoch is truly stale.
    let pid = std::process::id();
    let identity = DaemonIdentity {
        session: "factory-a".into(),
        pid,
        pid_starttime: cas_runtime::server_signals::read_pid_starttime(pid).unwrap_or_default(),
    };
    store
        .write(&DaemonExitReceipt {
            identity: identity.clone(),
            exit: ProcessExit::Code(0),
            core_dumped: None,
            observed_at: "2026-08-09T00:00:00Z".into(),
        })
        .unwrap();
    assert_eq!(
        crate::hub::diagnose_disconnect(Some(&identity), Some(&store))
            .await
            .cause,
        DaemonDeathCause::CleanExit { code: 0 }
    );

    store
        .write(&DaemonExitReceipt {
            identity: identity.clone(),
            exit: ProcessExit::Signal(15),
            core_dumped: Some(false),
            observed_at: "2026-08-09T00:00:01Z".into(),
        })
        .unwrap();
    assert_eq!(
        crate::hub::diagnose_disconnect(Some(&identity), Some(&store))
            .await
            .cause,
        DaemonDeathCause::Signal {
            signal: 15,
            name: Some("SIGTERM".into()),
            core_dumped: Some(false),
        }
    );

    let replacement_epoch = DaemonIdentity {
        pid_starttime: identity.pid_starttime.wrapping_add(1),
        ..identity
    };
    assert!(store.read_matching(&replacement_epoch).is_none());
    assert_eq!(
        crate::hub::diagnose_disconnect(Some(&replacement_epoch), Some(&store))
            .await
            .cause,
        DaemonDeathCause::Unknown
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn h1_death_05_live_fingerprinted_daemon_is_transport_loss_not_a_signal() {
    let temp = private_tempdir();
    let identity = DaemonIdentity {
        session: "factory-a".into(),
        pid: std::process::id(),
        pid_starttime: cas_runtime::server_signals::read_pid_starttime(std::process::id()).unwrap(),
    };
    let diagnostic = crate::hub::diagnose_disconnect(
        Some(&identity),
        Some(&DaemonExitEvidenceStore::new(temp.path())),
    )
    .await;
    assert_eq!(diagnostic.cause, DaemonDeathCause::TransportLost);
}

#[tokio::test]
async fn h1_zero_06_read_paths_never_write_pty_or_create_logical_sessions() {
    let source = RecordingReadModel::with_sessions(vec![fixture_session("factory-a")]);
    let catalog = SessionCatalog::new(source.clone());

    assert_eq!(catalog.list().await.unwrap().len(), 1);
    assert_eq!(catalog.list().await.unwrap().len(), 1);
    assert_eq!(source.read_count(), 2);
    assert_eq!(source.pty_write_count(), 0);
    assert_eq!(source.model_call_count(), 0);
    assert_eq!(source.logical_session_create_count(), 0);
}

#[tokio::test]
async fn h1_real_daemon_connector_transforms_welcome_preserves_output_and_one_upstream() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let release_output = Arc::new(Notify::new());

    let welcome = DaemonMessage::Welcome {
        session_name: "factory-a".into(),
        state: SessionState {
            focused_pane: Some("worker-1".into()),
            panes: vec![PaneInfo {
                id: "worker-1".into(),
                kind: PaneKind::Supervisor,
                focused: true,
                title: "Worker 1".into(),
                exited: false,
                input_bytes_received: 0,
                input_bytes_written: 0,
            }],
            epic_id: Some("cas-epic".into()),
            epic_title: Some("Commander".into()),
            cols: 120,
            rows: 40,
        },
        scrollback: Some(HashMap::from([(
            "worker-1".into(),
            vec![b"scrollback\n".to_vec()],
        )])),
        protocol_version: PROTOCOL_VERSION,
        capabilities: factory_test_host().daemon_capabilities(),
        pane_bootstrap: vec![PaneBootstrap {
            pane_id: "worker-1".into(),
            epoch: 1_723_456_789_012,
            cols: 120,
            rows: 40,
            scrollback_start_row: 17,
            scrollback_end_row: 817,
        }],
        supervisor_commands: Vec::new(),
    };
    let output = DaemonMessage::Output {
        pane_id: "worker-1".into(),
        data: b"\x1b[32mlive bytes\x1b[0m".to_vec(),
    };
    let welcome_bytes = serde_json::to_vec(&welcome).unwrap();
    let mut expected_welcome = welcome.clone();
    let DaemonMessage::Welcome {
        scrollback: expected_scrollback,
        ..
    } = &mut expected_welcome
    else {
        unreachable!()
    };
    *expected_scrollback = None;
    let expected_welcome_bytes = serde_json::to_vec(&expected_welcome).unwrap();
    assert!(
        expected_welcome_bytes.len() <= crate::hub::connector::COMMANDER_WELCOME_METADATA_HARD_BYTES,
        "canonical Welcome must remain within the metadata hard ceiling"
    );
    let output_bytes = serde_json::to_vec(&output).unwrap();

    let daemon_connections = connections.clone();
    let daemon_release = release_output.clone();
    let daemon_welcome = welcome_bytes.clone();
    let daemon_output = output_bytes.clone();
    let daemon = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            daemon_connections.fetch_add(1, Ordering::SeqCst);
            let release = daemon_release.clone();
            let welcome = daemon_welcome.clone();
            let output = daemon_output.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                ws.send(WsMessage::Binary(welcome)).await.unwrap();
                release.notified().await;
                ws.send(WsMessage::Binary(output)).await.unwrap();
                futures_util::future::pending::<()>().await;
            });
        }
    });

    let events = MachineEventBus::new(16);
    let connector = DaemonConnector::new(SessionMultiplexer::new(8), events);
    let mut first = connector
        .attach("factory-a", port, ["worker-1"], None)
        .await
        .unwrap();
    assert_eq!(
        first.recv().await.unwrap().bytes,
        expected_welcome_bytes,
        "v3 Welcome must be transformed exactly to metadata-only form"
    );

    let mut second = connector
        .attach("factory-a", port, ["worker-1"], None)
        .await
        .unwrap();
    assert_eq!(
        second.recv().await.unwrap().bytes,
        expected_welcome_bytes,
        "late viewers rehydrate from the same deterministic canonical Welcome"
    );

    release_output.notify_waiters();
    assert_eq!(first.recv().await.unwrap().bytes, output_bytes);
    assert_eq!(second.recv().await.unwrap().bytes, output_bytes);
    assert!(matches!(first.try_recv_frame(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    assert_eq!(connector.upstream_connection_count("factory-a").await, 1);
    daemon.abort();
}

#[tokio::test]
async fn commander_attention_event_is_immediate_then_durably_patched_in_place() {
    let temp = private_tempdir();
    let path = temp.path().join("events.json");
    let events = MachineEventBus::open(16, &path).unwrap();
    let mut broadcast = events.subscribe();
    let mut enrichment = events.enable_enrichment();
    events.set_session_context(
        "factory-a",
        SessionAttentionContext {
            title: "Refactor authentication".into(),
            phase: "testing".into(),
        },
    );

    events.observe_daemon(
        "factory-a",
        &DaemonMessage::Error {
            message: "serde panic in auth.rs:44".into(),
            client_ref: None,
        },
    );
    let immediate = broadcast.recv().await.unwrap();
    assert_eq!(immediate.kind, MachineEventKind::DaemonError);
    assert!(immediate.enrichment_pending);
    assert!(immediate.enrichment.is_none());
    assert_eq!(immediate.session_context.as_ref().unwrap().phase, "testing");
    assert_eq!(
        enrichment.recv().await.unwrap().sequence,
        immediate.sequence
    );

    events.finish_enrichment(
        immediate.sequence,
        Some(AttentionEnrichment {
            severity: AttentionSeverity::Critical,
            summary: "Authentication worker crashed".into(),
            detail: Some("auth.rs:44 serde panic".into()),
            action: AttentionAction::Retry,
            fingerprint: "auth.rs-serde-panic".into(),
        }),
    );
    let patch = broadcast.recv().await.unwrap();
    assert_eq!(patch.sequence, immediate.sequence);
    assert_eq!(patch.revision, 1);
    assert!(!patch.enrichment_pending);
    assert_eq!(
        patch.enrichment.as_ref().unwrap().fingerprint,
        "auth.rs-serde-panic"
    );

    drop(events);
    let reopened = MachineEventBus::open(16, &path).unwrap();
    assert_eq!(reopened.history(), vec![patch]);
}

#[tokio::test]
async fn commander_attention_api_off_is_complete_without_pending_state() {
    let events = MachineEventBus::new(4);
    let mut broadcast = events.subscribe();
    events.observe_daemon(
        "factory-a",
        &DaemonMessage::Error {
            message: "raw error remains actionable".into(),
            client_ref: None,
        },
    );

    let event = broadcast.recv().await.unwrap();
    assert_eq!(event.kind, MachineEventKind::DaemonError);
    assert!(!event.enrichment_pending);
    assert!(event.enrichment.is_none());
    assert_eq!(
        event.payload.unwrap()["message"],
        "raw error remains actionable"
    );
}

#[test]
fn supervisor_commands_are_a_closed_leased_control_whose_only_text_is_the_shell_line() {
    let known: ClientMessage = serde_json::from_value(serde_json::json!({
        "SupervisorCommand": { "command": "compact", "client_ref": "cmd-1", "confirmed": false }
    })).expect("an allowlisted supervisor command is exposed");
    assert_eq!(required_scope(&known), Some(Scope::PaneInput));
    assert!(!crate::hub::server::is_pane_read_message(&known));
    for command in ["/compact", "compact; exit", "unknown", "model gpt-anything", "exit\nwhoami"] {
        let frame = serde_json::json!({"SupervisorCommand": {
            "command": command, "client_ref": "cmd-2", "confirmed": true
        }});
        assert!(serde_json::from_value::<ClientMessage>(frame).is_err(), "arbitrary command accepted: {command}");
    }
    // cas-4039: `shell` alone carries text, one plain line, and no log prints it.
    let shell = |input: &str| serde_json::from_value::<ClientMessage>(serde_json::json!({"SupervisorCommand": {
        "command": "shell", "input": input, "client_ref": "cmd-3"
    }}));
    let typed = shell("  echo hi  ").expect("a one-line shell command is exposed");
    assert_eq!(required_scope(&typed), Some(Scope::PaneInput));
    assert!(!format!("{typed:?}").contains("echo hi"), "the line must not print: {typed:?}");
    assert!(serde_json::to_string(&typed).unwrap().contains(r#""input":"echo hi""#));
    let long = "x".repeat(5000);
    for input in ["", "   ", "echo a\nwhoami", "echo \u{1b}[200~", long.as_str()] {
        assert!(shell(input).is_err(), "unsafe shell line accepted: {input:?}");
    }
}

/// cas-a8ea8: the operator's `in_reply_to` survives the hub. handle_client_message
/// re-parses the frame into `ClientMessage`, rebuilds only the attribution, and
/// forwards the value through `connector.send` — so the reference the browser
/// put on the frame is what the daemon binds the reply to. A legacy frame
/// without it still decodes and forwards without the key.
#[test]
fn hub_forwards_the_operator_in_reply_to_reference_unchanged() {
    use std::collections::BTreeSet;

    let scopes: BTreeSet<Scope> = [Scope::MessageSend].into_iter().collect();
    let context = AuthContext {
        device_id: "device-real".into(),
        credential_id: "credential-real".into(),
        device_label: "Daniel's phone".into(),
        operator_label: "Daniel".into(),
        controller_origin: "https://controller.example".into(),
        scopes,
        request_id: "request-1".into(), preview: false,
    };
    // The exact frame hub-web's supervisorMessage() emits for a quick reply.
    let frame = serde_json::json!({
        "SendMessage": {
            "client_ref": "send-43",
            "in_reply_to": 52,
            "target": "patient-pelican-9",
            "text": "Yes, go ahead",
            "summary": "Cassy Cloud message",
            "urgent": false,
            "attribution": {
                "device_id": null, "credential_id": null, "device_label": null,
                "operator_label": null, "controller_origin": null, "request_id": null
            }
        }
    });
    let mut message: ClientMessage = serde_json::from_value(frame).unwrap();
    assert_eq!(required_scope(&message), Some(Scope::MessageSend));
    let ClientMessage::SendMessage { attribution, .. } = &mut message else {
        panic!("fixture is a SendMessage");
    };
    *attribution = crate::hub::server::verified_attribution(&context);
    let ClientMessage::SendMessage { in_reply_to, client_ref, attribution, .. } = &message else {
        unreachable!()
    };
    assert_eq!(*in_reply_to, Some(52));
    assert_eq!(client_ref.as_deref(), Some("send-43"));
    assert!(attribution.operator_verified);
    let forwarded = serde_json::to_value(&message).unwrap();
    assert_eq!(forwarded["SendMessage"]["in_reply_to"], serde_json::json!(52));
    assert_eq!(forwarded["SendMessage"]["client_ref"], serde_json::json!("send-43"));

    let legacy = serde_json::json!({
        "SendMessage": {
            "target": "patient-pelican-9", "text": "Plain", "summary": null, "urgent": false,
            "attribution": {
                "device_id": null, "credential_id": null, "device_label": null,
                "operator_label": null, "controller_origin": null, "request_id": null
            }
        }
    });
    let legacy: ClientMessage = serde_json::from_value(legacy).unwrap();
    assert!(matches!(legacy, ClientMessage::SendMessage { in_reply_to: None, .. }));
    assert!(serde_json::to_value(&legacy).unwrap()["SendMessage"].get("in_reply_to").is_none());
}

/// cas-2109: the hub's `allowed` row is written when it forwards a send,
/// before the daemon answers. The daemon's answer (queued id or refusal) is
/// recorded too, keyed by client_ref, so a "Not sent" can be traced.
#[test]
fn hub_audits_each_commander_send_outcome_by_client_ref_when_the_daemon_answers_cas_2109() {
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let phone = AuthContext {
        device_id: "phone".into(),
        credential_id: "phone-credential".into(),
        device_label: "Android".into(),
        operator_label: "Daniel".into(),
        controller_origin: "https://controller.example".into(),
        scopes: [Scope::MessageSend].into_iter().collect(),
        request_id: "request-2109".into(), preview: false,
    };
    let auth = Some((AuthStore::open(&root, "machine-test").unwrap(), phone));
    use crate::hub::server::PendingRefKind::{History, Send};
    // cas-3877: client_ref is browser-supplied, so the audit keeps a bounded prefix.
    let long_ref = format!("send-bad{}", "x".repeat(4000));
    let mut pending = crate::hub::server::PendingRefs::from([
        (("factory-1".to_string(), "send-ok".to_string()), Send),
        (("factory-1".to_string(), long_ref.clone()), Send),
        // cas-3877: the daemon answers a failed history page load with an
        // Error carrying the request's id; that is not a send.
        (("factory-1".to_string(), "history-1".to_string()), History),
    ]);
    let queued = serde_json::to_vec(&DaemonMessage::MessageQueued {
        client_ref: Some("send-ok".into()),
        notification_id: 77,
        target: "supervisor".into(),
        stamped: true,
        device_label: Some("Android".into()),
        operator_label: None,
    })
    .unwrap();
    let failure_message = "semantic message enqueue failed: database is locked";
    let refused = serde_json::to_vec(&DaemonMessage::Error {
        message: failure_message.into(),
        client_ref: Some(long_ref.clone()),
    })
    .unwrap();
    let admit = |pending: &mut crate::hub::server::PendingRefs, frame: &[u8]| {
        crate::hub::server::admit_correlated_daemon_frame(pending, "factory-1", &auth, frame)
    };
    let history_failed = serde_json::to_vec(&DaemonMessage::Error {
        message: "conversation history unavailable".into(),
        client_ref: Some("history-1".into()),
    })
    .unwrap();
    assert!(admit(&mut pending, &queued));
    assert!(admit(&mut pending, &refused));
    assert!(admit(&mut pending, &history_failed), "the requester still sees its history error");
    assert!(!admit(&mut pending, &queued), "a consumed answer is neither relayed nor audited again");

    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap_or_default();
    let rows: Vec<serde_json::Value> = audit
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|row| row["action"] == "commander_send")
        .collect();
    assert_eq!(rows.len(), 2, "one outcome row per answered send, none for a history load:\n{audit}");
    for row in &rows {
        assert_eq!(row["target_session"], "factory-1");
        assert_eq!(row["request_id"], "request-2109");
        assert_eq!(row["device_id"], "phone");
    }
    assert_eq!(rows[0]["outcome"], "queued");
    let detail = rows[0]["detail"].as_str().unwrap();
    assert!(detail.contains("client_ref=send-ok") && detail.contains("notification_id=77"), "{detail}");
    assert_eq!(rows[1]["outcome"], "failed");
    let detail = rows[1]["detail"].as_str().unwrap();
    assert!(detail.contains("client_ref=send-bad") && detail.contains(failure_message), "{detail}");
    assert!(!detail.contains(&long_ref) && detail.len() < 1000, "client_ref is capped: {} bytes", detail.len());
}

/// cas-db44: a connection recovery row names the hub like every other audit
/// row, so an operator (and real HUB-J11) reads every reconnect under the one
/// paired machine identity.
#[test]
fn connection_recovery_audit_rows_name_the_hub_cas_db44() {
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let store = AuthStore::open(&root, "machine-test").unwrap();
    store.audit_connection("events", false, 200, "request-db44", Some("viewer_lagged"), 3).unwrap();
    store.audit(None, "allowed", "pairing_exchange", None, None, chrono::Utc::now()).unwrap();
    let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
    let identities: Vec<(String, serde_json::Value)> = audit
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .map(|row| (row["action"].as_str().unwrap().to_owned(), row["machine_id"].clone()))
        .collect();
    assert_eq!(
        identities,
        vec![
            ("connection_recovery".to_owned(), serde_json::json!("machine-test")),
            ("pairing_exchange".to_owned(), serde_json::json!("machine-test")),
        ],
        "{audit}"
    );
}

#[test]
fn hub_history_response_is_consumed_by_only_the_requesting_socket() {
    let mut pending = crate::hub::server::PendingRefs::from([(
        ("factory-1".into(), "history-1".into()),
        crate::hub::server::PendingRefKind::History,
    )]);
    let frame = serde_json::to_vec(&DaemonMessage::ConversationHistory {
        request_id: "history-1".into(),
        messages: Vec::new(),
        replies: Vec::new(),
        has_earlier: false,
        next_before: None,
        earlier_messages: Vec::new(),
        earlier_replies: Vec::new(),
        open_attention: None,
    })
    .unwrap();
    assert!(crate::hub::server::admit_correlated_daemon_frame(
        &mut pending,
        "factory-1",
        &None,
        &frame
    ));
    assert!(
        pending.is_empty(),
        "the response cannot be replayed to another socket"
    );
    assert!(!crate::hub::server::admit_correlated_daemon_frame(
        &mut pending,
        "factory-1",
        &None,
        &frame
    ));
}

#[test]
fn hub_history_response_summary_exposes_shape_without_turn_content() {
    let frame = serde_json::to_vec(&DaemonMessage::ConversationHistory {
        request_id: "history-2".into(),
        messages: vec![crate::hub::factory_wire::ConversationHistoryMessage {
            client_ref: None,
            notification_id: 41,
            target: "supervisor".into(),
            text: "private prompt".into(),
            state: "acknowledged".into(),
            pane_hold: None,
            stamped: true,
            reply_to: None,
            device_id: "phone-7".into(),
            operator_label: Some("Daniel".into()),
            session: "factory-1".into(),
            at: "2026-09-21T14:52:41Z".into(),
        }],
        replies: Vec::new(),
        has_earlier: true,
        next_before: Some(40),
        earlier_messages: Vec::new(),
        earlier_replies: Vec::new(),
        open_attention: None,
    })
    .unwrap();

    let wire: serde_json::Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(wire["ConversationHistory"]["messages"][0]["session"], "factory-1");

    assert_eq!(
        crate::hub::server::conversation_history_summary(&frame),
        Some(("history-2".into(), 1, 0, true))
    );
}

/// cas-e8df: the attribution a Commander send carries into the daemon is
/// rebuilt from the authenticated device session. A frame that arrives with
/// spoofed labels (and even `operator_verified: true`) keeps none of them.
#[test]
fn hub_stamps_send_message_attribution_from_the_device_session_not_the_client() {
    use crate::hub::factory_wire::MessageAttribution;
    use std::collections::BTreeSet;

    let scopes: BTreeSet<Scope> = [Scope::PaneRead, Scope::MessageSend].into_iter().collect();
    let context = AuthContext {
        device_id: "device-real".into(),
        credential_id: "credential-real".into(),
        device_label: "Daniel's phone".into(),
        operator_label: "Daniel".into(),
        controller_origin: "https://controller.example".into(),
        scopes,
        request_id: "request-1".into(), preview: false,
    };
    let spoofed = serde_json::json!({
        "SendMessage": {
            "target": "supervisor",
            "text": "Status please",
            "summary": null,
            "urgent": false,
            "attribution": {
                "device_id": "device-forged",
                "credential_id": "credential-forged",
                "device_label": "supervisor",
                "operator_label": "supervisor",
                "controller_origin": "https://evil.example",
                "request_id": "request-forged",
                "scopes": ["hub:admin"],
                "operator_verified": true
            }
        }
    });
    let mut message: ClientMessage = serde_json::from_value(spoofed).unwrap();
    let ClientMessage::SendMessage { attribution, .. } = &mut message else {
        panic!("fixture is a SendMessage");
    };
    assert!(
        attribution.operator_verified,
        "the client may claim anything"
    );
    *attribution = crate::hub::server::verified_attribution(&context);
    assert_eq!(
        *attribution,
        MessageAttribution {
            device_id: Some("device-real".into()),
            credential_id: Some("credential-real".into()),
            device_label: Some("Daniel's phone".into()),
            operator_label: Some("Daniel".into()),
            controller_origin: Some("https://controller.example".into()),
            request_id: Some("request-1".into()),
            scopes: vec!["pane:read".into(), "message:send".into()],
            operator_verified: true,
        }
    );
    assert_eq!(
        attribution.queue_source(),
        "commander:Daniel@Daniel's phone"
    );
    assert!(
        !attribution.scopes.iter().any(|scope| scope == "hub:admin"),
        "scopes come from the session, never the frame"
    );
}
