//! `crates/cas-factory-runtime/src/factory/daemon/runtime/violet_intake.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::violet_intake::*;
use crate::coordination::binding_intake::{IntakeJournal, IntakeScope};
use crate::ui::factory::{ClientMessage, DaemonMessage};
use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;
use futures_util::StreamExt;
use uuid::Uuid;

#[tokio::test]
async fn cas_9021_ws_and_trusted_relay_refuse_local_intake_control() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(temp.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (client, accepted) = tokio::join!(
        tokio::net::TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept()
    );
    use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};
    let server =
        WebSocketStream::from_raw_socket(accepted.unwrap().0, Role::Server, None).await;
    let mut remote =
        WebSocketStream::from_raw_socket(client.unwrap(), Role::Client, None).await;
    let (sink, stream) = server.split();
    daemon.ws_clients.insert(
        0,
        crate::ui::factory::daemon::WsConnection {
            sink,
            stream: stream.peekable(),
            pane_sizes: Default::default(),
            relay_trusted: false,
        },
    );
    let identity = RuntimeIdentity::current(temp.path(), "session").unwrap();
    let request = PauseRequest {
        operation_id: Uuid::new_v4(),
        nonce: Uuid::new_v4(),
        canonical_cas_dir: identity.canonical_cas_dir,
        factory_session: "session".into(),
        scope: IntakeScope {
            team_id: Uuid::new_v4().to_string(),
            canonical_project_id: "project".into(),
            channel_id: "C123".into(),
        },
        expected_generation: 0,
    };
    assert!(
        !cas_delivery::factory_wire::protocol::daemon_capabilities().contains(
            &cas_delivery::factory_wire::protocol::ProtocolCapability::BindingIntakeControlV1
        )
    );
    for trusted in [false, true] {
        daemon.ws_clients.get_mut(&0).unwrap().relay_trusted = trusted;
        for message in [
            ClientMessage::BindingIntakePause {
                request: request.clone(),
            },
            ClientMessage::BindingIntakeStatus {
                nonce: request.nonce,
            },
        ] {
            assert_eq!(
                lifecycle_test_hooks().required_scope(&message),
                None,
                "no remote scope exposes local control"
            );
            daemon.handle_ws_message(0, message).await;
            daemon.flush_ws_client_output().await;
            let bytes = tokio::time::timeout(std::time::Duration::from_secs(2), remote.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .into_data();
            match serde_json::from_slice::<DaemonMessage>(&bytes).unwrap() {
                DaemonMessage::BindingIntake { reply } => {
                    assert_eq!(reply.nonce, request.nonce);
                    let _ = reply.error.unwrap();
                    assert!(reply.acknowledgement.is_none());
                }
                other => panic!("{other:?}"),
            }
            assert!(
                !IntakeJournal::new(temp.path()).path().exists(),
                "remote control must never publish policy"
            );
        }
    }
    remote.close(None).await.unwrap();
}
