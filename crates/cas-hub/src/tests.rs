use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use crate::bounded_process::Command;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

use super::*;
use super::factory_wire::{
    ClientMessage, DaemonMessage, SessionEndOutcome, SessionInfo, PROTOCOL_VERSION, PaneBootstrap, PaneInfo, PaneKind,
    SessionState, WORK_EVENT_SCHEMA_VERSION, WorkEvent,
};

mod broadcast;
mod content;
mod device_auth;
mod http_surface;
mod session_catalog;
mod transport;

fn paired_context(
    auth: &AuthStore,
    now: chrono::DateTime<chrono::Utc>,
    scopes: std::collections::BTreeSet<Scope>,
) -> (DeviceCredential, AuthContext) {
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing("https://controller.example", scopes.clone(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        scopes,
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let proof = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/test-context",
        now,
        &uuid::Uuid::new_v4().to_string(),
    );
    let context = auth
        .authenticate_dpop(
            &format!("DPoP {}", credential.credential),
            &proof,
            "https://controller.example",
            "GET",
            "/v1/test-context",
            now,
        )
        .unwrap();
    (credential, context)
}

#[test]
fn h2_pair_02_pairing_throttle_reports_the_remaining_window() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let origin = "https://controller.example";
    let invitation = auth
        .mint_pairing(origin, Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        origin,
        Scope::default_read_only(),
    );
    exchange.source = origin.into();
    exchange.requested_scopes.insert(Scope::HubAdmin);

    for offset in [0, 5, 10, 15, 20] {
        assert!(matches!(
            auth.exchange_pairing(exchange.clone(), now + Duration::seconds(offset)),
            Err(PairingExchangeError::Opaque(_))
        ));
    }
    assert!(matches!(
        auth.exchange_pairing(exchange.clone(), now + Duration::seconds(30)),
        Err(PairingExchangeError::Throttled {
            retry_after_seconds: 30
        })
    ));
    assert!(matches!(
        auth.exchange_pairing(exchange, now + Duration::seconds(60)),
        Err(PairingExchangeError::Opaque(_))
    ));
}

#[tokio::test]
async fn h1_aggregate_events_cover_session_and_pane_lifecycle() {
    let events = MachineEventBus::new(16);
    let mut receiver = events.subscribe();

    events.reconcile_sessions(["factory-a"]).await;
    let added = receiver.recv().await.unwrap();
    assert_eq!(added.kind, MachineEventKind::SessionAdded);
    assert_eq!(added.session.as_deref(), Some("factory-a"));

    events.observe_daemon(
        "factory-a",
        &DaemonMessage::PaneAdded {
            pane: PaneInfo {
                id: "worker-1".into(),
                kind: PaneKind::Worker,
                focused: false,
                title: "Worker 1".into(),
                exited: false,
                input_bytes_received: 0,
                input_bytes_written: 0,
            },
        },
    );
    let pane = receiver.recv().await.unwrap();
    assert_eq!(pane.kind, MachineEventKind::PaneAdded);
    assert_eq!(pane.pane_id.as_deref(), Some("worker-1"));

    // cas-c095: a pane exit carries its code, and names the supervisor's, so
    // a device can tell a deliberate supervisor exit from a worker crash.
    events.observe_daemon(
        "factory-a",
        &DaemonMessage::PaneAdded {
            pane: PaneInfo {
                id: "noble-cheetah-84".into(),
                kind: PaneKind::Supervisor,
                focused: true,
                title: "Supervisor".into(),
                exited: false,
                input_bytes_received: 0,
                input_bytes_written: 0,
            },
        },
    );
    receiver.recv().await.unwrap();
    for (pane_id, exit_code, payload) in [
        ("worker-1", Some(1), serde_json::json!({ "exit_code": 1 })),
        (
            "noble-cheetah-84",
            Some(0),
            serde_json::json!({ "exit_code": 0, "role": "supervisor" }),
        ),
    ] {
        events.observe_daemon(
            "factory-a",
            &DaemonMessage::PaneExited {
                pane_id: pane_id.into(),
                exit_code,
            },
        );
        let exited = receiver.recv().await.unwrap();
        assert_eq!(exited.kind, MachineEventKind::PaneExited);
        assert_eq!(exited.pane_id.as_deref(), Some(pane_id));
        assert_eq!(exited.payload, Some(payload));
    }

    events.reconcile_sessions(std::iter::empty::<&str>()).await;
    let removed = receiver.recv().await.unwrap();
    assert_eq!(removed.kind, MachineEventKind::SessionRemoved);
    assert_eq!(removed.session.as_deref(), Some("factory-a"));
}

#[test]
fn h2_pair_02_pairing_is_bound_persistent_single_use_and_fragment_only() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let now = Utc::now();
    let auth = AuthStore::open(&state_dir, "machine-test").unwrap();
    let invitation = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    assert!(invitation.url.contains("#pair="));
    assert!(!invitation.url.contains("?"));

    let exchange = PairingExchange::test_fixture(
        invitation.token.clone(),
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    let credential = auth.exchange_pairing(exchange.clone(), now).unwrap();
    assert!(!credential.credential.is_empty());
    assert!(auth.exchange_pairing(exchange, now).is_err());

    let boot = now + Duration::seconds(1);
    let reopened = AuthStore::open_at(&state_dir, "machine-test", boot).unwrap();
    assert_eq!(reopened.list_devices().unwrap().len(), 1);
    let (_, fresh) = paired_context(&reopened, boot + Duration::milliseconds(1), Scope::default_read_only());
    assert!(reopened.ensure_active_context(&fresh, boot + Duration::milliseconds(1)).is_ok(),
        "a credential paired during this boot authenticates immediately");

    let expired = reopened
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    let expired_exchange = PairingExchange::test_fixture(
        expired.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    assert!(
        reopened
            .exchange_pairing(expired_exchange, now + Duration::minutes(11))
            .is_err()
    );
}

#[test]
fn h2_pair_03_invitation_url_declares_the_scope_ceiling_it_minted() {
    use chrono::Utc;

    let temp = private_tempdir();
    let now = Utc::now();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();

    // Commander cannot request a scope this invitation does not grant unless the
    // invitation says what it granted; without it the form guessed all six and
    // every default `cas hub pair` failed its first exchange with a bare 401.
    let read_only = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    assert!(
        read_only
            .url
            .ends_with("&scopes=machine-read,session-read,pane-read"),
        "invitation url must declare its ceiling: {}",
        read_only.url
    );
    assert!(read_only.url.contains("#pair="));
    assert!(!read_only.url.contains('?'));

    let control = auth
        .mint_pairing(
            "https://controller.example",
            [
                Scope::MachineRead,
                Scope::SessionRead,
                Scope::PaneRead,
                Scope::PaneInput,
                Scope::MessageSend,
                Scope::PaneInterrupt,
            ]
            .into_iter()
            .collect(),
            now,
        )
        .unwrap();
    assert!(
        control.url.ends_with(
            "&scopes=machine-read,session-read,pane-read,pane-input,message-send,pane-interrupt"
        ),
        "control invitation url must declare its ceiling: {}",
        control.url
    );

    // The declared ceiling is exactly what the exchange enforces.
    let declared = control
        .url
        .rsplit_once("&scopes=")
        .map(|(_, scopes)| scopes.to_string())
        .unwrap();
    let parsed: std::collections::BTreeSet<Scope> = declared
        .split(',')
        .map(|scope| Scope::parse(scope).unwrap())
        .collect();
    assert_eq!(parsed, control.scopes);
}

#[test]
fn h2_pair_04_invitation_url_prefills_hub_address_and_machine_name() {
    use chrono::Utc;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let invitation = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            Utc::now(),
        )
        .unwrap()
        .with_prefill(PairingPrefill {
            hub_url: Some("https://studio.tail.ts.net".into()),
            machine_label: Some("Studio Mac & co".into()),
        });
    let (_, fragment) = invitation.url.split_once('#').unwrap();
    assert!(
        fragment.starts_with(&format!("pair={}&hub=machine-test&", invitation.token)),
        "{}",
        invitation.url
    );
    assert!(
        fragment
            .contains("&hub_url=https%3A%2F%2Fstudio.tail.ts.net&machine=Studio%20Mac%20%26%20co&"),
        "prefill must be percent-encoded so it cannot inject parameters: {}",
        invitation.url
    );
    // `scopes` stays last, so a reader that takes everything after it still works.
    assert!(
        invitation
            .url
            .ends_with("&scopes=machine-read,session-read,pane-read"),
        "{}",
        invitation.url
    );
    // The hosted relay delivers the address and name itself; its URL is unchanged.
    let relay = invitation.url_for(PairingInvitationTarget::HostedRelay);
    assert_eq!(
        relay,
        format!(
            "https://controller.example/#pair={}&hub=machine-test",
            invitation.token
        )
    );

    // Blank values are omitted rather than printed as empty parameters.
    let blank = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            Utc::now(),
        )
        .unwrap()
        .with_prefill(PairingPrefill {
            hub_url: None,
            machine_label: Some("  ".into()),
        });
    assert!(!blank.url.contains("hub_url="), "{}", blank.url);
    assert!(!blank.url.contains("machine="), "{}", blank.url);
}

#[test]
fn h2_pair_02_independent_store_instances_reload_and_serialize_mutations() {
    use chrono::Utc;
    use std::sync::Barrier;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let first = AuthStore::open(&state_dir, "machine-test").unwrap();
    let second = AuthStore::open(&state_dir, "machine-test").unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let now = Utc::now();

    let first_barrier = barrier.clone();
    let first_writer = std::thread::spawn(move || {
        first_barrier.wait();
        first
            .mint_pairing(
                "https://controller.example",
                Scope::default_read_only(),
                now,
            )
            .unwrap()
    });
    let second_writer = std::thread::spawn(move || {
        barrier.wait();
        second
            .mint_pairing(
                "https://controller.example",
                Scope::default_read_only(),
                now,
            )
            .unwrap()
    });
    let invitations = [first_writer.join().unwrap(), second_writer.join().unwrap()];

    let running_hub = AuthStore::open(&state_dir, "machine-test").unwrap();
    for invitation in invitations {
        let exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            Scope::default_read_only(),
        );
        running_hub.exchange_pairing(exchange, now).unwrap();
    }
    assert_eq!(running_hub.list_devices().unwrap().len(), 2);
}

/// cas-8f88: a work-events answer reaches only the socket whose request it
/// answers. An older Commander never sends that request, so it never sees
/// the frame, and its own history page still flows as before.
#[test]
fn work_events_reach_only_the_requesting_socket_and_old_clients_are_unchanged() {
    use super::server::{PendingRefs, admit_correlated_daemon_frame, client_correlation_ref};
    let session = |request: &ClientMessage| {
        let (request_id, kind) = client_correlation_ref(&serde_json::to_vec(request).unwrap()).unwrap();
        PendingRefs::from([(("factory-1".to_string(), request_id), kind)])
    };
    // The exact frame an older Commander sends: no work-event fields.
    let old_history: ClientMessage = serde_json::from_value(serde_json::json!({
        "ConversationHistoryRequest": {"request_id": "history-1", "limit": 50}
    }))
    .unwrap();
    let mut old_client = session(&old_history);
    let mut new_client = session(&ClientMessage::WorkEventsRequest {
        request_id: "events-1".into(),
        before: None,
        limit: 100,
        agent: None,
    });
    assert_eq!(required_scope(&ClientMessage::WorkEventsRequest { request_id: "e".into(), before: None, limit: 0, agent: Some("swift-fox-2".into()) }), Some(Scope::PaneRead));
    assert!(super::server::is_pane_read_message(&ClientMessage::WorkEventDetailRequest {
        request_id: "d".into(),
        event_id: "q:1".into(),
    }));
    let page = serde_json::to_vec(&DaemonMessage::WorkEvents {
        request_id: "events-1".into(),
        schema_version: WORK_EVENT_SCHEMA_VERSION,
        events: vec![serde_json::from_value(serde_json::json!({
            "id":"v2-tool", "kind":"tool", "session":"factory-1",
            "at":"2026-10-28T12:00:00Z", "label":"Read: lib.rs",
            "tool":{"name":"Read","operation":"read","targets":["lib.rs"]},
            "lifecycle":{"id":"call","stage":"end","outcome":"success"}
        })).unwrap()],
        has_earlier: false,
        next_before: None,
    })
    .unwrap();
    // The shared protocol accepts v1 and retains v2 while the hub relays original bytes.
    let decoded: DaemonMessage = serde_json::from_slice(&page).unwrap();
    let roundtrip = serde_json::to_value(decoded).unwrap();
    assert_eq!(roundtrip["WorkEvents"]["events"][0]["tool"]["targets"], serde_json::json!(["lib.rs"]));
    assert_eq!(roundtrip["WorkEvents"]["events"][0]["lifecycle"]["stage"], "end");
    let legacy: WorkEvent = serde_json::from_value(serde_json::json!({
        "id":"v1", "kind":"tool", "session":"factory-1", "at":"2026-10-28T12:00:00Z", "label":"old"
    })).unwrap();
    assert!(legacy.tool.is_none() && legacy.lifecycle.is_none());
    let history = serde_json::to_vec(&DaemonMessage::ConversationHistory {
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
    assert!(!admit_correlated_daemon_frame(&mut old_client, "factory-1", &None, &page), "the old client never receives work events");
    assert!(admit_correlated_daemon_frame(&mut old_client, "factory-1", &None, &history), "its history page still arrives");
    let appended = serde_json::to_vec(&DaemonMessage::WorkEventsAppended {
        schema_version: WORK_EVENT_SCHEMA_VERSION,
    })
    .unwrap();
    assert!(!admit_correlated_daemon_frame(&mut new_client, "factory-1", &None, &appended), "no notice before the socket reads a page");
    assert!(admit_correlated_daemon_frame(&mut new_client, "factory-1", &None, &page));
    assert!(old_client.is_empty());
    // cas-ff22: having read a page, the socket hears each change notice; the
    // older Commander that never asked does not.
    assert!(admit_correlated_daemon_frame(&mut new_client, "factory-1", &None, &appended));
    assert!(admit_correlated_daemon_frame(&mut new_client, "factory-1", &None, &appended), "the follow mark is not consumed");
    assert!(!admit_correlated_daemon_frame(&mut old_client, "factory-1", &None, &appended));
    assert!(!admit_correlated_daemon_frame(&mut new_client, "factory-1", &None, &page), "the answered page is not relayed twice");
}

#[test]
fn expired_device_credential_refreshes_once_but_revoked_never_does() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let issued = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            issued,
        )
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, issued).unwrap();

    // Keep the credential active through its ordinary 30-day idle windows.
    for day in [29, 58, 87] {
        let active_at = issued + Duration::days(day);
        let active_proof = sign_dpop(
            &signing,
            &credential.credential,
            "GET",
            "/v1/machine",
            active_at,
            &format!("active-before-expiry-{day}"),
        );
        auth.authenticate_dpop(
            &format!("DPoP {}", credential.credential),
            &active_proof,
            "https://controller.example",
            "GET",
            "/v1/machine",
            active_at,
        )
        .unwrap();
    }

    let expired_at = issued + Duration::days(91);
    let refresh_proof = sign_dpop(
        &signing,
        &credential.credential,
        "POST",
        "/v1/auth/refresh",
        expired_at,
        "refresh-expired",
    );
    let refreshed = auth
        .refresh_device_credential(
            &format!("DPoP {}", credential.credential),
            &refresh_proof,
            "https://controller.example",
            "POST",
            "/v1/auth/refresh",
            expired_at,
        )
        .unwrap();
    assert_ne!(refreshed.credential, credential.credential);
    assert_eq!(refreshed.expires_at, expired_at + Duration::days(90));

    auth.revoke_device(&refreshed.device_id, expired_at)
        .unwrap();
    let revoked_proof = sign_dpop(
        &signing,
        &refreshed.credential,
        "POST",
        "/v1/auth/refresh",
        expired_at,
        "refresh-revoked",
    );
    assert!(
        auth.refresh_device_credential(
            &format!("DPoP {}", refreshed.credential),
            &revoked_proof,
            "https://controller.example",
            "POST",
            "/v1/auth/refresh",
            expired_at,
        )
        .is_err()
    );
}
