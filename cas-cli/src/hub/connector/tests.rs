use super::*;
use crate::hub::{MachineEventBus, SessionMultiplexer};
use crate::hub::factory_hooks::{factory_host, factory_test_host};
use crate::hub::factory_wire::{ClientMessage, DaemonMessage, PaneInfo, PaneKind, SessionState};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

/// Reexec can rotate the daemon token after the hub reads it but before
/// the inherited listener accepts the handshake (cas-ef33).
#[tokio::test]
async fn relay_rotation_during_connect_retries_without_losing_operator_trust_cas_ef33() {
    use tokio_tungstenite::tungstenite::Error;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap().join("hub");
    let old = factory_test_host().mint_relay_token(&root, "rotation").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = async {
        let (tcp, _) = listener.accept().await.unwrap();
        // TCP acceptance proves the hub already read the previous token.
        let current = factory_test_host().mint_relay_token(&root, "rotation").unwrap();
        assert_ne!(old, current);
        let stale = factory_test_host().accept_relay(tcp, Some(&current)).await;
        assert!(matches!(stale, Err(Error::Http(ref response)) if response.status() == 401));
        let (tcp, _) = listener.accept().await.unwrap();
        let (mut socket, trusted) = factory_test_host().accept_relay(tcp, Some(&current)).await.unwrap();
        assert!(trusted);
        let frame = socket.next().await.unwrap().unwrap();
        assert!(matches!(serde_json::from_slice::<ClientMessage>(&frame.into_data()).unwrap(), ClientMessage::Ping));
        // Tokenless local viewers still connect without gaining trust.
        let (tcp, _) = listener.accept().await.unwrap();
        let (_, trusted) = factory_test_host().accept_relay(tcp, Some(&current)).await.unwrap();
        assert!(!trusted);
    };
    let client = async {
        let mut socket = connect_upstream("rotation", port, Some(&root)).await.unwrap();
        socket.send(Message::Binary(serde_json::to_vec(&ClientMessage::Ping).unwrap())).await.unwrap();
        let request = factory_host().upstream_request(port, None).unwrap();
        tokio_tungstenite::connect_async(request).await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async { tokio::join!(server, client); }).await.unwrap();
}

/// cas-d53c: a daemon replacement must end the old viewer stream, not
/// leave a browser reading Live on a dead upstream and replay its Welcome.
#[tokio::test]
async fn daemon_replacement_closes_old_viewers_and_replays_only_fresh_welcome_cas_d53c() {
    use super::super::{MachineEventKind, ViewerRecvError};
    use tokio::sync::oneshot;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop_tx, stop_rx) = oneshot::channel();
    let daemon = tokio::spawn(async move {
        let mut stop_rx = Some(stop_rx);
        for title in ["original", "replacement"] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let welcome = DaemonMessage::Welcome {
                session_name: "factory-a".into(),
                state: SessionState {
                    focused_pane: Some(title.into()),
                    panes: vec![PaneInfo {
                        id: title.into(),
                        kind: PaneKind::Supervisor,
                        focused: true,
                        title: title.into(),
                        exited: false,
                        input_bytes_received: 0,
                        input_bytes_written: 0,
                    }],
                    epic_id: None,
                    epic_title: None,
                    cols: 120,
                    rows: 40,
                },
                scrollback: None,
                protocol_version: crate::hub::factory_wire::PROTOCOL_VERSION,
                capabilities: factory_test_host().daemon_capabilities(),
                pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            };
            socket
                .send(Message::Binary(serde_json::to_vec(&welcome).unwrap()))
                .await
                .unwrap();
            if let Some(stop) = stop_rx.take() {
                stop.await.unwrap();
                socket.close(None).await.unwrap();
            } else {
                futures_util::future::pending::<()>().await;
            }
        }
    });
    let events = MachineEventBus::new(16);
    events.reconcile_sessions(["factory-a"]).await;
    let mut event_rx = events.subscribe();
    let mux = SessionMultiplexer::new(8);
    let mut unrelated = mux
        .subscribe("other-session", std::iter::empty::<String>())
        .await;
    let connector = DaemonConnector::new(mux.clone(), events.clone());
    let unavailable = connector.send("factory-a", ClientMessage::Detach).await.unwrap_err();
    assert!(unavailable.downcast_ref::<UpstreamUnavailable>().is_some());
    let mut first = connector
        .attach("factory-a", port, std::iter::empty::<String>(), None)
        .await
        .unwrap();
    let welcome = first.recv().await.unwrap();
    let mut second = connector
        .attach("factory-a", port, std::iter::empty::<String>(), None)
        .await
        .unwrap();
    assert_eq!(second.recv().await.unwrap(), welcome);

    // The actual observed lifecycle: Welcome, removed, disconnected,
    // added. The hub must also end both old viewer streams so browsers
    // subscribe again and receive the replacement's authoritative state.
    events.reconcile_sessions(std::iter::empty::<&str>()).await;
    assert_eq!(
        event_rx.recv().await.unwrap().kind,
        MachineEventKind::SessionRemoved
    );
    stop_tx.send(()).unwrap();
    let disconnected = tokio::time::timeout(std::time::Duration::from_secs(5), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(disconnected.kind, MachineEventKind::DaemonDisconnected);
    let unavailable = connector.send("factory-a", ClientMessage::Detach).await.unwrap_err();
    assert!(unavailable.downcast_ref::<UpstreamUnavailable>().is_some());
    events.reconcile_sessions(["factory-a"]).await;
    assert_eq!(
        event_rx.recv().await.unwrap().kind,
        MachineEventKind::SessionAdded
    );
    for viewer in [&mut first, &mut second] {
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), viewer.recv())
                .await
                .expect("dead upstream must close its viewer stream"),
            Err(ViewerRecvError::Closed),
        );
    }
    let mut fresh = connector
        .attach("factory-a", port, std::iter::empty::<String>(), None)
        .await
        .unwrap();
    let fresh = tokio::time::timeout(std::time::Duration::from_secs(5), fresh.recv())
        .await
        .unwrap()
        .unwrap();
    let DaemonMessage::Welcome { state, .. } = serde_json::from_slice(&fresh.bytes).unwrap()
    else {
        panic!("replacement must send a fresh Welcome");
    };
    assert_eq!(
        state.focused_pane.as_deref(),
        Some("replacement"),
        "never replay a dead daemon's snapshot"
    );
    mux.publish("other-session", fresh.clone()).await.unwrap();
    assert_eq!(
        unrelated.recv().await.unwrap(),
        fresh,
        "retiring one session must preserve others"
    );
    daemon.abort();
}
