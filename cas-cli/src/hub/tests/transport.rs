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

#[tokio::test]
async fn h1_real_daemon_connector_transforms_welcome_preserves_output_and_one_upstream() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let release_output = Arc::new(Notify::new());

    let welcome = DaemonMessage::Welcome {
        session_name: "factory-a".into(),
        state: SessionState {
            queued_reload_reason: None,
            queued_reload_requires_restart: false,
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
