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
use super::factory_hooks::{bridge_host, factory_test_host};
use super::factory_wire::{
    ClientMessage, DaemonMessage, SessionEndOutcome, SessionInfo, PROTOCOL_VERSION, PaneBootstrap, PaneInfo, PaneKind,
    SessionState, WORK_EVENT_SCHEMA_VERSION, WorkEvent,
};

mod content;
mod device_auth;
mod http_surface;
mod operations;
mod session_catalog;
mod transport;

/// Hub state initialization intentionally refuses to traverse symlinked path
/// components. macOS exposes its temporary directory through `/var`, which is
/// a symlink to `/private/var`, so fixtures must start at the canonical root.
fn private_tempdir() -> tempfile::TempDir {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("temporary directory must be canonicalizable");
    tempfile::tempdir_in(parent).expect("canonical temporary fixture directory")
}

#[derive(Clone)]
struct ExactOriginReadAuthorizer(&'static str);

impl HubAuthorizer for ExactOriginReadAuthorizer {
    fn authorize(&self, request: &HubRequest) -> AuthorizationDecision {
        if request.action == HubAction::Health
            || (request.action != HubAction::Mutation && request.origin.as_deref() == Some(self.0))
        {
            AuthorizationDecision::Allow
        } else {
            AuthorizationDecision::Deny
        }
    }
}

#[tokio::test]
async fn h4_pairing_preflight_allows_only_the_exact_bootstrap_shape() {
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    ));
    let preflight = |path: &str, origin: &str, method: &str, headers: &str| {
        Request::builder()
            .method("OPTIONS")
            .uri(path)
            .header("origin", origin)
            .header("access-control-request-method", method)
            .header("access-control-request-headers", headers)
            .body(Body::empty())
            .unwrap()
    };

    let allowed = app
        .clone()
        .oneshot(preflight(
            "/v1/auth/pairing/exchange",
            "http://127.0.0.1:4173",
            "POST",
            "content-type",
        ))
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        allowed.headers()["access-control-allow-origin"],
        "http://127.0.0.1:4173"
    );
    assert_eq!(allowed.headers()["vary"], "Origin");
    assert_eq!(allowed.headers()["access-control-allow-methods"], "POST");
    assert_eq!(
        allowed.headers()["access-control-allow-headers"],
        "Content-Type"
    );
    assert!(
        !allowed
            .headers()
            .contains_key("access-control-allow-credentials")
    );

    for request in [
        preflight(
            "/v1/auth/pairing/exchange",
            "http://192.168.1.8:4173",
            "POST",
            "content-type",
        ),
        preflight("/v1/auth/pairing/exchange", "null", "POST", "content-type"),
        preflight(
            "/v1/auth/pairing/exchange",
            "http://127.0.0.1:4173",
            "DELETE",
            "content-type",
        ),
        preflight(
            "/v1/auth/pairing/exchange",
            "http://127.0.0.1:4173",
            "POST",
            "content-type,authorization",
        ),
        preflight(
            "/v1/auth/websocket-ticket",
            "http://127.0.0.1:4173",
            "POST",
            "content-type",
        ),
    ] {
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn h2_pair_02_pairing_exchange_cors_covers_bound_browser_responses() {
    use chrono::Utc;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let origin = "https://controller.example";
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone())
        .with_response_transport(TransportSecurity::TrustedLoopbackTlsProxy),
    );

    let preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/v1/auth/pairing/exchange")
                .header("origin", origin)
                .header("access-control-request-method", "POST")
                .header("access-control-request-headers", "content-type")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(preflight.headers()["access-control-allow-origin"], origin);
    assert_eq!(preflight.headers()["vary"], "Origin");
    assert_eq!(
        preflight.headers()["strict-transport-security"],
        "max-age=31536000"
    );

    let refused_invitation = auth
        .mint_pairing(origin, Scope::default_read_only(), now)
        .unwrap();
    let mut refused_exchange = PairingExchange::test_fixture(
        refused_invitation.token,
        "machine-test",
        origin,
        Scope::default_read_only(),
    );
    refused_exchange.requested_scopes.insert(Scope::HubAdmin);
    assert!(auth.list_devices().unwrap().is_empty());
    let refused = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/pairing/exchange")
                .header("origin", origin)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&refused_exchange).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        refused.headers()["access-control-allow-origin"],
        origin,
        "a browser must be able to read the generic refusal for its exactly bound pairing"
    );
    assert_eq!(refused.headers()["vary"], "Origin");
    assert_eq!(
        refused.headers()["strict-transport-security"],
        "max-age=31536000"
    );
    assert!(
        !refused
            .headers()
            .contains_key("access-control-allow-credentials")
    );
    assert!(auth.list_devices().unwrap().is_empty());

    let hostile = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/pairing/exchange")
                .header("origin", "https://evil.example")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&PairingExchange {
                        installation: None,
                        controller_origin: "https://evil.example".into(),
                        ..refused_exchange.clone()
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hostile.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !hostile
            .headers()
            .contains_key("access-control-allow-origin")
    );
    assert!(auth.list_devices().unwrap().is_empty());

    let accepted_invitation = auth
        .mint_pairing(origin, Scope::default_read_only(), now)
        .unwrap();
    let accepted_exchange = PairingExchange::test_fixture(
        accepted_invitation.token,
        "machine-test",
        origin,
        Scope::default_read_only(),
    );
    let accepted_request = || {
        Request::post("/v1/auth/pairing/exchange")
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&accepted_exchange).unwrap()))
            .unwrap()
    };
    let accepted = app.clone().oneshot(accepted_request()).await.unwrap();
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(accepted.headers()["access-control-allow-origin"], origin);
    assert_eq!(accepted.headers()["vary"], "Origin");
    assert_eq!(auth.list_devices().unwrap().len(), 1);

    let replay = app.oneshot(accepted_request()).await.unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(replay.headers()["access-control-allow-origin"], origin);
    assert_eq!(replay.headers()["vary"], "Origin");
    assert_eq!(auth.list_devices().unwrap().len(), 1);
}

#[tokio::test]
async fn h2_pair_02_bound_sixth_exchange_is_throttled_without_disclosing_unbound_requests() {
    use chrono::Utc;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let origin = "https://controller.example";
    let invitation = auth
        .mint_pairing(origin, Scope::default_read_only(), now)
        .unwrap();
    let mut refused_exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        origin,
        Scope::default_read_only(),
    );
    refused_exchange.requested_scopes.insert(Scope::HubAdmin);
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone())
        .with_response_transport(TransportSecurity::TrustedLoopbackTlsProxy),
    );
    let request = |exchange: &PairingExchange| {
        Request::post("/v1/auth/pairing/exchange")
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(exchange).unwrap()))
            .unwrap()
    };

    for _ in 0..5 {
        let refused = app
            .clone()
            .oneshot(request(&refused_exchange))
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(refused.headers()["access-control-allow-origin"], origin);
        assert!(!refused.headers().contains_key("retry-after"));
    }

    let throttled = app
        .clone()
        .oneshot(request(&refused_exchange))
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(throttled.headers()["access-control-allow-origin"], origin);
    assert_eq!(throttled.headers()["vary"], "Origin");
    assert_eq!(
        throttled.headers()["access-control-expose-headers"],
        "Retry-After, X-Cas-Request-Id"
    );
    assert!(
        !throttled
            .headers()
            .contains_key("access-control-allow-credentials")
    );
    let retry_after = throttled.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=60).contains(&retry_after));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(throttled.into_body(), usize::MAX).await.unwrap()
        )
        .unwrap(),
        serde_json::json!({"error":"slow_down"})
    );
    assert!(auth.list_devices().unwrap().is_empty());

    let unbound_exchange = PairingExchange {
                        installation: None,
        token: "unknown-pairing-capability".into(),
        ..refused_exchange
    };
    let unbound = app.oneshot(request(&unbound_exchange)).await.unwrap();
    assert_eq!(unbound.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !unbound
            .headers()
            .contains_key("access-control-allow-origin")
    );
    assert!(
        !unbound
            .headers()
            .contains_key("access-control-expose-headers")
    );
    assert!(!unbound.headers().contains_key("retry-after"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(unbound.into_body(), usize::MAX).await.unwrap()
        )
        .unwrap(),
        serde_json::json!({"error":"unauthorized"})
    );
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
async fn h5_machine_identity_advertises_transport_and_untrusted_cloud_suggestions() {
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![]).with_installed("9.99.2")),
        Arc::new(ExactOriginReadAuthorizer("https://controller.example")),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    )
    .with_machine_metadata(MachineMetadata {
        transport: MachineTransport::default(),
        cloud_devices: vec![CloudDeviceSuggestion {
            id: "device-hint".into(),
            name: "Laptop".into(),
            status: Some("online".into()),
            hub_url: Some("https://laptop.tail.ts.net/".into()),
            ssh_host: None,
        }],
    });
    let app = router(state.clone());
    // Recover after the listener's router has already cloned the state.
    state.publish_tailscale_transport("https://target.tail.ts.net/");
    let response = app
        .oneshot(
            Request::get("/v1/machine")
                .header("origin", "https://controller.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["transport"]["kind"], "tailscale_serve");
    assert_eq!(
        body["transport"]["public_url"],
        "https://target.tail.ts.net/"
    );
    assert_eq!(body["cloud_devices"][0]["id"], "device-hint");
    // cas-d786: the hub's own version beside the binary installed on its machine.
    assert_eq!(body["version"], cas_types::CAS_VERSION);
    assert_eq!(body["installed_version"], "9.99.2");
    assert!(body["default_supervisor_cli"].as_str().is_some());
    assert!(
        body["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "cloud_device_suggestions")
    );
    assert!(
        body["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "machine_multiplex_v2")
    );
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

fn public_jwk(signing: &p256::ecdsa::SigningKey) -> PublicJwk {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let point = signing.verifying_key().to_encoded_point(false);
    PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode(point.x().unwrap()),
        y: URL_SAFE_NO_PAD.encode(point.y().unwrap()),
    }
}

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

fn sign_dpop(
    signing: &p256::ecdsa::SigningKey,
    credential: &str,
    method: &str,
    uri: &str,
    now: chrono::DateTime<chrono::Utc>,
    jti: &str,
) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use p256::ecdsa::signature::Signer;
    use sha2::{Digest, Sha256};

    let header = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&serde_json::json!({
            "typ":"dpop+jwt", "alg":"ES256", "jwk":public_jwk(signing)
        }))
        .unwrap(),
    );
    let claims = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&serde_json::json!({
            "htm":method,
            "htu":uri,
            "iat":now.timestamp(),
            "jti":jti,
            "ath":URL_SAFE_NO_PAD.encode(Sha256::digest(credential.as_bytes())),
        }))
        .unwrap(),
    );
    let input = format!("{header}.{claims}");
    let signature: p256::ecdsa::Signature = signing.sign(input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

const OPS_SESSION: &str = "factory-ops";

const OPS_TASK: &str = "cas-ops1";

const OPS_TIP: &str = "0123456789abcdef0123456789abcdef01234567";

struct OpsFixture {
    _temp: tempfile::TempDir,
    hub_root: std::path::PathBuf,
    auth: AuthStore,
    cas_dir: std::path::PathBuf,
    app: axum::Router,
    events: MachineEventBus,
    signing: p256::ecdsa::SigningKey,
    credential: String,
    device_id: String,
}

/// A paired device holding `scopes`, a live session whose project has one
/// awaiting-merge task, and the hub router over them.
fn ops_fixture(scopes: std::collections::BTreeSet<Scope>) -> OpsFixture {
    ops_fixture_with_hooks(scopes, Default::default())
}

fn ops_fixture_with_hooks(scopes: std::collections::BTreeSet<Scope>, hooks: HubRuntimeHooks) -> OpsFixture {
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let hub_root = temp.path().join("hub");
    let auth = AuthStore::open(&hub_root, "machine-test").unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let cas_dir = crate::store::init_cas_dir(&project).unwrap();
    let mut task = cas_types::Task::new(OPS_TASK.to_string(), "Ship the ops facade".to_string());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some("swift-lark-3".to_string());
    task.deliverables.parked_branch = Some("factory/swift-lark-3-cas-ops1".to_string());
    task.deliverables.factory_branch_anchor = Some(OPS_TIP.to_string());
    crate::store::open_task_store(&cas_dir).unwrap().add(&task).unwrap();

    let mut session = fixture_session(OPS_SESSION);
    session.project_dir = Some(project.display().to_string());
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new_with_hooks(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events.clone(),
            hooks,
        )
        .with_auth(auth.clone())
        .with_effective_origin("https://controller.example"),
    );
    let now = chrono::Utc::now();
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
    OpsFixture {
        _temp: temp,
        hub_root,
        auth,
        cas_dir,
        app,
        events,
        signing,
        device_id: credential.device_id.clone(),
        credential: credential.credential,
    }
}

impl OpsFixture {
    async fn call(&self, method: &str, uri: &str, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let response = self.response(method, uri, body).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    async fn response(&self, method: &str, uri: &str, body: Option<serde_json::Value>) -> axum::response::Response {
        let proof = sign_dpop(
            &self.signing,
            &self.credential,
            method,
            // Match the browser: DPoP binds the bare path, without a query.
            uri.split('?').next().unwrap_or(uri),
            chrono::Utc::now(),
            &uuid::Uuid::new_v4().to_string(),
        );
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", self.credential))
            .header("dpop", proof)
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn operate(&self, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        self.call("POST", &format!("/v1/sessions/{OPS_SESSION}/operations"), Some(body)).await
    }

    fn audit(&self, action: &str) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.hub_root.join(AUDIT_LOG_FILE))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|row| row["action"] == action)
            .collect()
    }

    fn queued(&self) -> Vec<cas_store::QueuedPrompt> {
        crate::store::open_prompt_queue_store(&self.cas_dir)
            .unwrap()
            .peek_all(50)
            .unwrap()
    }
}

fn control_scopes() -> std::collections::BTreeSet<Scope> {
    [
        Scope::MachineRead,
        Scope::SessionRead,
        Scope::PaneRead,
        Scope::MessageSend,
    ]
    .into_iter()
    .collect()
}

/// End session was the one Commander mutation with no audit row (brief O8).
#[tokio::test]
async fn end_session_writes_audit_row() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    scopes.insert(Scope::SessionLaunch);
    let fixture = ops_fixture(scopes);

    let (status, _) = fixture
        .call("DELETE", "/v1/sessions/factory-gone-566b", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let audit = fixture.audit("session_end");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "not_found"], "{audit:?}");
    for row in &audit {
        assert_eq!(row["target_session"], "factory-gone-566b");
        assert_eq!(row["required_scope"], "factory:manage");
        assert_eq!(row["device_id"], fixture.device_id.as_str());
    }

    // cas-1ce3: names accepted by the CLI's real session registry must also
    // pass the hub's launch/attach validation and reach End session cleanup.
    let manager = factory_test_host().session_manager();
    for name in ["q", "q2", "build_dev.v1"] {
        let metadata = factory_test_host().create_metadata(
            name,
            i32::MAX as u32, // A dead PID: cleanup must never signal a real process.
            "supervisor",
            &[],
            None,
            fixture.cas_dir.parent().unwrap().to_str(),
            None,
        );
        manager.save_metadata(&metadata).unwrap();

        let (status, body) = fixture
            .call(
                "POST",
                "/v1/sessions",
                Some(serde_json::json!({
                    "target": {"kind": "project", "id": "not-a-registered-project"},
                    "supervisor_cli": "claude",
                    "name": name,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
        assert_eq!(
            body["error"], "invalid_target",
            "CLI name must pass launch validation: {name}: {body}"
        );

        let (status, body) = fixture
            .call("DELETE", &format!("/v1/sessions/{name}"), None)
            .await;
        assert_eq!(
            status, StatusCode::OK,
            "CLI name must be endable: {name}: {body}"
        );
        assert_eq!(body["session"], name);
        assert!(manager.find_session(Some(name)).unwrap().is_none());
        let outcomes: Vec<_> = fixture
            .audit("session_end")
            .into_iter()
            .filter(|row| row["target_session"] == name)
            .map(|row| row["outcome"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(outcomes, ["requested", "cleaned_stale"], "{name}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn exit_requires_the_selected_supervisor_to_stop() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    let unchanged = ops_fixture_with_hooks(scopes.clone(), HubRuntimeHooks {
        end_session: |_| Ok(Some(EndSessionReceiptOutcome::Ended)),
        ..Default::default()
    });
    let fixture = ops_fixture(scopes);
    let manager = factory_test_host().session_manager();
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let mut metadata = factory_test_host().create_metadata(
        "selected", child.id(), "supervisor", &[], None, None, None,
    );
    let uri = "/v1/sessions/selected";
    manager.save_metadata(&metadata).unwrap();
    let (unconfirmed, _) = unchanged.call("DELETE", uri, None).await;
    let (replaced, _) = fixture.call("DELETE", &format!("{uri}?started_at=old"), None).await;
    metadata.worker_host = Some(cas_workflow::factory_session_scope::WorkerHost {
        machine: "Mac".into(), name: "supervisor".into(), session: "owner".into(),
        train: "train".into(), owner: "owner".into(), generation: "1".into(), predecessor: None,
    });
    manager.save_metadata(&metadata).unwrap();
    let (remote, _) = fixture.call("DELETE", uri, None).await;
    let protected = child.try_wait().unwrap().is_none();
    metadata.worker_host = None;
    manager.save_metadata(&metadata).unwrap();
    let birth = metadata.created_at.replace('+', "%2B");
    let (status, body) = fixture.call("DELETE", &format!("{uri}?started_at={birth}"), None).await;
    let stopped = child.try_wait().unwrap().is_some();
    let _ = child.kill();
    child.wait().unwrap();
    for failure in [unconfirmed, replaced, remote] {
        assert_eq!(failure, StatusCode::INTERNAL_SERVER_ERROR);
    }
    assert!(protected);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "ended");
    assert!(stopped);
}

// --- cas-9b08: worker lifecycle operations and factory:operate (brief S2) ---

/// Commander uploads use the real authenticated route, host sniffing and durable project storage.
#[tokio::test]
async fn composer_upload_is_authenticated_bounded_and_idempotent() {
    use base64::Engine;
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("project/.cas");
    std::fs::create_dir_all(&root).unwrap();
    let artifacts = temp.path().join("artifacts");
    std::fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts.to_str().unwrap())).unwrap();
    let auth = AuthStore::open(&temp.path().join("hub"), "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let scopes = [Scope::MessageSend].into_iter().collect();
    let invitation = auth.mint_pairing("https://controller.example", scopes, Utc::now()).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", [Scope::MessageSend].into_iter().collect());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, Utc::now()).unwrap();
    let read_signing = SigningKey::random(&mut OsRng);
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), Utc::now()).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&read_signing);
    let read_credential = auth.exchange_pairing(exchange, Utc::now()).unwrap();
    let mut session = fixture_session("factory-a");
    session.project_dir = Some(root.parent().unwrap().display().to_string());
    let mut other_session = session.clone();
    other_session.name = "factory-b".into();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![session, other_session])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let id = uuid::Uuid::from_u128(1);
    let next_dpop_id = std::cell::Cell::new(100u128);
    let send = |session: &str, upload_id: uuid::Uuid, name: &str, data: &[u8], access: u8| {
        let uri = format!("/v1/sessions/{session}/uploads/{upload_id}");
        let mut request = Request::post(&uri).header("origin", "https://controller.example").header("content-type", "application/json");
        if access > 0 {
            let (signing, token) = if access == 1 { (&signing, &credential.credential) } else { (&read_signing, &read_credential.credential) };
            let proof_id = next_dpop_id.get();
            next_dpop_id.set(proof_id + 1);
            request = request.header("authorization", format!("DPoP {token}"))
                .header("dpop", sign_dpop(signing, token, "POST", &uri, Utc::now(), &uuid::Uuid::from_u128(proof_id).to_string()));
        }
        request.body(Body::from(serde_json::json!({"name":name,"data":base64::engine::general_purpose::STANDARD.encode(data)}).to_string())).unwrap()
    };
    for (session, access, expected) in [("factory-a", 0, StatusCode::UNAUTHORIZED), ("factory-a", 2, StatusCode::FORBIDDEN), ("missing", 1, StatusCode::FORBIDDEN)] {
        assert_eq!(app.clone().oneshot(send(session, id, "test.txt", b"hello", access)).await.unwrap().status(), expected);
        assert!(!artifacts.exists(), "refused requests must not write bytes");
    }
    let mut first = None;
    for name in ["../../outside.txt", "../renamed.txt"] {
        let response = app.clone().oneshot(send("factory-a", id, name, b"hello", 1)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        let path = std::path::Path::new(body["path"].as_str().unwrap());
        assert!(path.starts_with(&artifacts));
        assert_eq!(path.file_name().unwrap(), "outside.txt");
        assert_eq!(std::fs::read(path).unwrap(), b"hello");
        assert_eq!(body["mime"], "text/plain");
        if let Some(first) = &first { assert_eq!(&body, first); } else { first = Some(body); }
    }
    assert_eq!(app.clone().oneshot(send("factory-a", id, "outside.txt", b"different", 1)).await.unwrap().status(), StatusCode::CONFLICT);
    for (data, expected) in [(vec![0,1,2,3], StatusCode::UNSUPPORTED_MEDIA_TYPE), (vec![b'x'; 10*1024*1024+1], StatusCode::PAYLOAD_TOO_LARGE)] {
        // Invalid uploads must be refused before any idempotent replay lookup.
        assert_eq!(app.clone().oneshot(send("factory-a", id, "bad", &data, 1)).await.unwrap().status(), expected);
    }
    // A misleading extension never controls MIME: this is a real PNG named .txt.
    let png = base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a0l8AAAAASUVORK5CYII=").unwrap();
    let image = app.clone().oneshot(send("factory-a", uuid::Uuid::from_u128(2), "photo.txt", &png, 1)).await.unwrap();
    assert_eq!(image.status(), StatusCode::OK);
    let image: serde_json::Value = serde_json::from_slice(&to_bytes(image.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(image["mime"], "image/png");
    assert_eq!(std::fs::read(image["path"].as_str().unwrap()).unwrap(), png);
    // cas-195a: the real upload must be previewable without publishing to Cloud,
    // including by another read-only paired device, but only in its own session.
    let image_id = image["artifact_id"].as_str().unwrap();
    let ticket_for = |session: &str, artifact: &str| {
        let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/ticket");
        let proof_id = next_dpop_id.get();
        next_dpop_id.set(proof_id + 1);
        Request::post(&uri).header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", read_credential.credential))
            .header("dpop", sign_dpop(&read_signing, &read_credential.credential, "POST", &uri, Utc::now(), &uuid::Uuid::from_u128(proof_id).to_string()))
            .body(Body::empty()).unwrap()
    };
    let ticket_request = |session: &str| ticket_for(session, image_id);
    assert_eq!(app.clone().oneshot(ticket_request("factory-b")).await.unwrap().status(), StatusCode::NOT_FOUND);
    let response = app.clone().oneshot(ticket_request("factory-a")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "a session's own upload must mint a preview ticket");
    let ticket: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    for (session, range, expected) in [
        ("factory-a", None, StatusCode::OK),
        ("factory-a", Some("bytes=1-4"), StatusCode::PARTIAL_CONTENT),
        ("factory-b", None, StatusCode::UNAUTHORIZED),
    ] {
        let mut request = Request::get(format!("/v1/sessions/{session}/artifacts/{image_id}/content?t={}", ticket["ticket"].as_str().unwrap()));
        if let Some(range) = range { request = request.header("range", range); }
        let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected.is_success() {
            assert_eq!(response.headers()["content-type"], "image/png");
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
            assert_eq!(bytes.as_ref(), if range.is_some() { &png[1..=4] } else { &png });
        }
    }
    // cas-a4c4: the sender's own notes.txt opens too, as sandboxed plain text, never a document.
    let text_id = first.as_ref().unwrap()["artifact_id"].as_str().unwrap().to_owned();
    let response = app.clone().oneshot(ticket_for("factory-a", &text_id)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "a session's own text upload must mint a ticket");
    let text_ticket: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    let response = app.clone().oneshot(Request::get(format!("/v1/sessions/factory-a/artifacts/{text_id}/content?t={}", text_ticket["ticket"].as_str().unwrap())).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
    assert_eq!(response.headers()["content-disposition"], "inline");
    assert!(response.headers().get_all("content-security-policy").iter().any(|policy| policy == "default-src 'none'; sandbox"));
    assert_eq!(to_bytes(response.into_body(), 65536).await.unwrap().as_ref(), b"hello");
    // Neither forged bytes nor symlink replacements become local preview access.
    let image_path = std::path::Path::new(image["path"].as_str().unwrap());
    std::fs::write(image_path, vec![b'x'; png.len()]).unwrap();
    assert_eq!(app.clone().oneshot(ticket_request("factory-a")).await.unwrap().status(), StatusCode::NOT_FOUND);
    std::fs::write(image_path, &png).unwrap();
    #[cfg(unix)]
    for directory in [false, true] {
        let original = if directory { image_path.parent().unwrap() } else { image_path };
        let moved = temp.path().join(if directory { "moved-directory" } else { "moved-image" });
        std::fs::rename(original, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, original).unwrap();
        assert_eq!(app.clone().oneshot(ticket_request("factory-a")).await.unwrap().status(), StatusCode::NOT_FOUND);
        let response = app.clone().oneshot(Request::get(format!("/v1/sessions/factory-a/artifacts/{image_id}/content?t={}", ticket["ticket"].as_str().unwrap())).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "an existing ticket must recheck storage");
        std::fs::remove_file(original).unwrap();
        std::fs::rename(moved, original).unwrap();
    }
    // ISO-BMFF major and compatible brands, not the filename, identify phone media.
    for (index, (brands, mime)) in [
        (&b"heic\0\0\0\0mif1heic"[..], "image/heic"),
        (&b"mif1\0\0\0\0heic"[..], "image/heic"),
        (&b"avif\0\0\0\0mif1"[..], "image/avif"),
        (&b"mif1\0\0\0\0"[..], "image/heif"),
        (&b"heim\0\0\0\0"[..], "image/heif"),
        (&b"heis\0\0\0\0"[..], "image/heif"),
        (&b"msf1\0\0\0\0"[..], "image/heif"),
        (&b"qt  \0\0\0\0"[..], "video/quicktime"),
        (&b"isom\0\0\0\0mp42"[..], "video/mp4"),
    ].into_iter().enumerate() {
        let mut bytes = ((8 + brands.len()) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"ftyp");
        bytes.extend_from_slice(brands);
        let response = app.clone().oneshot(send("factory-a", uuid::Uuid::from_u128(10 + index as u128), "misleading.txt", &bytes, 1)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(body["mime"], mime);
        assert_eq!(cas_store::SqliteArtifactStore::open(&root).unwrap().get(body["artifact_id"].as_str().unwrap()).unwrap().unwrap().mime, mime);
    }
    let artifact = first.unwrap();
    let store = cas_store::SqliteArtifactStore::open(&root).unwrap();
    assert_eq!(store.get(artifact["artifact_id"].as_str().unwrap()).unwrap().unwrap().mime, "text/plain");
    store.revoke(image_id, "supervisor", "Harmless preview cleanup").unwrap();
    assert_eq!(app.clone().oneshot(ticket_request("factory-a")).await.unwrap().status(), StatusCode::NOT_FOUND);
    let old_ticket = Request::get(format!("/v1/sessions/factory-a/artifacts/{image_id}/content?t={}", ticket["ticket"].as_str().unwrap()));
    assert_eq!(app.oneshot(old_ticket.body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::NOT_FOUND);
}

/// Terminal facts survive metadata deletion and hub restart; a replacement
/// with the same name cannot inherit the old generation's end state.
#[test]
fn cec1_session_end_projection_survives_cleanup_without_ending_a_replacement() {
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("ended-project");
    let cas_root = init_cas_dir(&project).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[project]\ncanonical_id = \"ended-catalog-project\"\n").unwrap();
    let account = env.home().join("recorded-claude");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"ended@example.test"}}"#).unwrap();
    let agents = SqliteAgentStore::open(&cas_root).unwrap();
    agents.init().unwrap();
    let mut agent = cas_types::Agent::new("ended-supervisor".into(), "supervisor-a".into());
    agent.role = cas_types::AgentRole::Supervisor;
    agent.factory_session = Some("ended-session".into());
    agent.metadata.extend([
        ("supervisor_cli".into(), "claude".into()),
        ("supervisor_account_harness".into(), "claude".into()),
        ("supervisor_account_dir".into(), account.to_string_lossy().into_owned()),
    ]);
    agents.register(&agent).unwrap();
    let manager = factory_test_host().session_manager();
    let mut metadata = factory_test_host().create_metadata("ended-session", std::process::id(), "supervisor-a", &[], None, project.to_str(), Some(4173));
    metadata.created_at = "2026-10-28T15:00:00Z".into();
    manager.save_metadata(&metadata).unwrap();
    let outcome = SessionEndOutcome {
        at: "2026-10-28T15:24:00Z".into(), reason: "prompt_input_exit".into(),
        workers_stopped: vec!["worker-a".into(), "worker-b".into()],
        orphans: vec!["worker-c".into()], unverified: vec!["worker-d".into()],
        worker_states: vec!["worker-a: tasks=[cas-work in_progress]; dirty_files=1; unpushed_commits=1; stopped".into()],
    };
    manager.record_ended(&metadata.name, outcome.clone()).unwrap();
    let rows = LocalSessionReadModel::default().list_sessions().unwrap();
    assert_eq!(rows[0].ended, Some(outcome.clone()));
    assert_eq!(rows[0].harness.as_deref(), Some("claude"));
    assert_eq!(rows[0].account_email.as_deref(), Some("ended@example.test"));
    assert_eq!(rows[0].project.as_deref(), Some("ended-catalog-project"));
    assert_eq!(rows[0].machine_online, Some(false));
    manager.remove_metadata(&metadata.name).unwrap();
    assert!(manager.list_sessions_read_only().unwrap().is_empty());
    let rows = LocalSessionReadModel::default().list_sessions().unwrap();
    assert!(super::server::supervisor_sessions(rows.clone(), false).is_empty(), "ended history is readable but never listed in Commander");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].ended, Some(outcome));
    assert_eq!(rows[0].liveness, DaemonLiveness::StaleMetadata);
    assert_eq!(rows[0].workers, vec!["worker-c"]);
    assert_eq!(rows[0].supervisor, "supervisor-a");
    assert_eq!(rows[0].harness.as_deref(), Some("claude"));
    assert_eq!(rows[0].account_email.as_deref(), Some("ended@example.test"));
    assert_eq!(rows[0].project.as_deref(), Some("ended-catalog-project"));
    assert_eq!(rows[0].machine_online, Some(false));
    assert!(rows[0].ws_port.is_none());
    metadata.created_at = "2026-10-28T16:00:00Z".into();
    manager.save_metadata(&metadata).unwrap();
    let rows = LocalSessionReadModel::default().list_sessions().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].ended.is_none());
    assert_eq!(rows[0].machine_online, Some(true));
}

#[path = "accounts_route_tests.rs"]
mod accounts_route_tests;

/// cas-b521: Commander reads a command's retained receipt after its daemon is gone.
mod retained_command_receipts {
    use super::*;
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    use crate::store::supervisor_commands::{Write, write};

    struct Device { signing: SigningKey, credential: String, id: String }
    struct Fixture { _env: crate::test_env_guard::TestEnvGuard, _hub: tempfile::TempDir, app: axum::Router, root: std::path::PathBuf, project: std::path::PathBuf, devices: [Device; 2] }

    fn fixture() -> Fixture {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        let root = crate::store::init_cas_dir(&project).unwrap();
        let hub = private_tempdir();
        let auth = AuthStore::open(hub.path().join("hub"), "machine-test").unwrap();
        let devices = [0, 1].map(|_| {
            let signing = SigningKey::random(&mut OsRng);
            let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), Utc::now()).unwrap();
            let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
            exchange.public_key_jwk = public_jwk(&signing);
            let paired = auth.exchange_pairing(exchange, Utc::now()).unwrap();
            Device { signing, credential: paired.credential, id: paired.device_id }
        });
        let events = MachineEventBus::new(16);
        let app = router(HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])), Arc::new(PreAuthAuthorizer),
            MachineIdentity { id: "machine-test".into() }, DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
        ).with_auth(auth));
        Fixture { _env: env, _hub: hub, app, root, project, devices }
    }

    /// Record one birth of `name`. An orderly teardown keeps its end receipt
    /// and unlinks metadata while its PID still runs; a crash leaves metadata.
    fn birth(f: &Fixture, name: &str, pid: u32, starttime: Option<u64>, ended: bool) -> serde_json::Value {
        let manager = factory_test_host().session_manager();
        let mut metadata = factory_test_host().create_metadata(name, pid, "lead", &[], None, f.project.to_str(), None);
        metadata.daemon_pid_starttime = starttime;
        manager.save_daemon_metadata(metadata, &f.root).unwrap();
        if ended {
            manager.record_ended(name, SessionEndOutcome {
                at: Utc::now().to_rfc3339(), reason: "prompt_input_exit".into(), workers_stopped: vec![],
                worker_states: vec![], orphans: vec![], unverified: vec![],
            }).unwrap();
            manager.remove_metadata(name).unwrap();
        }
        serde_json::json!({"daemon_pid": pid, "daemon_pid_starttime": starttime})
    }

    fn command(f: &Fixture, name: &str, client_ref: &str, phase: &str, birth: serde_json::Value) {
        command_as(f, name, "lead", client_ref, phase, false, birth);
    }

    fn command_as(f: &Fixture, name: &str, supervisor: &str, client_ref: &str, phase: &str, interactive: bool, birth: serde_json::Value) {
        let row = serde_json::json!({"receipt":{"device_id":f.devices[0].id,"client_ref":client_ref,"command":"model","phase":phase,"detail":"stored","output":"","interactive":interactive},
            "at":Utc::now(),"before":"","before_command":"","reload_before":null,"birth":birth});
        assert!(write(&f.root, name, supervisor, &row, Write::Reserve).unwrap());
    }

    fn dead_pid() -> u32 {
        let mut gone = crate::bounded_process::Command::new("true").spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        pid
    }

    async fn get(f: &Fixture, device: usize, path: &str) -> (StatusCode, serde_json::Value) {
        let device = &f.devices[device];
        let request = Request::get(path)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", device.credential))
            .header("dpop", sign_dpop(&device.signing, &device.credential, "GET", path, Utc::now(), &uuid::Uuid::new_v4().to_string()))
            .body(Body::empty()).unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn orderly_exit_shows_refused_while_the_daemon_pid_is_alive() {
        let f = fixture();
        let pid = std::process::id();
        let birth = birth(&f, "orderly", pid, cas_runtime::server_signals::read_pid_starttime(pid), true);
        command(&f, "orderly", "cmd-abandoned", "refused", birth);
        let before = std::fs::read(f.root.join("cas.db")).unwrap();
        let (status, receipt) = get(&f, 0, "/v1/sessions/orderly/commands/cmd-abandoned").await;
        assert_eq!((status, receipt["phase"].as_str()), (StatusCode::OK, Some("refused")));
        assert_eq!(std::fs::read(f.root.join("cas.db")).unwrap(), before, "the reader never writes the project store");
    }

    #[tokio::test]
    async fn crashed_daemon_queued_command_of_its_birth_shows_not_sent() {
        let f = fixture();
        let mut gone = crate::bounded_process::Command::new("true").spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        let birth = birth(&f, "crashed", pid, Some(42), false);
        command(&f, "crashed", "cmd-queued", "queued", birth);
        let (status, receipt) = get(&f, 0, "/v1/sessions/crashed/commands/cmd-queued").await;
        assert_eq!((status, receipt["phase"].as_str()), (StatusCode::OK, Some("refused")));
    }

    #[tokio::test]
    async fn other_device_gets_not_found_and_a_live_queued_command_is_a_conflict() {
        let f = fixture();
        let pid = std::process::id();
        let birth = birth(&f, "live", pid, cas_runtime::server_signals::read_pid_starttime(pid), false);
        command(&f, "live", "cmd-queued", "queued", birth);
        let path = "/v1/sessions/live/commands/cmd-queued";
        assert_eq!(get(&f, 1, path).await, (StatusCode::NOT_FOUND, serde_json::json!({"error":"not_found"})));
        assert_eq!(get(&f, 0, path).await.0, StatusCode::CONFLICT);
    }

    /// DESIGN-v2 §5: a stored terminal outcome is final even while its daemon
    /// runs, and every miss, including unreadable bytes, is the same 404.
    #[tokio::test]
    async fn terminal_rows_return_as_stored_and_every_miss_is_not_found() {
        let f = fixture();
        let pid = std::process::id();
        let birth = birth(&f, "live", pid, cas_runtime::server_signals::read_pid_starttime(pid), false);
        command_as(&f, "live", "lead", "cmd-observed", "observed", true, birth.clone());
        command(&f, "live", "cmd-unreadable", "refused", birth);
        rusqlite::Connection::open(f.root.join("cas.db")).unwrap().execute(
            "UPDATE metadata SET value = '{not json' WHERE json_extract(value, '$.receipt.client_ref') = 'cmd-unreadable'", []).unwrap();
        let (status, receipt) = get(&f, 0, "/v1/sessions/live/commands/cmd-observed").await;
        assert_eq!((status, receipt["phase"].as_str(), receipt["interactive"].as_bool()), (StatusCode::OK, Some("observed"), Some(false)));
        let missing = (StatusCode::NOT_FOUND, serde_json::json!({"error":"not_found"}));
        for path in ["/v1/sessions/live/commands/cmd-unreadable", "/v1/sessions/live/commands/cmd-absent", "/v1/sessions/../commands/cmd-observed"] {
            assert_eq!(get(&f, 0, path).await, missing, "{path}");
        }
    }

    /// DESIGN-v2 §3-§4: one recorded birth decides an open row. A queued row
    /// of a foreign birth, or without a start time to prove its birth, is
    /// uncertain; a newer same-name birth owns the name, so the older birth's
    /// rows are not consulted.
    #[tokio::test]
    async fn one_recorded_birth_decides_queued_rows() {
        let f = fixture();
        let foreign = birth(&f, "foreign", dead_pid(), Some(42), false);
        let mut other = foreign.clone();
        other["daemon_pid_starttime"] = serde_json::json!(43);
        command(&f, "foreign", "cmd-queued", "queued", other);
        let unproven = birth(&f, "unproven", dead_pid(), None, false);
        command(&f, "unproven", "cmd-queued", "queued", unproven);
        for name in ["foreign", "unproven"] {
            let (status, receipt) = get(&f, 0, &format!("/v1/sessions/{name}/commands/cmd-queued")).await;
            assert_eq!((status, receipt["phase"].as_str()), (StatusCode::OK, Some("unconfirmed")), "{name}");
        }
        let earlier = birth(&f, "reused", dead_pid(), Some(7), true);
        command(&f, "reused", "cmd-earlier", "refused", earlier);
        let pid = std::process::id();
        let mut replacement = factory_test_host().create_metadata("reused", pid, "lead-2", &[], None, f.project.to_str(), None);
        replacement.daemon_pid_starttime = cas_runtime::server_signals::read_pid_starttime(pid);
        factory_test_host().session_manager().save_daemon_metadata(replacement, &f.root).unwrap();
        assert_eq!(get(&f, 0, "/v1/sessions/reused/commands/cmd-earlier").await.0, StatusCode::NOT_FOUND);
    }
}
