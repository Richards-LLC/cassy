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
use crate::ui::factory::{
    ClientMessage, DaemonMessage, PROTOCOL_VERSION, PaneBootstrap, PaneInfo, PaneKind,
    SessionState, daemon_capabilities,
};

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

/// The catalog follows each recorded supervisor account, never the hub's
/// provider environment; a machine-only pairing cannot read those identities.
#[tokio::test]
async fn conversation_catalog_uses_recorded_accounts_and_session_read_scope_cas_c021() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    use crate::ui::factory::create_metadata;

    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let claude = home.join("claude-account");
    let codex = home.join("codex-account");
    for dir in [&claude, &codex, &home.join(".codex")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::write(home.join(".grok/.cas-grok-usage.json"), r#"{"observed_at":"2026-01-01T00:00:00Z","windows":[{"name":"weekly","used_percent":12.5,"reset_at":"2099-01-01T00:00:00Z"}]}"#).unwrap();
    std::fs::write(claude.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"claude@example.test"}}"#).unwrap();
    std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"default-claude@example.test"}}"#).unwrap();
    let project = home.join("project");
    let cas_root = init_cas_dir(&project).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[project]\ncanonical_id = \"catalog-project\"\n").unwrap();
    let unrelated = init_cas_dir(&home.join("unrelated")).unwrap();
    env.set("CAS_ROOT", unrelated);
    let agents = SqliteAgentStore::open(&cas_root).unwrap();
    agents.init().unwrap();
    // Codex has no proven non-secret email source. Its recorded account
    // directory is enough for catalog coverage; no token fixture is needed.
    let cases = [
        ("claude", "claude", Some(claude.clone()), Some("claude@example.test")),
        ("codex", "codex", Some(codex.clone()), None),
        ("default-claude", "claude", Some(home.join(".claude")), Some("default-claude@example.test")),
        ("default-codex", "codex", Some(home.join(".codex")), None),
        ("grok", "grok", None, None),
        ("opencode", "opencode", None, None),
        ("legacy", "claude", None, None),
        ("unknown", "new-harness", None, None),
    ];
    let mut sessions = Vec::new();
    for (name, harness, selector, _) in &cases {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        env.set("CLAUDE_CONFIG_DIR", &claude);
        env.set("CODEX_HOME", &codex);
        if name.starts_with("default-") {
            env.remove("CLAUDE_CONFIG_DIR");
            env.remove("CODEX_HOME");
        }
        let mut agent = cas_types::Agent::new(format!("catalog-{name}"), name.to_string());
        agent.role = cas_types::AgentRole::Supervisor;
        agent.factory_session = Some(name.to_string());
        crate::mcp::daemon::apply_factory_worker_metadata(&mut agent, None);
        if *name == "legacy" {
            // Old registrations have a selector but no proven provider binding.
            agent.metadata.remove("supervisor_account_harness");
        } else {
            assert_eq!(agent.metadata.get("supervisor_account_dir").map(std::path::PathBuf::from), *selector, "{name}: registration records only this harness's selector");
        }
        agents.register(&agent).unwrap();
        sessions.push(SessionInfo {
            name: name.to_string(),
            metadata: create_metadata(name, std::process::id(), name, &[], None, project.to_str(), Some(4173)),
            is_running: true,
            socket_exists: true,
        });
    }
    // Valid but unrelated ambient accounts must not fill in legacy identities.
    env.set("CLAUDE_CONFIG_DIR", &codex);
    env.set("CODEX_HOME", &claude);
    let projected = LocalSessionReadModel::default().project(&sessions);
    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let pair = |scopes: std::collections::BTreeSet<Scope>| {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), Utc::now()).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        (signing, auth.exchange_pairing(exchange, Utc::now()).unwrap())
    };
    let readers = [pair([Scope::SessionRead].into_iter().collect()), pair([Scope::MachineRead].into_iter().collect())];
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(projected)),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    for (index, (signing, credential)) in readers.iter().enumerate() {
        let response = app.clone().oneshot(Request::get("/v1/sessions")
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", credential.credential))
            .header("dpop", sign_dpop(signing, &credential.credential, "GET", "/v1/sessions", Utc::now(), &uuid::Uuid::from_u128(index as u128 + 1).to_string()))
            .body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        if index == 1 {
            // The session catalog's existing missing-scope response is bare 401.
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert!(!String::from_utf8_lossy(&bytes).contains("account_email"));
            continue;
        }
        assert_eq!(status, StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let rows = body["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), cases.len());
        for (name, harness, _, email) in &cases {
            let row = rows.iter().find(|row| row["name"] == *name).unwrap();
            assert_eq!(row["harness"].as_str(), (*harness != "new-harness").then_some(*harness), "{name}");
            assert_eq!(row["account_email"].as_str(), *email, "{name}");
            assert_eq!(row["project"], "catalog-project");
            assert_eq!(row["machine_online"], true);
            if email.is_none() { assert!(row.get("account_email").is_none(), "{name}: unknown email is omitted"); }
        }
        let row = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
        for (name, key) in [("default-claude", Some("claude:main")), ("default-codex", Some("codex:main")), ("grok", Some("grok:default")), ("claude", None), ("legacy", None), ("opencode", None)] {
            assert_eq!(row(name)["account"].as_str(), key, "{name}");
        }
        assert_eq!(row("default-claude")["usage"]["source"], "Claude Code statusline snapshot");
        assert_eq!(row("default-codex")["usage"]["source"], "Codex session snapshot");
        assert_eq!(row("grok")["usage"], serde_json::json!({"source":"Grok's usage panel","read_at":"2026-01-01T00:00:00Z",
            "windows":[{"name":"weekly","used_percent":12.5,"resets_at":"2099-01-01T00:00:00Z"}]}));
        assert!(row("opencode").get("usage").is_none() && row("legacy").get("usage").is_none());
    }

    // With the home gateway on, Claude and Codex usage is the gateway's reading of each login,
    // from one dashboard read shared by every session, not a read per session.
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dashboard = format!("http://{}", listener.local_addr().unwrap());
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = reads.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap_or_default().to_string();
            let body = if line.starts_with("GET /v0/management/auth-files ") {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                serde_json::json!({"files": [{"provider": "claude", "email": "default-claude@example.test", "quota": {
                    "observed_at": "2026-12-10T12:00:00Z", "signals": {
                        "Anthropic-Ratelimit-Unified-5h-Utilization": "0.25", "Anthropic-Ratelimit-Unified-5h-Reset": "4102444800"}}}]})
            } else {
                serde_json::json!({"items": []})
            }.to_string();
            let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    let key = home.join("admin.key");
    std::fs::write(&key, "admin-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::create_dir_all(home.join(".cas")).unwrap();
    std::fs::write(home.join(".cas/config.toml"), format!("[factory.gateway]\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n", key.display())).unwrap();
    let on_gateway: std::collections::HashMap<_, _> = LocalSessionReadModel::default().project(&sessions).into_iter()
        .map(|row| (row.name, serde_json::to_value(row.usage).unwrap())).collect();
    assert_eq!(on_gateway["default-claude"], serde_json::json!({"source":"Home gateway","read_at":"2026-12-10T12:00:00Z",
        "windows":[{"name":"5h","used_percent":25.0,"resets_at":"2100-01-01T00:00:00Z"}]}));
    assert_eq!(on_gateway["default-codex"], serde_json::json!({"source":"Home gateway","windows":[],"reason":"Not on the home gateway: no usage reading."}));
    assert_eq!(on_gateway["grok"]["source"], "Grok's usage panel", "Grok has no gateway");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "one dashboard read for every session");
}

/// cas-5e53: an already-open SSE grant must end after another auth-store
/// process revokes its device, even with no event traffic or browser heartbeat.
#[tokio::test]
async fn installation_revoke_ends_open_sse_and_refuses_inventory_credential() {
    installation_revoke_sse(false).await;
}

#[tokio::test]
async fn installation_revoke_ends_idle_live_sse_after_replay_complete_cas_2b3a5() {
    installation_revoke_sse(true).await;
}

async fn installation_revoke_sse(drain_replay: bool) {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let now = Utc::now();
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let next_proof_id = std::cell::Cell::new(6u128);
    let request = |path: &str| {
        let proof_id = next_proof_id.get();
        next_proof_id.set(proof_id + 1);
        Request::get(path)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", credential.credential))
            .header("dpop", sign_dpop(&signing, &credential.credential, "GET", path, Utc::now(), &uuid::Uuid::from_u128(proof_id).to_string()))
            .body(Body::empty()).unwrap()
    };
    let inventory = app.clone().oneshot(request("/v1/auth/devices")).await.unwrap();
    assert_eq!(inventory.status(), StatusCode::OK);
    let devices: serde_json::Value = serde_json::from_slice(&to_bytes(inventory.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(devices[0]["device_id"], credential.device_id);
    assert_eq!(devices[0]["account_enrollment"]["state"], "unenrolled");
    let opened = app.clone().oneshot(request("/v1/events")).await.unwrap();
    assert_eq!(opened.status(), StatusCode::OK);
    let mut stream = opened.into_body().into_data_stream();
    if drain_replay {
        let mut received = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !received.contains("event: replay_complete") {
                let frame = stream.next().await.expect("authorized replay stays open").unwrap();
                received.push_str(std::str::from_utf8(&frame).unwrap());
            }
        }).await.expect("metadata and complete marker arrive before revocation");
        assert!(received.contains("event: stream_metadata"));
    }
    let other_process = AuthStore::open(&root, "machine-test").unwrap();
    other_process.revoke_device(&credential.device_id, Utc::now()).unwrap();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await.expect("SSE must terminate without a heartbeat");
    assert!(ended.is_none());
    assert_eq!(app.oneshot(request("/v1/auth/devices")).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

/// cas-0b3d: a paired browser's usage post is kept under its device, a
/// repeat replaces rather than adds, and a batch with one bad row is refused.
#[tokio::test]
async fn commander_usage_post_is_device_keyed_idempotent_and_validated() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), Utc::now()).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, Utc::now()).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let post = |body: String| Request::post("/v1/usage")
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .header("authorization", format!("DPoP {}", credential.credential))
        .header("dpop", sign_dpop(&signing, &credential.credential, "POST", "/v1/usage", Utc::now(), &uuid::Uuid::new_v4().to_string()))
        .body(Body::from(body)).unwrap();
    let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
    let row = |action: &str, journey: &str, count: u64| serde_json::json!({"day": today, "action": action, "journey": journey, "count": count});
    let batch = serde_json::json!({"entries": [row("reply.typed", "HUB-J5", 3)]}).to_string();
    for _ in 0..2 {
        assert_eq!(app.clone().oneshot(post(batch.clone())).await.unwrap().status(), StatusCode::OK);
    }
    let bad = serde_json::json!({"entries": [row("reply.typed", "HUB-J5", 9), row("Reply typed", "HUB-J5", 1)]}).to_string();
    let refused = app.clone().oneshot(post(bad)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let ledger = super::usage::read_ledger(&root).unwrap().unwrap();
    assert_eq!(ledger.devices.keys().collect::<Vec<_>>(), vec![&credential.device_id]);
    assert_eq!(super::usage::journey_totals(&ledger, Utc::now().date_naive(), 1).get("HUB-J5"), Some(&3));
    let unsigned = Request::post("/v1/usage").header("origin", "https://controller.example")
        .header("content-type", "application/json").body(Body::from(batch)).unwrap();
    assert_eq!(app.oneshot(unsigned).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

/// cas-64fb9: the browser that launched a session reports how long its dialog
/// stayed open; the launch scope gates it and the body is two bounded numbers
/// and the session's name.
#[tokio::test]
async fn launch_timing_report_needs_the_launch_scope_and_a_bounded_body() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let auth = AuthStore::open(&temp.path().join("hub"), "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let pair = |scopes: std::collections::BTreeSet<Scope>| {
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), Utc::now()).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        auth.exchange_pairing(exchange, Utc::now()).unwrap()
    };
    let launcher = pair([Scope::MachineRead, Scope::SessionLaunch].into_iter().collect());
    let reader = pair(Scope::default_read_only());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let post = |credential: Option<&str>, body: &str| {
        let mut request = Request::post("/v1/launch/timings")
            .header("origin", "https://controller.example")
            .header("content-type", "application/json");
        if let Some(credential) = credential {
            request = request
                .header("authorization", format!("DPoP {credential}"))
                .header("dpop", sign_dpop(&signing, credential, "POST", "/v1/launch/timings", Utc::now(), &uuid::Uuid::new_v4().to_string()));
        }
        request.body(Body::from(body.to_owned())).unwrap()
    };
    let report = |session: &str, accepted: u64, closed: u64| format!(r#"{{"session":"{session}","click_to_accepted_ms":{accepted},"click_to_close_ms":{closed}}}"#);
    let status = |credential: Option<&str>, body: String| {
        let app = app.clone();
        let request = post(credential, &body);
        async move { app.oneshot(request).await.unwrap() }
    };

    let taken = status(Some(launcher.credential.as_str()), report("swift-fox-3", 900, 9_000)).await;
    assert_eq!(taken.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(taken.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["recorded"], false, "this test process keeps no timings store, so nothing is written");
    for (body, want) in [
        (report("../escape", 1, 2), StatusCode::BAD_REQUEST),
        (report("swift-fox-3", 1, 600_001), StatusCode::BAD_REQUEST),
        (report("swift-fox-3", 1, 2).replace('}', r#","note":"free text"}"#), StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"session":"swift-fox-3","click_to_accepted_ms":-1,"click_to_close_ms":2}"#.to_owned(), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        assert_eq!(status(Some(launcher.credential.as_str()), body.clone()).await.status(), want, "{body}");
    }
    assert_eq!(status(Some(reader.credential.as_str()), report("swift-fox-3", 1, 2)).await.status(), StatusCode::UNAUTHORIZED, "a read-only pairing launched nothing");
    assert_eq!(status(None, report("swift-fox-3", 1, 2)).await.status(), StatusCode::UNAUTHORIZED);
}

/// cas-3786: Commander's model picker reads the session's own harness list with
/// pane:read, and a source that stops reading keeps the earlier list.
#[tokio::test]
async fn session_models_route_serves_pane_read_and_keeps_the_last_list_cas_3786() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let env = crate::test_support::TestEnvGuard::temp_home();
    let cache = env.home().join(".codex/models_cache.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, serde_json::json!({"models":[{"slug":"gpt-6.2-sol","display_name":"GPT-6.2-Sol","visibility":"list",
        "supported_reasoning_levels":[{"effort":"high"},{"effort":"low"}],"service_tiers":[{"id":"priority","name":"Fast"}]}]}).to_string()).unwrap();
    let mut row = fixture_session("lead");
    row.harness = Some("codex".into());
    row.model = Some("gpt-6.2-sol".into());
    row.effort = Some("high".into());
    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let pair = |scopes: std::collections::BTreeSet<Scope>| {
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), Utc::now()).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        auth.exchange_pairing(exchange, Utc::now()).unwrap()
    };
    let reader = pair(Scope::default_read_only());
    let blind = pair([Scope::MachineRead, Scope::SessionRead].into_iter().collect());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![row])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let get = |path: &str, credential: &str| {
        let request = Request::get(path)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {credential}"))
            .header("dpop", sign_dpop(&signing, credential, "GET", path, Utc::now(), &uuid::Uuid::new_v4().to_string()))
            .body(Body::empty()).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 65536).await.unwrap();
            (status, serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default())
        }
    };

    let path = "/v1/sessions/lead/models";
    let (status, first) = get(path, &reader.credential).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((first["harness"].as_str(), first["pick_scope"].as_str(), first["stale"].as_bool()), (Some("codex"), Some("session"), Some(false)));
    assert_eq!(first["current"], serde_json::json!({"model":"gpt-6.2-sol","effort":"high"}));
    assert_eq!(first["groups"], serde_json::json!([{"models":[{"id":"gpt-6.2-sol","label":"GPT-6.2-Sol","efforts":["low","high"],
        "speeds":[{"id":"standard","label":"Standard"},{"id":"priority","label":"Fast"}]}]}]));

    std::fs::write(&cache, "{not json").unwrap();
    let (status, kept) = get(path, &reader.credential).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((kept["stale"].as_bool(), &kept["groups"], &kept["read_at"]), (Some(true), &first["groups"], &first["read_at"]));

    assert_eq!(get(path, &blind.credential).await.0, StatusCode::UNAUTHORIZED, "the list needs pane:read");
    assert_eq!(get("/v1/sessions/nope/models", &reader.credential).await.0, StatusCode::NOT_FOUND);
}

/// cas-4634: the account challenge is issued to an authenticated device,
/// and an enrollment assertion on a hub with no operator-inbox principal is
/// refused with a closed code, leaving the installation unenrolled.
#[tokio::test]
async fn account_enrollment_routes_need_a_session_and_an_enrolled_hub() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let signing = SigningKey::random(&mut OsRng);
    let now = Utc::now();
    let invitation = auth.mint_pairing("https://controller.example", Scope::default_read_only(), now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", Scope::default_read_only());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let post = |path: &str, body: &str, signed: bool| {
        let mut request = Request::post(path)
            .header("origin", "https://controller.example")
            .header("content-type", "application/json");
        if signed {
            request = request
                .header("authorization", format!("DPoP {}", credential.credential))
                .header("dpop", sign_dpop(&signing, &credential.credential, "POST", path, Utc::now(), &uuid::Uuid::from_u128(match path {
                    "/v1/auth/account/challenge" => 3,
                    "/v1/auth/account/enrollment" => 4,
                    _ => 5,
                }).to_string()));
        }
        request.body(Body::from(body.to_owned())).unwrap()
    };
    let refused = app.clone().oneshot(post("/v1/auth/account/challenge", "{}", false)).await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let issued = app.clone().oneshot(post("/v1/auth/account/challenge", "{}", true)).await.unwrap();
    assert_eq!(issued.status(), StatusCode::OK);
    let issued: serde_json::Value = serde_json::from_slice(&to_bytes(issued.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(issued["hub_id"], "machine-test");
    assert!(issued["hub_challenge"].as_str().is_some_and(|challenge| challenge.len() >= 32));
    let enrollment = app.clone().oneshot(post("/v1/auth/account/enrollment", r#"{"assertion":"a.b.c"}"#, true)).await.unwrap();
    assert_eq!(enrollment.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(enrollment.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(body["error"], "hub_not_enrolled");
    let inventory = app.oneshot(Request::get("/v1/auth/devices")
        .header("origin", "https://controller.example")
        .header("authorization", format!("DPoP {}", credential.credential))
        .header("dpop", sign_dpop(&signing, &credential.credential, "GET", "/v1/auth/devices", Utc::now(), &uuid::Uuid::from_u128(5).to_string()))
        .body(Body::empty()).unwrap()).await.unwrap();
    let devices: serde_json::Value = serde_json::from_slice(&to_bytes(inventory.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(devices[0]["account_enrollment"]["state"], "unenrolled");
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
        notification_id: 42,
        reply_to: Some(41),
        message: "From supervisor".into(),
        summary: "reply".into(),
        device_id: "phone".into(),
        operator_label: None,
        kind: crate::ui::factory::OperatorTurnKind::Answer,
        options: Vec::new(),
        attachments: Vec::new(),
        notice: None,
        reply_to_session: None,
        task_id: None,
    }).unwrap();
    assert!(super::server::operator_reply_allowed(&Some((auth, viewer)), &frame));
    assert!(!super::server::operator_reply_allowed(&None, &frame));
}

/// Hub state initialization intentionally refuses to traverse symlinked path
/// components. macOS exposes its temporary directory through `/var`, which is
/// a symlink to `/private/var`, so fixtures must start at the canonical root.
fn private_tempdir() -> tempfile::TempDir {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("temporary directory must be canonicalizable");
    tempfile::tempdir_in(parent).expect("canonical temporary fixture directory")
}

#[test]
fn h1_origin_01_pre_auth_exposes_health_only_and_rejects_mutations() {
    let auth = PreAuthAuthorizer;

    assert!(auth.authorize(&HubRequest::health()).is_allowed());
    assert!(auth.authorize(&HubRequest::sessions(None)).is_denied());
    assert!(
        auth.authorize(&HubRequest::sessions(Some("https://evil.example")))
            .is_denied()
    );
    assert!(
        auth.authorize(&HubRequest::mutation(Some("http://127.0.0.1:4173")))
            .is_denied()
    );

    let health = HealthResponse::ready();
    let json = serde_json::to_value(health).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["ready"], true);
    assert_eq!(json["build"], env!("CARGO_PKG_VERSION"));
    assert_eq!(json.as_object().unwrap().len(), 3);
}

#[test]
fn h1_tls_02_plaintext_control_is_loopback_only() {
    let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4173);
    let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 10, 22)), 4173);

    assert!(validate_control_bind(loopback, TransportSecurity::Plaintext).is_ok());
    assert!(validate_control_bind(lan, TransportSecurity::Plaintext).is_err());
    assert!(validate_control_bind(lan, TransportSecurity::Tls13).is_ok());
    assert!(
        validate_control_bind(lan, TransportSecurity::TrustedLoopbackTlsProxy).is_err(),
        "a loopback TLS proxy never authorizes a non-loopback hub listener"
    );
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
        pid_starttime: crate::mcp::daemon::read_pid_starttime(pid).unwrap_or_default(),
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
        super::death::diagnose_disconnect(Some(&identity), Some(&store))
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
        super::death::diagnose_disconnect(Some(&identity), Some(&store))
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
        super::death::diagnose_disconnect(Some(&replacement_epoch), Some(&store))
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
        pid_starttime: crate::mcp::daemon::read_pid_starttime(std::process::id()).unwrap(),
    };
    let diagnostic = super::death::diagnose_disconnect(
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

#[test]
fn h1_machine_identity_is_stable_on_disk() {
    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let store = MachineIdentityStore::new(&state_dir);

    let first = store.load_or_create().unwrap();
    let second = store.load_or_create().unwrap();

    assert_eq!(first, second);
    assert!(!first.id.is_empty());
    assert_eq!(
        std::fs::read_to_string(state_dir.join("machine-id")).unwrap(),
        first.id
    );
}

#[derive(Clone)]
struct ExactOriginReadAuthorizer(&'static str);

#[cfg(unix)]
#[tokio::test]
async fn launch_profiles_follow_the_resolved_projects_account_policy() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.remove("CAS_ROOT");
    env.remove("CODEX_HOME");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let shell = bin.join("private-shell");
    crate::test_paths::warm_stub(&shell, &format!("#!/bin/sh\nprintf '__CAS_PATH_BEGIN__{}:/usr/bin:/bin__CAS_PATH_END__'\n", bin.display()));
    env.set("SHELL", &shell);
    env.set("CAS_TEST_HUB_PATH", std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap());
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nprintf 'Logged in using ChatGPT'\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let now = chrono::Utc::now();
    for (name, used, days) in [("soon", 60.0, 1), ("spare", 10.0, 4)] {
        let folder = home.join(format!(".codex-{name}"));
        std::fs::create_dir_all(folder.join("sessions")).unwrap();
        std::fs::write(folder.join("auth.json"), "{}").unwrap();
        std::fs::write(folder.join("sessions/usage.jsonl"), serde_json::json!({
            "timestamp": now, "payload": {"rate_limits": {"primary": {
                "used_percent": used, "window_minutes": 10080,
                "resets_at": (now + chrono::Duration::days(days)).timestamp()
            }}}
        }).to_string()).unwrap();
    }
    let repos = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let project = repos.path().join("project");
    std::fs::create_dir_all(project.join(".cas")).unwrap();
    assert!(Command::new("git").args(["init", "--quiet"]).arg(&project).status().unwrap().success());
    crate::store::known_repos::ensure_host_schema().unwrap();
    crate::store::known_repos::register_repo_strict(&project).unwrap();
    let target = super::projects::list_projects(&[]).unwrap().pop().unwrap().target;
    std::fs::write(home.join(".cas/config.toml"), format!("[hub]\nlaunch_roots = [{}]\n", serde_json::to_string(repos.path()).unwrap())).unwrap();
    let browse = super::projects::LaunchTarget::Browse {
        root_id: super::projects::configured_launch_roots().unwrap()[0].id.clone(),
        path: "project".into(),
    };
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(ExactOriginReadAuthorizer("https://controller.example")),
        MachineIdentity { id: "recommendations".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ));
    // Both overrides must change the actual HTTP projection, while no target
    // retains the global most-headroom policy.
    for (query_target, config, expected) in [
        (None, "[accounts]\nselection = 'soonest-reset'\n", "spare"),
        (Some(serde_json::to_string(&target).unwrap()), "[accounts]\nselection = 'soonest-reset'\n", "soon"),
        (Some(serde_json::to_string(&target).unwrap()), "[accounts]\nselection = 'soonest-reset'\nthreshold = 50\n", "spare"),
        (Some(serde_json::to_string(&browse).unwrap()), "[accounts]\nselection = 'soonest-reset'\n", "soon"),
    ] {
        std::fs::write(project.join(".cas/config.toml"), config).unwrap();
        let query = query_target.map(|target| url::form_urlencoded::Serializer::new(String::new()).append_pair("target", &target).finish());
        let uri = format!("/v1/launch/profiles{}", query.map(|q| format!("?{q}")).unwrap_or_default());
        let response = app.clone().oneshot(Request::get(&uri).header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
        assert_eq!(body["agy"], serde_json::json!({"installed": false, "profiles": []}), "{body}");
        let chosen = body["codex"]["profiles"].as_array().unwrap().iter().find(|row| row.get("recommendation").is_some());
        assert_eq!(chosen.map(|row| row["name"].as_str().unwrap()), Some(expected), "{body}");
    }
    for target in ["not-json", r#"{"kind":"project","id":"missing"}"#, r#"{"kind":"browse","root_id":"missing","path":"../escape"}"#] {
        let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("target", target).finish();
        let response = app.clone().oneshot(Request::get(format!("/v1/launch/profiles?{query}")).header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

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
async fn h1_http_surface_is_real_and_origin_authorized() {
    let source = RecordingReadModel::with_sessions(vec![fixture_session("factory-a")]);
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(source.clone()),
        Arc::new(ExactOriginReadAuthorizer("http://127.0.0.1:4173")),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    );
    let app = router(state);

    let health = app
        .clone()
        .oneshot(Request::get("/v1/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert!(!health.headers().contains_key("access-control-allow-origin"));
    let health: serde_json::Value =
        serde_json::from_slice(&to_bytes(health.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        health,
        serde_json::json!({"schema_version": 1, "ready": true, "build": env!("CARGO_PKG_VERSION")})
    );

    let favicon = app
        .clone()
        .oneshot(
            Request::get("/commander/favicon.svg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(favicon.status(), StatusCode::OK);
    assert_eq!(favicon.headers()["content-type"], "image/svg+xml");
    assert!(
        to_bytes(favicon.into_body(), usize::MAX)
            .await
            .unwrap()
            .starts_with(b"<svg")
    );

    // cas-8951: every icon and the manifest index.html links is served.
    for (uri, content_type, magic) in [
        ("/commander/favicon-16.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/favicon-32.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/apple-touch-icon.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-192.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-512.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-maskable-192.png", "image/png", &b"\x89PNG"[..]),
        ("/commander/icon-maskable-512.png", "image/png", &b"\x89PNG"[..]),
        (
            "/commander/manifest.webmanifest",
            "application/manifest+json",
            &b"{"[..],
        ),
        (
            "/commander/cassy-tokens.css",
            "text/css; charset=utf-8",
            &b"/* Cassy Cloud design tokens"[..],
        ),
        // cas-4427: Commander's own UI and mono faces, self-hosted.
        ("/commander/inter.woff2", "font/woff2", &b"wOF2"[..]),
        ("/commander/jetbrains-mono.woff2", "font/woff2", &b"wOF2"[..]),
    ] {
        let asset = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK, "{uri}");
        assert_eq!(asset.headers()["content-type"], content_type, "{uri}");
        assert!(
            to_bytes(asset.into_body(), usize::MAX)
                .await
                .unwrap()
                .starts_with(magic),
            "{uri}"
        );
    }

    // cas-397a: built lazy chunks use the same router as fixed assets. The
    // compile-time fixtures are excluded from production binaries.
    for (uri, status, mime, cache, body) in [
        ("/commander/chunk-test-Ab12_cd3.js", StatusCode::OK, Some("text/javascript; charset=utf-8"), Some("public, max-age=31536000, immutable"), Some(&b"export const fixture = true;\n"[..])),
        ("/commander/chunk-test-Ab1-_cd3.css", StatusCode::OK, Some("text/css; charset=utf-8"), Some("public, max-age=31536000, immutable"), Some(&b".fixture { color: red; }\n"[..])),
        ("/commander/app.js", StatusCode::OK, Some("text/javascript; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/", StatusCode::OK, Some("text/html; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/theme-specimen.html?colourway=moss", StatusCode::OK, Some("text/html; charset=utf-8"), Some("no-cache, no-store, must-revalidate"), None),
        ("/commander/chunk-missing-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js.map", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.html", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.JS", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js/extra", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/../chunk-test-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test..-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/%63hunk-test-Ab12_cd3.js", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3%2Ejs", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js%00", StatusCode::NOT_FOUND, None, None, None),
        ("/commander/chunk-test-Ab12_cd3.js%2Fextra", StatusCode::NOT_FOUND, None, None, None),
    ] {
        let response = app.clone().oneshot(Request::get(uri)
            .header("content-type", "text/html") // Request MIME never controls the response.
            .body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), status, "{uri}");
        if let Some(mime) = mime {
            assert_eq!(response.headers()["content-type"], mime, "{uri}");
        }
        if let Some(cache) = cache {
            assert_eq!(response.headers()["cache-control"], cache, "{uri}");
        } else {
            assert!(!response.headers().contains_key("cache-control"), "{uri}");
        }
        if let Some(body) = body {
            assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap(), body, "{uri}");
        }
    }

    let denied = app
        .clone()
        .oneshot(Request::get("/v1/sessions").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        source.read_count(),
        0,
        "denied reads never touch session state"
    );

    for uri in ["/v1/projects", "/v1/projects/browse?root=missing", "/v1/launch/profiles"] {
        let denied = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(source.read_count(), 0);

    let denied_launch = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","profile":"main"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(denied_launch.status(), StatusCode::UNAUTHORIZED);

    let allowed = app
        .oneshot(
            Request::get("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(allowed.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["sessions"][0]["name"], "factory-a");
    assert_eq!(body["sessions"][0]["liveness"], "live");
    assert_eq!(source.read_count(), 1);
}

#[tokio::test]
async fn h4_health_cors_allows_unpaired_trusted_origins_and_preserves_paired_origins() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    assert!(!Scope::default_read_only().contains(&Scope::SessionLaunch));
    let invitation = auth
        .mint_pairing("http://127.0.0.1:4173", Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "http://127.0.0.1:4173",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session(
                "factory-a",
            )])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone())
        .with_effective_origin("http://127.0.0.1:4173"),
    );
    let authorization = format!("DPoP {}", credential.credential);
    let health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "http://127.0.0.1:4173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        health.headers()["access-control-allow-origin"],
        "http://127.0.0.1:4173"
    );
    assert_eq!(health.headers()["vary"], "Origin");
    let unpaired_trusted_health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "https://hub.petrastella.io")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unpaired_trusted_health.status(), StatusCode::OK);
    assert_eq!(
        unpaired_trusted_health.headers()["access-control-allow-origin"],
        "https://hub.petrastella.io"
    );
    assert_eq!(unpaired_trusted_health.headers()["vary"], "Origin");
    let unpaired_health = app
        .clone()
        .oneshot(
            Request::get("/v1/health")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        !unpaired_health
            .headers()
            .contains_key("access-control-allow-origin")
    );
    let health_preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/v1/health")
                .header("origin", "https://hub.petrastella.io")
                .header("access-control-request-method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        health_preflight.headers()["access-control-allow-origin"],
        "https://hub.petrastella.io"
    );
    assert_eq!(health_preflight.headers()["vary"], "Origin");
    let next_proof_id = std::cell::Cell::new(1u128);
    let proof = |method: &str, uri: &str| {
        let proof_id = next_proof_id.get();
        next_proof_id.set(proof_id + 1);
        sign_dpop(
            &signing,
            &credential.credential,
            method,
            uri,
            now,
            &uuid::Uuid::from_u128(proof_id).to_string(),
        )
    };

    let allowed = app
        .clone()
        .oneshot(
            Request::get("/v1/sessions")
                .header("host", "127.0.0.1:4173")
                .header("sec-fetch-site", "same-origin")
                .header("authorization", &authorization)
                .header("dpop", proof("GET", "/v1/sessions"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);

    let launch_denied = app
        .clone()
        .oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", &authorization)
                .header("dpop", proof("POST", "/v1/sessions"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(launch_denied.status(), StatusCode::FORBIDDEN);

    // cas-55a4: ending a session needs factory:manage, which a read-only
    // pairing does not hold; the refusal names the scope.
    let end_denied = app
        .clone()
        .oneshot(
            Request::delete("/v1/sessions/factory-a")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", &authorization)
                .header("dpop", proof("DELETE", "/v1/sessions/factory-a"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(end_denied.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(end_denied.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["required_scope"], "factory:manage");

    let extra_args = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("origin", "http://127.0.0.1:4173")
            .header("authorization", &authorization)
            .header("dpop", proof("POST", "/v1/sessions"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","args":["--cwd","/tmp/other"]}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(extra_args.status(), StatusCode::UNPROCESSABLE_ENTITY);

    for (site, host) in [
        (None, "127.0.0.1:4173"),
        (Some("cross-site"), "127.0.0.1:4173"),
        (Some("same-origin"), "127.0.0.1:9999"),
    ] {
        let mut request = Request::get("/v1/sessions")
            .header("host", host)
            .header("authorization", &authorization)
            .header("dpop", proof("GET", "/v1/sessions"));
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        assert_eq!(
            app.clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    let mutation = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/websocket-ticket")
                .header("host", "127.0.0.1:4173")
                .header("sec-fetch-site", "same-origin")
                .header("authorization", authorization)
                .header("dpop", proof("POST", "/v1/auth/websocket-ticket"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"session":"factory-a"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mutation.status(), StatusCode::UNAUTHORIZED);
    assert!(
        std::fs::read_to_string(temp.path().join("hub/audit.jsonl"))
            .unwrap()
            .contains("dpop_auth"),
        "the accepted real-browser read reaches DPoP verification and audit"
    );

    let launch_scopes: std::collections::BTreeSet<Scope> = [Scope::MachineRead, Scope::SessionLaunch].into_iter().collect();
    let invitation = auth
        .mint_pairing("http://127.0.0.1:4173", launch_scopes.clone(), Utc::now())
        .unwrap();
    let mut launch_exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "http://127.0.0.1:4173",
        launch_scopes,
    );
    launch_exchange.public_key_jwk = public_jwk(&signing);
    let launch_credential = auth.exchange_pairing(launch_exchange, Utc::now()).unwrap();
    let before_revoke = app.clone().oneshot(
        Request::post("/v1/sessions")
            .header("origin", "http://127.0.0.1:4173")
            .header("authorization", format!("DPoP {}", launch_credential.credential))
            .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"bogus"}"#))
            .unwrap(),
    ).await.unwrap();
    assert_eq!(before_revoke.status(), StatusCode::BAD_REQUEST);
    for body in [
        r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude; echo unsafe"}"#,
        r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude","name":"../escape"}"#,
    ] {
        let refused = app.clone().oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", format!("DPoP {}", launch_credential.credential))
                .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        ).await.unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    }
    auth.revoke_device(&launch_credential.device_id, chrono::Utc::now())
        .unwrap();
    let revoked_launch = app
        .oneshot(
            Request::post("/v1/sessions")
                .header("origin", "http://127.0.0.1:4173")
                .header("authorization", format!("DPoP {}", launch_credential.credential))
                .header("dpop", sign_dpop(&signing, &launch_credential.credential, "POST", "/v1/sessions", Utc::now(), &uuid::Uuid::new_v4().to_string()))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"target":{"kind":"project","id":"unknown"},"supervisor_cli":"claude"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_launch.status(), StatusCode::UNAUTHORIZED);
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
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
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
async fn h4_csp_03_commander_assets_are_self_hosted_and_strictly_sandboxed() {
    let events = MachineEventBus::new(4);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()),
        events,
    );
    let app = router(state);
    let response = app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    // Owned: the body is consumed below, and the CSP is still checked after.
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    for required in [
        "default-src 'none'",
        "script-src 'self';",
        "style-src 'self'",
        "object-src 'none'",
        "base-uri 'none'",
        "frame-ancestors 'none'",
        "form-action 'none'",
        "worker-src 'self'",
        "media-src 'self'",
        "img-src 'self' data:",
        // cas-3aff: Commander may frame a paired machine's sandboxed page.
        "frame-src 'self' https: http://127.0.0.1:*;",
    ] {
        assert!(csp.contains(required), "missing CSP directive {required}");
    }
    // pin: Native media and workers receive only these exact CSP sources.
    for (directive, expected) in [("img-src", "img-src 'self' data: blob:"),
        ("media-src", "media-src 'self'"), ("worker-src", "worker-src 'self'")] {
        let value = csp.split(';').map(str::trim)
            .find(|value| value.starts_with(&format!("{directive} "))).unwrap();
        assert_eq!(value, expected);
    }
    assert!(!csp.contains("'unsafe-inline'"));
    assert!(!csp.contains("'unsafe-eval'"));
    // cas-f285: Commander runs no WebAssembly terminal, so the CSP grants none.
    assert!(!csp.contains("wasm-unsafe-eval"));
    assert!(csp.contains("http://127.0.0.1:*"));
    assert!(csp.contains("ws://127.0.0.1:*"));
    assert!(!csp.contains(" http: "));
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = std::str::from_utf8(&body).unwrap();
    assert!(html.contains("/commander/app.js"));
    let relay_metadata =
        "name=\"cas-pairing-relay-origin\" content=\"https://petra-stella-cloud.vercel.app\"";
    assert!(html.contains(relay_metadata));
    // cas-9b7d: the cloud operator inbox is the second reviewed origin. Its
    // API is named exactly in connect-src (production, /api/operator/ only).
    let inbox_metadata =
        "name=\"cas-operator-inbox-origin\" content=\"https://petra-stella-cloud.vercel.app\"";
    assert!(html.contains(inbox_metadata));
    assert_eq!(
        csp.matches(super::server::OPERATOR_INBOX_CSP_SOURCE).count(),
        1,
        "the operator inbox API source is pinned once in connect-src: {csp}"
    );
    let connect_src = csp
        .split(';')
        .map(str::trim)
        .find(|directive| directive.starts_with("connect-src "))
        .expect("connect-src directive");
    assert_eq!(
        connect_src,
        "connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* https://petra-stella-cloud.vercel.app/api/operator/",
        "connect-src names exactly the reviewed sources"
    );
    assert!(
        !html
            .replacen(relay_metadata, "", 1)
            .replacen(inbox_metadata, "", 1)
            .contains("https://"),
        "the reviewed pairing relay and operator inbox must be the embedded page's only external origins"
    );
    assert!(!html.contains("<script>"), "inline scripts are forbidden");

    let relay_response = app
        .oneshot(
            Request::post("/api/hub/pairing/requests")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        relay_response.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "the controller hub must not grow a pairing relay or control proxy"
    );
}

#[tokio::test]
async fn h0_tls_hsts_policy_is_bound_to_server_transport_not_client_headers() {
    let state = || {
        let events = MachineEventBus::new(4);
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(4), events.clone()),
            events,
        )
    };
    let spoofed_plaintext = router(state())
        .oneshot(
            Request::get("/")
                .header("host", "machine.tail.example")
                .header("forwarded", "proto=https;host=machine.tail.example")
                .header("x-forwarded-proto", "https")
                .header("x-forwarded-host", "machine.tail.example")
                .header("tailscale-user-login", "spoof@example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spoofed_plaintext.status(), StatusCode::OK);
    assert!(
        !spoofed_plaintext
            .headers()
            .contains_key("strict-transport-security"),
        "client-controlled proxy and identity headers cannot opt plaintext into HSTS"
    );

    let tls_response =
        router(state().with_response_transport(TransportSecurity::TrustedLoopbackTlsProxy))
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
    assert_eq!(tls_response.status(), StatusCode::OK);
    let headers = tls_response.headers();
    assert_eq!(
        headers.get_all("strict-transport-security").iter().count(),
        1
    );
    assert_eq!(headers["strict-transport-security"], "max-age=31536000");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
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
        capabilities: daemon_capabilities(),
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
        expected_welcome_bytes.len() <= super::connector::COMMANDER_WELCOME_METADATA_HARD_BYTES,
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
    assert!(matches!(first.rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    assert_eq!(connector.upstream_connection_count("factory-a").await, 1);
    daemon.abort();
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
fn h1_runtime_state_is_single_instance_and_round_trips() {
    let temp = private_tempdir();
    let paths = HubRuntimePaths::new(temp.path().join("hub"));
    let first_lock = paths.acquire_instance_lock().unwrap();
    assert!(paths.acquire_instance_lock().is_err());
    let owner = paths.read_lock_owner().unwrap();
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.phase, "starting");

    let record = HubProcessRecord {
        pid: std::process::id(),
        sid: None,
        pgid: None,
        bind: "127.0.0.1".into(),
        port: 4173,
        version: env!("CARGO_PKG_VERSION").into(),
        started_at: "2026-08-09T00:00:00Z".into(),
        cgroup: None,
        launched_by: None,
        launched_at: None,
        public_url: None,
        tailscale_serve_port: None,
        tailscale_cli: None,
        tailscale_serve_target: None,
        transport_warning: None,
        nofile_limit: None,
    };
    paths.write_process_record(&record).unwrap();
    assert_eq!(paths.read_process_record().unwrap(), record);

    drop(first_lock);
    assert!(paths.read_lock_owner().is_none());
    assert!(paths.acquire_instance_lock().is_ok());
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

#[tokio::test]
async fn h2_ws_04_ticket_is_five_minute_bound_single_use_under_race() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let (_, context) = paired_context(&auth, now, Scope::default_read_only());
    let ticket = auth
        .issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now)
        .unwrap();
    assert_eq!(ticket.expires_at, now + Duration::minutes(5));

    let first = auth.clone();
    let second = auth.clone();
    let raw = ticket.ticket.clone();
    let raw_two = raw.clone();
    let (one, two) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            first.consume_ws_ticket(
                &raw,
                "https://controller.example",
                "factory-a",
                "/v1/sessions/factory-a/attach",
                now,
            )
        }),
        tokio::task::spawn_blocking(move || {
            second.consume_ws_ticket(
                &raw_two,
                "https://controller.example",
                "factory-a",
                "/v1/sessions/factory-a/attach",
                now,
            )
        })
    );
    assert_eq!(
        usize::from(one.unwrap().is_ok()) + usize::from(two.unwrap().is_ok()),
        1
    );

    let before = std::fs::read(temp.path().join("hub/auth.json")).unwrap();
    let before_restart = auth.issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now).unwrap();
    let restarted = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    assert!(restarted.consume_ws_ticket(&before_restart.ticket, "https://controller.example", "factory-a", "/v1/sessions/factory-a/attach", now).is_err());
    assert_eq!(std::fs::read(temp.path().join("hub/auth.json")).unwrap(), before);

    let expired = auth
        .issue_ws_ticket(&context, "factory-a", "/v1/sessions/factory-a/attach", now)
        .unwrap();
    assert!(
        auth.consume_ws_ticket(
            &expired.ticket,
            "https://controller.example",
            "factory-a",
            "/v1/sessions/factory-a/attach",
            now + Duration::minutes(6),
        )
        .is_err()
    );
}

/// Large legacy ticket collections must be removed without losing durable identities.
#[test]
fn hub_auth_startup_compacts_legacy_tickets_and_keeps_devices() {
    use chrono::{Duration, Utc};
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let now = Utc::now();
    let (_, context) = paired_context(&auth, now, Scope::default_read_only());
    let path = root.join("auth.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let devices = legacy["devices"].clone();
    let pairings = legacy["pairings"].clone();
    let ticket = serde_json::json!({
        "ticket_hash": "redacted-ticket", "context": context, "session": "fixture",
        "endpoint": "/v1/sessions/fixture/attach", "issued_at": now - Duration::days(30),
        "expires_at": now - Duration::days(29), "consumed_at": now - Duration::days(30)
    });
    legacy["tickets"] = serde_json::Value::Array(vec![ticket; 10_977]);
    std::fs::write(&path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    drop(auth);
    let reopened = AuthStore::open(&root, "machine-test").unwrap();
    let compact = std::fs::read(&path).unwrap();
    assert!(compact.len() < 200_000, "startup left {} bytes of legacy tickets", compact.len());
    let compact: serde_json::Value = serde_json::from_slice(&compact).unwrap();
    assert_eq!(compact["devices"], devices);
    assert_eq!(compact["pairings"], pairings);
    // pin: older CLI versions require these legacy array keys to exist.
    assert_eq!(compact["tickets"], serde_json::json!([]));
    assert_eq!(compact["dpop_jtis"], serde_json::json!([]));
    let before = std::fs::read(&path).unwrap();
    let ticket = reopened.issue_ws_ticket(&context, "fixture", "/attach", now).unwrap();
    reopened.consume_ws_ticket(&ticket.ticket, "https://controller.example", "fixture", "/attach", now).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before, "ephemeral ticket traffic must not rewrite durable state");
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

#[test]
fn h2_scope_05_missing_device_context_is_fail_closed() {
    use chrono::Utc;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let context = AuthContext::test_fixture(
        "missing-device",
        "https://controller.example",
        Scope::default_read_only(),
    );
    assert!(
        auth.issue_ws_ticket(
            &context,
            "factory-a",
            "/v1/sessions/factory-a/attach",
            Utc::now(),
        )
        .is_err()
    );
}

#[tokio::test]
async fn h2_ws_04_cli_revocation_disconnects_a_running_hub_socket() {
    use chrono::Utc;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let running_hub_auth = AuthStore::open(&state_dir, "machine-test").unwrap();
    let cli_auth = AuthStore::open(&state_dir, "machine-test").unwrap();
    let now = Utc::now();

    let signing = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let invitation = cli_auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);

    let daemon_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let daemon_port = daemon_listener.local_addr().unwrap().port();
    let (receipt_tx, receipt_rx) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(async move {
        let (stream, _) = daemon_listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let welcome = DaemonMessage::Welcome {
            session_name: "factory-a".into(),
            state: SessionState {
                focused_pane: None,
                panes: vec![],
                epic_id: None,
                epic_title: None,
                cols: 120,
                rows: 40,
            },
            scrollback: None,
            protocol_version: PROTOCOL_VERSION,
            capabilities: daemon_capabilities(),
            pane_bootstrap: Vec::new(),
            supervisor_commands: Vec::new(),
        };
        socket
            .send(WsMessage::Binary(serde_json::to_vec(&welcome).unwrap()))
            .await
            .unwrap();
        let receipt = socket.next().await.unwrap().unwrap();
        receipt_tx.send(serde_json::from_slice::<serde_json::Value>(&receipt.into_data()).unwrap()).unwrap();
        futures_util::future::pending::<()>().await;
    });

    let mut session = fixture_session("factory-a");
    session.ws_port = Some(daemon_port);
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    )
    .with_auth(running_hub_auth.clone());
    let app = router(state);
    let pairing_response = app
        .clone()
        .oneshot(
            Request::post("/v1/auth/pairing/exchange")
                .header("origin", "https://controller.example")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&exchange).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pairing_response.status(), StatusCode::OK);
    let credential: serde_json::Value = serde_json::from_slice(
        &to_bytes(pairing_response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let credential_secret = credential["credential"].as_str().unwrap();
    let device_id = credential["device_id"].as_str().unwrap().to_owned();
    let proof = sign_dpop(
        &signing,
        credential_secret,
        "GET",
        "/v1/bootstrap",
        now,
        "running-hub-context",
    );
    let context = running_hub_auth
        .authenticate_dpop(
            &format!("DPoP {credential_secret}"),
            &proof,
            "https://controller.example",
            "GET",
            "/v1/bootstrap",
            now,
        )
        .unwrap();

    let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_address = hub_listener.local_addr().unwrap();
    let hub = tokio::spawn(async move {
        axum::serve(hub_listener, app).await.unwrap();
    });

    let endpoint = "/v1/sessions/factory-a/attach";
    let ticket = running_hub_auth
        .issue_ws_ticket(&context, "factory-a", endpoint, now)
        .unwrap();
    let mut request = format!("ws://{hub_address}{endpoint}?ticket={}", ticket.ticket)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "https://controller.example".parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert!(matches!(
        socket.next().await,
        Some(Ok(WsMessage::Binary(_)))
    ));

    // A read-only viewer needs no control lease to persist attention. The
    // authenticated hub replaces a spoofed device before forwarding it.
    socket.send(WsMessage::Text(serde_json::json!({"OperatorNoticePersisted": {
        "notification_id": 76, "device_id": "forged-device"
    }}).to_string().into())).await.unwrap();
    let receipt = tokio::time::timeout(std::time::Duration::from_secs(5), receipt_rx).await.unwrap().unwrap();
    assert_eq!(receipt["OperatorNoticePersisted"]["notification_id"], 76);
    assert_eq!(receipt["OperatorNoticePersisted"]["device_id"], device_id);

    cli_auth.revoke_device(&device_id, Utc::now()).unwrap();
    let disconnected = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            match socket.next().await {
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(
        disconnected.is_ok(),
        "a CLI revocation must close an already-upgraded socket in the running hub"
    );
    daemon.abort();
    hub.abort();
}

#[test]
fn h2_audit_06_independent_process_writers_append_complete_records() {
    use chrono::Utc;
    use std::sync::Barrier;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let first = AuthStore::open(&state_dir, "machine-test").unwrap();
    let second = AuthStore::open(&state_dir, "machine-test").unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let write = |store: AuthStore, barrier: Arc<Barrier>, action: &'static str| {
        std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..64 {
                store
                    .audit(None, "allowed", action, None, None, Utc::now())
                    .unwrap();
            }
        })
    };
    let one = write(first, barrier.clone(), "first-writer");
    let two = write(second, barrier, "second-writer");
    one.join().unwrap();
    two.join().unwrap();

    let audit = std::fs::read_to_string(state_dir.join("audit.jsonl")).unwrap();
    let records = audit
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 128);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["action"] == "first-writer")
            .count(),
        64
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record["action"] == "second-writer")
            .count(),
        64
    );
}

#[test]
fn hub_audit_group_commit_rotates_and_bounds_retention() {
    use chrono::Utc;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    for _ in 0..64 {
        auth.audit(None, "allowed", "batch", None, None, Utc::now()).unwrap();
    }
    assert!(auth.audit_sync_count() < 64, "audit rows must share durability commits");
    let log = root.join(super::AUDIT_LOG_FILE);
    for _ in 0..4 {
        // A sparse file stands in for the measured 290 MB legacy log. Rotation
        // must use metadata and rename; it must not read that history.
        std::fs::OpenOptions::new().write(true).open(&log).unwrap().set_len(8 * 1024 * 1024).unwrap();
        auth.audit(None, "allowed", "after-rotation", None, None, Utc::now()).unwrap();
        let row: serde_json::Value = serde_json::from_slice(&std::fs::read(&log).unwrap()).unwrap();
        assert_eq!(row["action"], "after-rotation");
    }
    assert!(root.join("audit.jsonl.3").is_file());
    assert!(!root.join("audit.jsonl.4").exists());
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(root.join("audit.jsonl.3")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn supervisor_commands_are_a_closed_leased_control_whose_only_text_is_the_shell_line() {
    let known: ClientMessage = serde_json::from_value(serde_json::json!({
        "SupervisorCommand": { "command": "compact", "client_ref": "cmd-1", "confirmed": false }
    })).expect("an allowlisted supervisor command is exposed");
    assert_eq!(required_scope(&known), Some(Scope::PaneInput));
    assert!(!super::server::is_pane_read_message(&known));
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

#[test]
fn h2_scope_05_each_mutation_has_an_exact_scope_and_legacy_interrupt_is_forbidden() {
    use crate::ui::factory::MessageAttribution;

    let input = ClientMessage::Input {
        pane_id: "worker-1".into(),
        data: b"x".to_vec(),
    };
    let targeted = ClientMessage::InterruptPane {
        pane_id: "worker-1".into(),
    };
    let semantic = ClientMessage::SendMessage {
        target: "worker-1".into(),
        text: "status?".into(),
        summary: None,
        urgent: false,
        client_ref: None,
        in_reply_to: None,
        attribution: MessageAttribution {
            device_id: None,
            credential_id: None,
            device_label: None,
            operator_label: None,
            controller_origin: None,
            request_id: None,
            scopes: Vec::new(),
            operator_verified: false,
        },
    };
    let resize = ClientMessage::ResizePane {
        pane_id: "worker-1".into(),
        cols: 80,
        rows: 24,
    };
    let keyframe = ClientMessage::RequestPaneKeyframe {
        pane_id: "worker-1".into(),
    };
    let scrollback = ClientMessage::ScrollbackRequest {
        pane_id: "worker-1".into(),
        generation: 42,
        start_row: 0,
        count: 200,
    };
    let history = ClientMessage::ConversationHistoryRequest {
        request_id: "history-1".into(),
        before: None,
        limit: 50,
        device_id: "phone-7".into(),
    };

    assert_eq!(required_scope(&input), Some(Scope::PaneInput));
    // cas-f285: Commander never sizes a pane, so the hub exposes no resize.
    assert_eq!(required_scope(&resize), None);
    assert_eq!(required_scope(&keyframe), Some(Scope::PaneRead));
    assert_eq!(required_scope(&scrollback), Some(Scope::PaneRead));
    assert_eq!(required_scope(&history), Some(Scope::PaneRead));
    let notice_receipt = ClientMessage::OperatorNoticePersisted { notification_id: 76, device_id: "phone".into() };
    assert_eq!(required_scope(&notice_receipt), Some(Scope::PaneRead));
    assert!(super::server::is_pane_read_message(&notice_receipt));
    assert!(super::server::is_pane_read_message(&keyframe));
    assert!(super::server::is_pane_read_message(&scrollback));
    assert!(super::server::is_pane_read_message(&history));
    assert!(
        !super::server::is_pane_read_message(&resize),
        "ResizePane is not a pane read; no viewer may set pane geometry"
    );
    assert!(
        !super::server::is_pane_read_message(&input),
        "input remains a leased mutation"
    );
    assert!(
        !super::server::is_pane_read_message(&semantic),
        "SendMessage is a semantic mutation, not a pane read"
    );
    assert_eq!(required_scope(&targeted), Some(Scope::PaneInterrupt));
    assert_eq!(required_scope(&semantic), Some(Scope::MessageSend));
    assert_eq!(required_scope(&ClientMessage::Interrupt), None);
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
    *attribution = super::server::verified_attribution(&context);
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
    use super::server::PendingRefKind::{History, Send};
    // cas-3877: client_ref is browser-supplied, so the audit keeps a bounded prefix.
    let long_ref = format!("send-bad{}", "x".repeat(4000));
    let mut pending = super::server::PendingRefs::from([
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
    let refused = serde_json::to_vec(&DaemonMessage::Error {
        message: "semantic message enqueue failed: database is locked".into(),
        client_ref: Some(long_ref.clone()),
    })
    .unwrap();
    let admit = |pending: &mut super::server::PendingRefs, frame: &[u8]| {
        super::server::admit_correlated_daemon_frame(pending, "factory-1", &auth, frame)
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
    assert!(detail.contains("client_ref=send-bad") && detail.contains("database is locked"), "{detail}");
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
    let mut pending = super::server::PendingRefs::from([(
        ("factory-1".into(), "history-1".into()),
        super::server::PendingRefKind::History,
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
    assert!(super::server::admit_correlated_daemon_frame(
        &mut pending,
        "factory-1",
        &None,
        &frame
    ));
    assert!(
        pending.is_empty(),
        "the response cannot be replayed to another socket"
    );
    assert!(!super::server::admit_correlated_daemon_frame(
        &mut pending,
        "factory-1",
        &None,
        &frame
    ));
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
        schema_version: crate::ui::factory::WORK_EVENT_SCHEMA_VERSION,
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
    let legacy: crate::ui::factory::WorkEvent = serde_json::from_value(serde_json::json!({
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
        schema_version: crate::ui::factory::WORK_EVENT_SCHEMA_VERSION,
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
fn hub_history_response_summary_exposes_shape_without_turn_content() {
    let frame = serde_json::to_vec(&DaemonMessage::ConversationHistory {
        request_id: "history-2".into(),
        messages: vec![crate::ui::factory::ConversationHistoryMessage {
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
        super::server::conversation_history_summary(&frame),
        Some(("history-2".into(), 1, 0, true))
    );
}

/// cas-e8df: the attribution a Commander send carries into the daemon is
/// rebuilt from the authenticated device session. A frame that arrives with
/// spoofed labels (and even `operator_verified: true`) keeps none of them.
#[test]
fn hub_stamps_send_message_attribution_from_the_device_session_not_the_client() {
    use crate::ui::factory::MessageAttribution;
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
    *attribution = super::server::verified_attribution(&context);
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

#[test]
fn h4_lease_04_two_devices_observe_one_controller_expiry_release_and_admin_takeover() {
    use chrono::{Duration, Utc};

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let scopes: std::collections::BTreeSet<Scope> = [
        Scope::MachineRead,
        Scope::SessionRead,
        Scope::PaneRead,
        Scope::PaneInput,
        Scope::HubAdmin,
    ]
    .into_iter()
    .collect();
    let pair = |label: &str| {
        let invitation = auth
            .mint_pairing("https://controller.example", scopes.clone(), now)
            .unwrap();
        let mut exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            scopes.clone(),
        );
        exchange.device_label = label.into();
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        AuthContext {
            device_id: credential.device_id,
            credential_id: credential.credential_id,
            device_label: label.into(),
            operator_label: "test operator".into(),
            controller_origin: "https://controller.example".into(),
            scopes: scopes.clone(),
            request_id: format!("request-{label}"), preview: false,
        }
    };
    let phone = pair("phone");
    let laptop = pair("laptop");

    auth.acquire_lease(&phone, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .held_by_me
    );
    let observed = auth.lease_status(&laptop, "factory-a", now).unwrap();
    assert_eq!(observed.controller_label.as_deref(), Some("phone"));
    assert!(!observed.held_by_me);
    assert!(auth.acquire_lease(&laptop, "factory-a", now).is_err());

    auth.acquire_or_force_lease(&laptop, "factory-a", now, true)
        .unwrap();
    assert_eq!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .controller_label
            .as_deref(),
        Some("laptop")
    );
    // The phone left with a stale held-by-me cache after the laptop took
    // control. Departure cleanup must not revoke its pairing or the laptop.
    auth.release_lease(&phone, "factory-a", now).unwrap();
    assert!(auth.lease_status(&laptop, "factory-a", now).unwrap().held_by_me);
    auth.release_lease(&laptop, "factory-a", now).unwrap();
    // Repeated cleanup after the owner already left is equally harmless.
    auth.release_lease(&laptop, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&phone, "factory-a", now)
            .unwrap()
            .controller_device_id
            .is_none()
    );

    auth.acquire_lease(&phone, "factory-a", now).unwrap();
    assert!(
        auth.lease_status(&laptop, "factory-a", now + Duration::seconds(31))
            .unwrap()
            .controller_device_id
            .is_none(),
        "expired leases stop enabling every viewer"
    );
    let cli = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    cli.revoke_device(&phone.device_id, now).unwrap();
    assert!(auth.acquire_lease(&laptop, "factory-a", now).is_ok(),
        "a CLI revocation immediately releases the cached controller lease");

}

#[test]
fn h2_perm_01_rejects_loose_or_symlinked_machine_auth_state() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = private_tempdir();
        let loose = temp.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(AuthStore::open(&loose, "machine-test").is_err());

        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = temp.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(AuthStore::open(&link, "machine-test").is_err());
    }
}

#[test]
fn h2_dpop_03_proof_is_key_method_uri_ath_time_and_replay_bound() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing(
            "https://controller.example",
            Scope::default_read_only(),
            now,
        )
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let authorization = format!("DPoP {}", credential.credential);
    let persisted = std::fs::read(temp.path().join("hub/auth.json")).unwrap();
    let proof = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-1",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &proof,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_ok()
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &proof,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_err(),
        "a DPoP jti is accepted once"
    );
    assert_eq!(std::fs::read(temp.path().join("hub/auth.json")).unwrap(), persisted,
        "ordinary DPoP traffic must not rewrite durable identities");
    // cas-3b22: the old skew window accepts this proof before a restart.
    // Delay the assertion so the red run also exercises the replay itself.
    let future = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now + chrono::Duration::seconds(60), "future");
    let before_restart = auth.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now);
    // A pre-boot proof with an unused jti must also be refused: after restart
    // the previous process's in-memory replay set no longer exists.
    let pre_boot = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now, "pre-boot-unused");
    let restarted = AuthStore::open_at(temp.path().join("hub"), "machine-test", now + chrono::Duration::seconds(1)).unwrap();
    let refused = restarted.authenticate_dpop(&authorization, &pre_boot, "https://controller.example", "GET", "/v1/sessions", now + chrono::Duration::seconds(2)).unwrap_err();
    assert!(matches!(refused.downcast_ref::<super::AuthRefusal>(), Some(super::AuthRefusal::StaleProof { .. })));

    // Replaying the formerly accepted +60s proof after restarting must fail
    // even though its iat clears the boot cutoff and its jti was forgotten.
    let refused = restarted.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now + chrono::Duration::seconds(2)).unwrap_err();
    assert_eq!(refused.downcast_ref::<super::AuthRefusal>(), Some(&super::AuthRefusal::StaleProof { skew_secs: 58 }));
    assert_eq!(before_restart.unwrap_err().downcast_ref::<super::AuthRefusal>(), Some(&super::AuthRefusal::StaleProof { skew_secs: 60 }));
    // Even one second ahead is a retryable stale proof, rather than a
    // credential failure or an entry in the volatile replay set.
    let future = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now + chrono::Duration::seconds(1), "slightly-fast");
    let refused = auth.authenticate_dpop(&authorization, &future, "https://controller.example", "GET", "/v1/sessions", now).unwrap_err();
    let refusal = refused.downcast_ref::<super::AuthRefusal>().unwrap();
    assert_eq!(*refusal, super::AuthRefusal::StaleProof { skew_secs: 1 });
    assert!(refusal.retryable());

    let wrong_method = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-2",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &wrong_method,
            "https://controller.example",
            "POST",
            "/v1/sessions",
            now,
        )
        .is_err()
    );

    let mut revoked = auth.subscribe_revocations();
    auth.revoke_device(&credential.device_id, now).unwrap();
    assert_eq!(revoked.try_recv().unwrap(), credential.device_id);
    let after_revoke = sign_dpop(
        &signing,
        &credential.credential,
        "GET",
        "/v1/sessions",
        now,
        "jti-3",
    );
    assert!(
        auth.authenticate_dpop(
            &authorization,
            &after_revoke,
            "https://controller.example",
            "GET",
            "/v1/sessions",
            now,
        )
        .is_err(),
        "revocation takes effect on the next request"
    );

    let audit = std::fs::read_to_string(temp.path().join("hub/audit.jsonl")).unwrap();
    assert!(audit.contains("dpop_replay") && audit.contains("device_revoke"));
    assert!(!audit.contains(&credential.credential));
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

#[test]
fn h2_self_grant_launch_requires_full_control_is_idempotent_and_audited() {
    use chrono::Utc;
    let temp = private_tempdir();
    let root = temp.path().join("hub");
    let auth = AuthStore::open(&root, "machine-test").unwrap();
    let now = Utc::now();
    let full = [
        Scope::MachineRead,
        Scope::SessionRead,
        Scope::PaneRead,
        Scope::PaneInput,
        Scope::MessageSend,
        Scope::PaneInterrupt,
    ]
    .into_iter()
    .collect();
    let (credential, context) = paired_context(&auth, now, full);
    let before = std::fs::read_to_string(root.join(AUDIT_LOG_FILE)).unwrap();
    let scopes = auth.grant_own_session_launch(&context, now).unwrap();
    assert!(scopes.contains(&Scope::SessionLaunch));
    assert!(!scopes.contains(&Scope::FactoryManage));
    assert!(!scopes.contains(&Scope::HubAdmin));
    assert_eq!(
        auth.list_devices()
            .unwrap()
            .iter()
            .find(|device| device.device_id == credential.device_id)
            .unwrap()
            .scopes,
        scopes
    );
    assert_eq!(
        auth.grant_own_session_launch(&context, now).unwrap(),
        scopes
    );
    let audit = std::fs::read_to_string(root.join(AUDIT_LOG_FILE)).unwrap();
    assert_eq!(audit.matches("self_grant_session_launch").count(), 1);
    assert_eq!(audit.lines().count(), before.lines().count() + 1);
    assert!(audit.contains("https://controller.example"));
    let (_read_credential, read_context) = paired_context(&auth, now, Scope::default_read_only());
    assert_eq!(
        auth.grant_own_session_launch(&read_context, now)
            .unwrap_err()
            .to_string(),
        "scope denied"
    );
    assert!(
        !auth
            .list_devices()
            .unwrap()
            .iter()
            .find(|device| device.device_id == read_context.device_id)
            .unwrap()
            .scopes
            .contains(&Scope::SessionLaunch)
    );
}

#[tokio::test]
async fn h2_self_grant_http_rejects_other_scopes_and_read_only_devices() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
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
        .with_effective_origin("https://controller.example"),
    );
    for scopes in [
        Scope::default_read_only(),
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
    ] {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth
            .mint_pairing("https://controller.example", scopes.clone(), now)
            .unwrap();
        let mut exchange = PairingExchange::test_fixture(
            invitation.token,
            "machine-test",
            "https://controller.example",
            scopes.clone(),
        );
        exchange.public_key_jwk = public_jwk(&signing);
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        let send = |body: &'static str| {
            let proof = sign_dpop(
                &signing,
                &credential.credential,
                "POST",
                "/v1/auth/scopes",
                now,
                &uuid::Uuid::new_v4().to_string(),
            );
            Request::post("/v1/auth/scopes")
                .header("origin", "https://controller.example")
                .header("authorization", format!("DPoP {}", credential.credential))
                .header("dpop", proof)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap()
        };
        for body in [
            r#"{"add":["factory-manage"]}"#,
            r#"{"add":["session-launch","hub-admin"]}"#,
        ] {
            assert_eq!(
                app.clone().oneshot(send(body)).await.unwrap().status(),
                StatusCode::BAD_REQUEST
            );
        }
        let response = app
            .clone()
            .oneshot(send(r#"{"add":["session-launch"]}"#))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if scopes.contains(&Scope::PaneInput) {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
    }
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

/// `GET /v1/sessions` reported "0 workers" for a session running five, because
/// the read model trusted the session file's `workers[]` — which the factory
/// leaves empty — instead of the live roster the TUI already reads.
#[test]
fn h5_session_worker_roster_comes_from_the_live_registry_not_the_session_file() {
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    use crate::ui::factory::{SessionInfo, create_metadata};
    use cas_types::{AgentRole, AgentStatus, AgentType};

    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas_root = init_cas_dir(project.path()).unwrap();
    let session_name = "hub-roster-session";
    // A hub serves every project on the machine at once, and the process that
    // launched it carries one project's CAS_ROOT (the live hub on this machine
    // runs with cas-src's). That override must not decide which registry a
    // gabber-studio or violet_ps session's roster is read from.
    let unrelated = tempfile::tempdir().unwrap();
    let unrelated_root = init_cas_dir(unrelated.path()).unwrap();
    env.set("CAS_ROOT", &unrelated_root);
    let session = SessionInfo {
        name: session_name.to_string(),
        // Exactly what every session file on a live machine carries: no workers.
        metadata: create_metadata(
            session_name,
            std::process::id(),
            "supervisor-agent",
            &[],
            Some("cas-5d94"),
            Some(project.path().to_str().unwrap()),
            Some(4173),
        ),
        is_running: true,
        socket_exists: true,
    };

    let agents = SqliteAgentStore::open(&cas_root).unwrap();
    agents.init().unwrap();
    let mut supervisor =
        cas_types::Agent::new("roster-supervisor-id".into(), "supervisor-agent".into());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some(session_name.to_string());
    agents.register(&supervisor).unwrap();
    for index in 0..5 {
        let mut worker =
            cas_types::Agent::new(format!("roster-worker-{index}"), format!("worker-{index}"));
        worker.agent_type = AgentType::Worker;
        worker.role = AgentRole::Worker;
        worker.factory_session = Some(session_name.to_string());
        agents.register(&worker).unwrap();
    }

    let mapped = hub_session(&session);
    assert_eq!(
        mapped.workers.len(),
        5,
        "five live workers must be reported"
    );
    assert_eq!(mapped.supervisor, "supervisor-agent");
    assert!(
        !mapped.dormant,
        "a fresh registered supervisor keeps the row live"
    );
    assert_eq!(mapped.epic_id.as_deref(), Some("cas-5d94"));
    assert_eq!(mapped.liveness, DaemonLiveness::Live);

    // cas-0699: Commander reads the same per-session marker as the daemon,
    // and the next catalog read reflects Resume without caching standby.
    let model = LocalSessionReadModel::default();
    let catalog_row = || serde_json::to_value(model.project(std::slice::from_ref(&session)).remove(0)).unwrap();
    assert_eq!(catalog_row()["standby"], false);
    crate::factory_standby::enter(&cas_root, &crate::factory_standby::Standby {
        session: session_name.into(),
        since: chrono::Utc::now(),
        handoff: None,
        workers: vec![],
    }).unwrap();
    assert_eq!(catalog_row()["standby"], true);
    crate::factory_standby::clear(&cas_root, session_name).unwrap();
    assert_eq!(catalog_row()["standby"], false);

    let renewed = chrono::Utc::now();
    let passes_at = renewed + chrono::Duration::minutes(15);
    let holder = |agent_id: &str| crate::cloud::crown::Holder {
        agent_id: agent_id.into(),
        name: "soundwave".into(),
        machine: "box".into(),
        renewed_at: renewed,
        expires_at: passes_at,
        epoch: 1,
        renewal_count: 0,
    };
    assert!(catalog_row()["crown"].is_null());
    crate::cloud::crown::record(&cas_root, "cas-src", &holder("roster-supervisor-id"), renewed).unwrap();
    assert_eq!(catalog_row()["crown"]["held_by_session"], true);
    crate::cloud::crown::record(&cas_root, "cas-src", &holder("other-supervisor"), renewed).unwrap();
    let crown = catalog_row()["crown"].clone();
    assert_eq!(crown["held_by_session"], false);
    assert_eq!(crown["holder"], "soundwave");
    assert_eq!(crown["passes_at"], serde_json::to_value(passes_at).unwrap());

    let mut dead_supervisor = agents.get("roster-supervisor-id").unwrap();
    dead_supervisor.status = AgentStatus::Stale;
    dead_supervisor.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(31);
    agents.update(&dead_supervisor).unwrap();
    assert!(
        hub_session(&session).dormant,
        "a stale supervisor registry row must not keep the session visible"
    );

    // A process that still exists cannot keep a nonresponsive Hub conversation live.
    dead_supervisor.status = AgentStatus::Active;
    dead_supervisor.pid = Some(std::process::id());
    agents.update(&dead_supervisor).unwrap();
    assert!(
        hub_session(&session).dormant,
        "an old heartbeat must not be rescued by a surviving process"
    );

    // The roster carries agent names (what Commander shows), not agent ids.
    let mut names = mapped.workers.clone();
    names.sort();
    assert_eq!(
        names,
        vec!["worker-0", "worker-1", "worker-2", "worker-3", "worker-4"]
    );

    // A worker that has shut down or gone silent is not part of the roster.
    let mut shutdown = agents.get("roster-worker-0").unwrap();
    shutdown.status = AgentStatus::Shutdown;
    agents.update(&shutdown).unwrap();
    let mut stale = agents.get("roster-worker-1").unwrap();
    stale.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(31);
    agents.update(&stale).unwrap();
    assert_eq!(hub_session(&session).workers.len(), 3);

    // A session that genuinely runs no workers still reports zero, not a guess.
    let empty_project = tempfile::tempdir().unwrap();
    init_cas_dir(empty_project.path()).unwrap();
    let empty = SessionInfo {
        name: "hub-roster-empty".to_string(),
        metadata: create_metadata(
            "hub-roster-empty",
            std::process::id(),
            "supervisor-agent",
            &[],
            None,
            Some(empty_project.path().to_str().unwrap()),
            Some(4174),
        ),
        is_running: true,
        socket_exists: true,
    };
    assert!(hub_session(&empty).workers.is_empty());
    assert!(
        hub_session(&empty).dormant,
        "no registered supervisor is dormant"
    );

    // With no registry to read, the daemon roster is still better than nothing.
    let unreachable = SessionInfo {
        name: "hub-roster-fallback".to_string(),
        metadata: create_metadata(
            "hub-roster-fallback",
            std::process::id(),
            "supervisor-agent",
            &["fallback-worker".to_string()],
            None,
            None,
            Some(4175),
        ),
        is_running: true,
        socket_exists: true,
    };
    assert_eq!(hub_session(&unreachable).workers, vec!["fallback-worker"]);
    assert!(
        hub_session(&unreachable).dormant,
        "without a registry, supervisor liveness is unproven"
    );
}

/// cas-7103: the catalog lists every live supervisor-led session, even before
/// it has spawned workers; a worker-only row is never listed (cas-f285 retired
/// the `workers=1` switch, which is now ignored).
#[tokio::test]
async fn sessions_catalog_lists_live_supervisors_with_empty_rosters() {
    let mut empty_supervisor = fixture_session("empty-supervisor");
    empty_supervisor.workers.clear();
    let mut bare = fixture_session("bare-shell");
    bare.supervisor = String::new();
    bare.workers = vec!["worker-9".into()];
    let mut hung_empty = fixture_session("hung-empty");
    hung_empty.supervisor = String::new();
    hung_empty.workers.clear();
    hung_empty.liveness = DaemonLiveness::MissingEndpoint;
    let mut dormant = fixture_session("orphaned-supervisor");
    dormant.dormant = true;
    dormant.workers.clear();
    let mut stopped = fixture_session("stopped");
    stopped.liveness = DaemonLiveness::StaleMetadata;
    let source = RecordingReadModel::with_sessions(vec![
        fixture_session("factory-a"),
        empty_supervisor,
        bare,
        hung_empty,
        dormant,
        stopped,
    ]);
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(source),
        Arc::new(ExactOriginReadAuthorizer("http://127.0.0.1:4173")),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    );
    let app = router(state);

    let names = |body: serde_json::Value| -> Vec<String> {
        body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let fetch = |uri: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get(uri)
                        .header("origin", "http://127.0.0.1:4173")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<serde_json::Value>(
                &to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            )
            .unwrap()
        }
    };
    let default_catalog = fetch("/v1/sessions").await;
    assert_eq!(
        default_catalog["freshness_threshold_secs"],
        crate::mcp::tools::service::agent_liveness::WORKER_STALE_SECS
    );
    assert_eq!(default_catalog["stopped_sessions"][0]["name"], "stopped");
    assert_eq!(
        names(default_catalog),
        vec!["factory-a", "empty-supervisor", "orphaned-supervisor"]
    );
    assert_eq!(
        names(fetch("/v1/sessions?workers=0").await),
        vec!["factory-a", "empty-supervisor", "orphaned-supervisor"]
    );
    assert_eq!(
        names(fetch("/v1/sessions?workers=1").await),
        vec!["factory-a", "empty-supervisor", "orphaned-supervisor"]
    );
    assert_eq!(
        names(fetch("/v1/sessions?dormant=1").await),
        vec!["factory-a", "empty-supervisor", "orphaned-supervisor"]
    );
    assert_eq!(
        names(fetch("/v1/sessions?workers=1&dormant=1").await),
        vec!["factory-a", "empty-supervisor", "orphaned-supervisor"]
    );
}

/// cas-0140: an audit row that cannot be written refuses its request, and the
/// hub records why: in memory, in audit-health.json, and so in `cas hub
/// status` and doctor. The record outlives a restart and the next written row
/// clears it. A quiet but healthy log is not reported as a failure.
#[cfg(unix)]
#[test]
fn cas_0140_audit_writer_failure_is_visible_and_clears_after_restart() {
    use chrono::Utc;
    use std::os::unix::fs::PermissionsExt;

    let temp = private_tempdir();
    let state_dir = temp.path().join("hub");
    let log = state_dir.join(super::AUDIT_LOG_FILE);
    let health = state_dir.join(super::AUDIT_HEALTH_FILE);
    let store = AuthStore::open(&state_dir, "machine-test").unwrap();
    store.audit(None, "allowed", "before-failure", None, None, Utc::now()).unwrap();
    let report = super::audit_writer_report(&state_dir, Utc::now());
    assert_eq!(report.status, "ok");
    assert!(report.last_row_at.is_some());
    assert!(!health.exists());

    // The log stops being a private regular file: every write now fails.
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.audit(None, "allowed", "during-failure", None, None, Utc::now()).is_err());
    assert!(store.audit(None, "denied", "dpop_auth", None, None, Utc::now()).is_err());
    let recorded = store.audit_health().expect("the failure is recorded in memory");
    assert_eq!(recorded.failures, 2);
    assert_eq!(recorded.last_action, "dpop_auth");
    assert_eq!(super::read_audit_health(&state_dir).unwrap(), Some(recorded.clone()));
    let report = super::audit_writer_report(&state_dir, Utc::now());
    assert!(report.is_failure());

    // A restarted hub still reports it until a row lands.
    drop(store);
    let restarted = AuthStore::open(&state_dir, "machine-test").unwrap();
    assert_eq!(restarted.audit_health(), Some(recorded));
    assert!(super::audit_writer_report(&state_dir, Utc::now()).is_failure());

    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600)).unwrap();
    restarted.audit(None, "allowed", "after-restart", None, None, Utc::now()).unwrap();
    assert_eq!(restarted.audit_health(), None);
    assert!(!health.exists(), "the first written row clears the failure record");
    assert_eq!(super::audit_writer_report(&state_dir, Utc::now()).status, "ok");
    let actions = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["action"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(actions, ["before-failure", "after-restart"]);
}

/// cas-d636: the soundwave denials (2026-09-26 22:58:05Z) were proofs signed
/// before the phone slept and sent when it woke, 266 s later. A stale proof is
/// now refused as `stale_proof` (retryable, with the skew in its audit row),
/// and a fresh proof from the same pairing recovers at once. Only a
/// definitive refusal (revoked) reads as one.
#[test]
fn cas_d636_a_stale_proof_is_a_retryable_refusal_and_a_fresh_proof_recovers() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing("https://controller.example", Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let authorization = format!("DPoP {}", credential.credential);
    let authenticate = |proof: &str| {
        auth.authenticate_dpop(&authorization, proof, "https://controller.example", "GET", "/v1/machine", now)
    };
    let refused = |proof: &str| *authenticate(proof).unwrap_err().downcast_ref::<AuthRefusal>().expect("a typed refusal");

    let asleep = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now - Duration::seconds(266), "slept");
    let stale = refused(&asleep);
    assert_eq!(stale, AuthRefusal::StaleProof { skew_secs: -266 });
    assert!(stale.retryable());
    assert_eq!(stale.code(), "stale_proof");
    assert_eq!(stale.dpop_error(), "invalid_dpop_proof");

    let fresh = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now, "woke");
    authenticate(&fresh).expect("a fresh proof from the same pairing recovers");
    assert_eq!(refused(&fresh), AuthRefusal::ProofReplay);
    let wrong_target = sign_dpop(&signing, &credential.credential, "GET", "/v1/sessions", now, "target");
    assert_eq!(refused(&wrong_target), AuthRefusal::InvalidProof);
    let other_key = SigningKey::random(&mut OsRng);
    let foreign = sign_dpop(&other_key, &credential.credential, "GET", "/v1/machine", now, "foreign");
    assert_eq!(refused(&foreign), AuthRefusal::KeyMismatch);
    assert!(!AuthRefusal::KeyMismatch.retryable());

    auth.revoke_device(&credential.device_id, now).unwrap();
    let after_revoke = sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now, "revoked");
    let revoked = refused(&after_revoke);
    assert_eq!(revoked, AuthRefusal::Revoked);
    assert_eq!(revoked.dpop_error(), "invalid_token");
    assert!(!revoked.retryable());
    let unknown = auth
        .authenticate_dpop("DPoP not-a-credential", &after_revoke, "https://controller.example", "GET", "/v1/machine", now)
        .unwrap_err();
    assert_eq!(unknown.downcast_ref::<AuthRefusal>(), Some(&AuthRefusal::UnknownCredential));

    // Every denial names its reason in the audit log; the stale one its skew.
    let rows = std::fs::read_to_string(temp.path().join("hub/audit.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["outcome"] == "denied")
        .map(|row| (row["action"].as_str().unwrap().to_owned(), row["reason"].as_str().unwrap().to_owned(), row["detail"].as_str().map(str::to_owned)))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("dpop_auth".to_owned(), "stale_proof".to_owned(), Some("proof iat 266s behind the hub clock".to_owned())),
            ("dpop_replay".to_owned(), "proof_replay".to_owned(), None),
            ("dpop_auth".to_owned(), "invalid_proof".to_owned(), None),
            ("dpop_auth".to_owned(), "key_mismatch".to_owned(), None),
            ("dpop_auth".to_owned(), "revoked".to_owned(), None),
        ]
    );
}

/// cas-d636: the hub's 401 says why, readable cross-origin: the reason,
/// whether a fresh proof can succeed, the hub's clock, and RFC 9449's
/// `WWW-Authenticate: DPoP error=...`. cas-cb94: an auth-store failure is a
/// retryable 503, never a 401.
#[tokio::test]
async fn cas_d636_the_401_carries_a_machine_readable_reason_and_the_hub_clock() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let signing = SigningKey::random(&mut OsRng);
    let invitation = auth
        .mint_pairing("https://controller.example", Scope::default_read_only(), now)
        .unwrap();
    let mut exchange = PairingExchange::test_fixture(
        invitation.token,
        "machine-test",
        "https://controller.example",
        Scope::default_read_only(),
    );
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = auth.exchange_pairing(exchange, now).unwrap();
    let events = MachineEventBus::new(16);
    let app = router(
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![fixture_session("factory-a")])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity { id: "machine-test".into() },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events,
        )
        .with_auth(auth.clone()),
    );
    let get = |proof: String, authorization: String| {
        Request::get("/v1/machine")
            .header("origin", "https://controller.example")
            .header("authorization", authorization)
            .header("dpop", proof)
            .body(Body::empty())
            .unwrap()
    };
    let authorization = format!("DPoP {}", credential.credential);
    let stale = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", now - Duration::seconds(266), "slept"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(stale.headers()["access-control-allow-origin"], "https://controller.example");
    assert_eq!(stale.headers()["www-authenticate"], "DPoP error=\"invalid_dpop_proof\", error_description=\"stale_proof\"");
    // This origin is bound: correlate the refusal with its safe request ID.
    assert_eq!(stale.headers()["access-control-expose-headers"], "WWW-Authenticate, X-Cas-Request-Id");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(stale.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "stale_proof");
    assert_eq!(body["retryable"], true);
    assert!((body["server_time"].as_i64().unwrap() - Utc::now().timestamp()).abs() <= 5);

    let fresh = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "woke"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(fresh.status(), StatusCode::OK, "the retry with a fresh proof recovers");

    // cas-cb94: prowl's hub ran out of file descriptors and its auth-store IO
    // failure came back as a bare 401, which Commander read as revoked. A store
    // failure is a retryable 503 that names itself; the pairing is intact.
    let store = temp.path().join("hub/auth.json");
    let aside = temp.path().join("hub/auth.json.aside");
    std::fs::rename(&store, &aside).unwrap();
    std::fs::create_dir(&store).unwrap();
    let unavailable = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "io"), authorization.clone()))
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable.headers()["retry-after"], "2");
    assert_eq!(unavailable.headers()["access-control-allow-origin"], "https://controller.example");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(unavailable.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "auth_store_unavailable");
    assert_eq!(body["retryable"], true);
    std::fs::remove_dir(&store).unwrap();
    std::fs::rename(&aside, &store).unwrap();

    auth.revoke_device(&credential.device_id, Utc::now()).unwrap();
    let revoked = app
        .clone()
        .oneshot(get(sign_dpop(&signing, &credential.credential, "GET", "/v1/machine", Utc::now(), "after"), authorization))
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(revoked.headers()["www-authenticate"], "DPoP error=\"invalid_token\", error_description=\"revoked\"");
    let body: serde_json::Value = serde_json::from_slice(&to_bytes(revoked.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["reason"], "revoked");
    assert_eq!(body["retryable"], false);
}

/// A read model whose reads park until the test opens the gate, standing in for
/// the SQLite stall (cas-e335) that pinned every Tokio worker of a macOS hub.
#[derive(Clone)]
struct StalledReadModel {
    gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    entered: Arc<std::sync::atomic::AtomicUsize>,
}

impl StalledReadModel {
    fn new() -> Self {
        Self {
            gate: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn release(&self) {
        let (open, wake) = &*self.gate;
        *open.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        wake.notify_all();
    }

    fn entered(&self) -> usize {
        self.entered.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn wait_until_entered(&self) -> bool {
        let (open, wake) = &*self.gate;
        let guard = open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (_guard, _) = wake.wait_timeout_while(guard, std::time::Duration::from_secs(5), |_| self.entered() == 0).unwrap();
        self.entered() > 0
    }
}

impl SessionReadModel for StalledReadModel {
    fn list_sessions(&self) -> anyhow::Result<Vec<HubSession>> {
        self.entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (open, wake) = &*self.gate;
        let mut guard = open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        wake.notify_all();
        while !*guard {
            guard = wake
                .wait(guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        Ok(vec![fixture_session("factory-a")])
    }
}

/// Plain-socket `/v1/health` probe that needs nothing from the Tokio runtime
/// under test, so it still reports when every runtime worker is pinned.
fn probe_health_blocking(address: SocketAddr) -> std::result::Result<(), String> {
    use std::io::{Read, Write};

    let timeout = std::time::Duration::from_secs(3);
    let mut stream = std::net::TcpStream::connect_timeout(&address, timeout)
        .map_err(|error| format!("connect: {error}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("read timeout: {error}"))?;
    stream
        .write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .map_err(|error| format!("write: {error}"))?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| format!("no /v1/health answer within {timeout:?}: {error}"))?;
    let response = String::from_utf8_lossy(&response);
    if response.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(format!(
            "unexpected /v1/health answer: {}",
            response.lines().next().unwrap_or_default()
        ))
    }
}

/// cas-e335 regression: a stalled session read must not take `/v1/health`
/// down with it. Before the fix `SessionCatalog::list` ran the synchronous read
/// model inline on the async worker, so as many stalled reads as there are
/// workers (the once-a-second catalog poller plus `/v1/sessions` reads) left
/// the hub alive, holding `hub.lock`, and unable to answer health. The body
/// deliberately blocks its own thread with std primitives: nothing here may
/// depend on a runtime worker being free.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e335_health_answers_while_session_reads_are_stalled() {
    let read_model = StalledReadModel::new();
    let catalog = SessionCatalog::new(read_model.clone());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        catalog.clone(),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity {
            id: "machine-test".into(),
        },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
        events,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hub = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Each reader signals only after its actual catalog future is pending.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let catalog = catalog.clone();
            let ready = ready_tx.clone();
            tokio::spawn(async move {
                let read = catalog.list();
                futures_util::pin_mut!(read);
                assert!(futures_util::poll!(read.as_mut()).is_pending());
                ready.send(()).unwrap();
                read.await
            })
        })
        .collect();
    drop(ready_tx);
    let readers_pending = (0..4).all(|_| ready_rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok());
    let read_entered = read_model.wait_until_entered();

    let health = std::thread::spawn(move || probe_health_blocking(address))
        .join()
        .expect("health probe thread");
    let reads_started = read_model.entered();

    // Always unstall before asserting so a failure cannot hang the test.
    read_model.release();
    let outcomes = futures_util::future::join_all(readers).await;
    hub.abort();

    assert!(readers_pending && read_entered, "the catalog readers must be blocked before the probe");
    health.expect("/v1/health must answer while session reads are stalled");
    assert_eq!(
        reads_started, 1,
        "concurrent catalog callers share one in-flight read"
    );
    for outcome in outcomes {
        assert_eq!(
            outcome.expect("reader task").expect("catalog read").len(),
            1
        );
    }

    // A finished read is never reused: the next call reads again.
    assert_eq!(catalog.list().await.unwrap().len(), 1);
    assert_eq!(read_model.entered(), 2);
}

/// cas-e335 regression: the read model holds each listed project's registry
/// open across catalog passes and releases it once the project is gone.
/// Before the fix every pass opened `<project>/.cas/cas.db` and the last store
/// drop closed it again, once a second; a close racing the next pass's open of
/// the same file deadlocked SQLite on macOS. (`shared_db` now also owns every
/// close; this pin keeps the hub's registries out of its idle sweeps.)
#[test]
fn e335_catalog_passes_keep_listed_registries_open() {
    use crate::store::init_cas_dir;
    use crate::ui::factory::{SessionInfo, create_metadata};

    let _env = crate::test_support::TestEnvGuard::temp_home();
    let project = private_tempdir();
    let cas_root = init_cas_dir(project.path()).unwrap();
    let session_name = "hub-pinned-registry";
    let session = SessionInfo {
        name: session_name.to_string(),
        metadata: create_metadata(
            session_name,
            std::process::id(),
            "supervisor-agent",
            &[],
            None,
            Some(project.path().to_str().unwrap()),
            Some(4173),
        ),
        is_running: true,
        socket_exists: true,
    };
    let db_path = cas_root.join("cas.db");
    let model = LocalSessionReadModel::default();

    let pinned = |model: &LocalSessionReadModel| {
        model
            .registries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    };

    let projected = model.project(std::slice::from_ref(&session));
    assert_eq!(projected.len(), 1);
    assert_eq!(pinned(&model), 1, "the listed project's registry stays open");
    let probe = cas_store::shared_db::shared_connection(&db_path).unwrap();
    let while_pinned = Arc::strong_count(&probe);

    // A second pass reuses the pinned handle rather than reopening it.
    model.project(std::slice::from_ref(&session));
    let again = cas_store::shared_db::shared_connection(&db_path).unwrap();
    assert!(Arc::ptr_eq(&probe, &again));
    drop(again);
    assert_eq!(Arc::strong_count(&probe), while_pinned);

    // Once the project has no listed session its registry is released.
    model.project(&[]);
    assert_eq!(pinned(&model), 0);
    assert_eq!(
        Arc::strong_count(&probe),
        while_pinned - 1,
        "a project that is no longer listed must not stay pinned"
    );
}

/// cas-55a4: the catalog names who a session's newest row was between,
/// never a paired device's label or the row's content.
#[test]
fn last_activity_names_parties_without_device_labels() {
    assert_eq!(
        super::activity_label("supervisor", "worker-1"),
        "supervisor → worker-1"
    );
    assert_eq!(
        super::activity_label("commander:Daniel@Pixel 10", "supervisor"),
        "Commander → supervisor"
    );
    assert_eq!(
        super::activity_label("relay-watchdog", "operator"),
        "relay-watchdog → Commander"
    );
    assert_eq!(
        super::activity_label("lifecycle-wake:worker-died:8290", "supervisor"),
        "lifecycle-wake → supervisor"
    );
    assert_eq!(
        super::activity_label("terminal", "terminal-history"),
        "terminal → supervisor"
    );
}

// --- cas-566b: structured fleet operations (fleet-operations brief, S1) ----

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
        HubState::new(
            SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
            Arc::new(PreAuthAuthorizer),
            MachineIdentity {
                id: "machine-test".into(),
            },
            DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
            events.clone(),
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

fn request_merge(op_id: &str, tip: &str) -> serde_json::Value {
    serde_json::json!({
        "op_id": op_id,
        "op": {"kind": "request_merge", "task_id": OPS_TASK},
        "expected": {"status": "awaiting_merge", "tip": tip},
    })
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


/// O1: the hub's "ask the supervisor to merge" reaches the supervisor as the
/// same queue row an MCP `coordination message` produces (target, text,
/// session, summary, priority, urgency), stamped with the device that asked,
/// with requested and outcome audit rows and a FleetChanged event.
#[tokio::test]
async fn operations_request_merge_reuses_message_send() {
    let fixture = ops_fixture(control_scopes());
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(request_merge("6f1c2d3e-0000-4000-8000-000000000001", OPS_TIP))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "request_merge", "{body}");
    assert_eq!(body["op_id"], "6f1c2d3e-0000-4000-8000-000000000001");

    let rows = fixture.queued();
    assert_eq!(rows.len(), 1, "exactly one supervisor message: {rows:?}");
    let hub = &rows[0];
    let expected_text = crate::ops::fleet::request_merge_text(
        OPS_TASK,
        "Ship the ops facade",
        Some("factory/swift-lark-3-cas-ops1"),
        Some(OPS_TIP),
    );
    assert!(hub.prompt.contains(OPS_TASK) && hub.prompt.contains(OPS_TIP), "{}", hub.prompt);
    assert_eq!(hub.prompt, expected_text);

    // Parity with the row an MCP coordination message to the supervisor makes.
    let mcp_id = crate::store::open_prompt_queue_store(&fixture.cas_dir)
        .unwrap()
        .enqueue_urgent_with_outcome(
            "supervisor",
            "supervisor",
            &expected_text,
            Some(OPS_SESSION),
            hub.summary.as_deref(),
            None,
            false,
            None,
        )
        .unwrap()
        .id();
    let mcp = fixture
        .queued()
        .into_iter()
        .find(|row| row.id == mcp_id)
        .unwrap();
    assert_eq!(hub.target, mcp.target);
    assert_eq!(hub.prompt, mcp.prompt);
    assert_eq!(hub.factory_session, mcp.factory_session);
    assert_eq!(hub.summary, mcp.summary);
    assert_eq!(hub.priority, mcp.priority);
    assert_eq!(hub.urgent, mcp.urgent);
    let stamp = hub.operator.as_ref().expect("the device's operator stamp");
    assert!(stamp.verified);
    assert_eq!(stamp.device_id, fixture.device_id);

    let audit = fixture.audit("operation:request_merge");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    assert!(audit.iter().all(|row| row["target_session"] == OPS_SESSION && row["required_scope"] == "message:send"));

    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);
    assert_eq!(event.session.as_deref(), Some(OPS_SESSION));

    // A device without factory:operate learns which scope assignment needs.
    let (status, body) = fixture
        .operate(serde_json::json!({
            "op_id": "6f1c2d3e-0000-4000-8000-0000000000ff",
            "op": {"kind": "assign_task", "task_id": OPS_TASK, "assignee": null},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["required_scope"], "factory:operate", "assign_task needs factory:operate");
}

/// cas-ab04 (GH #1169 part 2): a paired device holding factory:manage grants
/// a task write access to a folder. The hub itself writes the grant to the
/// project's operator policy, recording the device; the task gets a note,
/// the supervisor gets a verified operator receipt in the conversation, and
/// every step is audited. Revoke removes it.
#[tokio::test]
async fn cas_ab04_paired_device_grants_and_revokes_write_access() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    let granted = fixture._temp.path().join("soundwave-config/docs/requests");
    std::fs::create_dir_all(&granted).unwrap();
    let granted = granted.canonicalize().unwrap();
    let uri = format!("/v1/sessions/{OPS_SESSION}/write-grants");

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({
                "action": "grant",
                "task": OPS_TASK,
                "path": granted.display().to_string(),
                "mode": "create+edit",
                "reason": "INGEST request files",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let device = format!("commander-device:{}", fixture.device_id);
    assert_eq!(body["grant"]["granted_by"], device.as_str(), "{body}");
    assert_eq!(body["grant"]["task"], OPS_TASK);

    let policy = crate::config::operator_policy::load_operator_policy(&fixture.cas_dir).unwrap();
    assert_eq!(policy.grants.len(), 1, "{policy:?}");
    assert_eq!(policy.grants[0].path, granted);
    assert_eq!(policy.grants[0].granted_by.as_deref(), Some(device.as_str()));
    let notes = crate::store::open_task_store(&fixture.cas_dir).unwrap().get(OPS_TASK).unwrap().notes;
    assert!(notes.contains("operator write grant") && notes.contains(&fixture.device_id), "{notes}");

    let rows = fixture.queued();
    let receipt = rows.iter().find(|row| row.prompt.contains("write access")).expect("a receipt to the supervisor");
    assert!(receipt.prompt.contains(OPS_TASK) && receipt.prompt.contains(&granted.display().to_string()), "{}", receipt.prompt);
    let stamp = receipt.operator.as_ref().expect("the device's operator stamp");
    assert!(stamp.verified);
    assert_eq!(stamp.device_id, fixture.device_id);
    let outcomes: Vec<_> = fixture
        .audit("write_grant")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "allowed"]);

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({"action": "revoke", "task": OPS_TASK})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed"], 1, "{body}");
    assert!(crate::config::operator_policy::load_operator_policy(&fixture.cas_dir).unwrap().grants.is_empty());

    let (status, body) = fixture
        .call(
            "POST",
            &uri,
            Some(serde_json::json!({"action": "grant", "task": OPS_TASK, "path": granted.display().to_string(), "reason": " "})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a grant needs a reason: {body}");
}

/// cas-ab04: no device session, or a device without factory:manage, cannot
/// create a grant. An agent has no device credential, so it lands here.
#[tokio::test]
async fn cas_ab04_write_grants_refuse_unauthenticated_and_unscoped_callers() {
    let fixture = ops_fixture(control_scopes());
    let uri = format!("/v1/sessions/{OPS_SESSION}/write-grants");
    let body = serde_json::json!({
        "action": "grant",
        "task": OPS_TASK,
        "path": fixture._temp.path().display().to_string(),
        "reason": "agent forging a grant",
    });

    let (status, response) = fixture.call("POST", &uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    assert_eq!(response["required_scope"], "factory:manage");

    let bare = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = fixture.app.clone().oneshot(bare).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    assert!(
        !crate::config::operator_policy::operator_policy_path(&fixture.cas_dir).exists(),
        "no grant was written"
    );
}

/// A supervisor `kind=secret` turn, recorded the way `coordination message
/// target=operator kind=secret` records it (cas-1996).
fn record_secret_request(cas_dir: &std::path::Path, kind: crate::ui::factory::OperatorTurnKind, name: &str) -> i64 {
    record_secret_request_because(cas_dir, kind, name, "Needed to publish. Create one at the provider's API keys page.")
}

fn record_secret_request_because(cas_dir: &std::path::Path, kind: crate::ui::factory::OperatorTurnKind, name: &str, reason: &str) -> i64 {
    let payload = serde_json::to_string(&crate::ui::factory::OperatorReplyPayload {
        schema_version: 2,
        reply_to: None,
        message: reason.into(),
        summary: name.into(),
        device_id: "*".into(),
        operator_label: None,
        kind,
        attachments: Vec::new(),
        options: Vec::new(),
        reply_to_session: None,
        task_id: None,
    })
    .unwrap();
    crate::store::open_prompt_queue_store(cas_dir)
        .unwrap()
        .record_operator_turn(&cas_store::OperatorTurn {
            source: "supervisor",
            target: "operator",
            prompt: &payload,
            factory_session: Some(OPS_SESSION),
            metadata: cas_store::OperatorTurnMetadata {
                summary: Some(name),
                origin: Some(&cas_store::QueueOrigin::Daemon),
                kind: Some(kind.as_str()),
                ..Default::default()
            },
        })
        .unwrap()
        .id()
}

/// cas-1996: the operator answers an agent's secret request from a paired
/// device holding factory:manage. The value lands in a mode-600 file in the
/// configured destination, the supervisor gets a reply naming the path, and
/// the value is in no other file under the fixture (cas.db and its WAL, the
/// hub's audit log), no log line and no response. Declining saves nothing.
#[tokio::test]
async fn cas_1996_secret_answer_saves_a_private_file_and_sends_only_its_path() {
    use std::io::{Read, Seek};
    use std::os::unix::fs::PermissionsExt;
    const VALUE: &str = "sk_live_cas1996_d7f3a9c2e4b1";
    let mut scopes = control_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    let destination = fixture._temp.path().join("creds/<project>");
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &destination.display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let request = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let uri = format!("/v1/sessions/{OPS_SESSION}/secrets/{request}");

    let mut log = tempfile::tempfile().unwrap();
    let capture = log.try_clone().unwrap();
    let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || capture.try_clone().unwrap()).finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let (status, body) = fixture.call("POST", &uri, Some(serde_json::json!({"value": format!("  {VALUE}\n")}))).await;
    let (again, _) = fixture.call("POST", &uri, Some(serde_json::json!({"value": VALUE}))).await;
    drop(guard);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(again, StatusCode::CONFLICT, "an answered request cannot be answered again");

    let file = fixture._temp.path().join("creds/project/STRIPE_KEY");
    assert_eq!(body["path"], file.display().to_string(), "{body}");
    // cas-2f55: auto-delete is off unless chosen: nothing is listed for deletion.
    assert!(body["auto_delete"].is_null(), "{body}");
    assert!(!fixture.cas_dir.join("secret-auto-delete.json").exists());
    // pin: the file holds exactly the pasted value, with surrounding whitespace trimmed.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), VALUE, "saved trimmed");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(file.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);

    let rows = fixture.queued();
    let reply = rows.iter().find(|row| row.target == "supervisor").expect("a reply to the supervisor");
    assert!(
        reply.prompt.starts_with(&format!("[CAS reply: explicitly acknowledges notification_id={request}]\n"))
            && reply.prompt.contains(&file.display().to_string()),
        "{}",
        reply.prompt
    );
    assert!(reply.operator.as_ref().is_some_and(|stamp| stamp.verified && stamp.device_id == fixture.device_id));
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    assert!(queue.queued_prompt(request).unwrap().unwrap().acked_at.is_some(), "the request is answered");
    let outcomes: Vec<_> = fixture.audit("secret_save").iter().map(|row| row["outcome"].as_str().unwrap().to_string()).collect();
    assert_eq!(outcomes, ["requested", "allowed", "requested", "invalid"]);

    // The value is nowhere else on disk, in the logs or in the response.
    let mut stack = vec![fixture._temp.path().to_path_buf()];
    let mut scanned = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path != file {
                let bytes = std::fs::read(&path).unwrap_or_default();
                assert!(!bytes.windows(VALUE.len()).any(|window| window == VALUE.as_bytes()), "the value leaked into {}", path.display());
                scanned += 1;
            }
        }
    }
    assert!(scanned > 2 && fixture.cas_dir.join("cas.db").exists(), "the scan read the store");
    log.rewind().unwrap();
    let mut logged = String::new();
    log.read_to_string(&mut logged).unwrap();
    assert!(!logged.contains(VALUE), "{logged}");
    assert!(!body.to_string().contains(VALUE));

    let declined = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "NPM_TOKEN");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{declined}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!fixture._temp.path().join("creds/project/NPM_TOKEN").exists());
    assert!(queue.queued_prompt(declined).unwrap().unwrap().acked_at.is_some(), "a decline answers the request");

    // cas-2f55: chosen on the card, the file goes once the supervisor answers the "saved" reply.
    let chosen = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "DEPLOY_KEY");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{chosen}"), Some(serde_json::json!({"value": "dk-value", "auto_delete": "after_use"})))
        .await;
    assert_eq!((status, &body["auto_delete"]), (StatusCode::OK, &serde_json::json!("after_use")), "{body}");
    let saved = fixture._temp.path().join("creds/project/DEPLOY_KEY");
    let reply = fixture.queued().into_iter().find(|row| row.target == "supervisor" && row.prompt.contains("DEPLOY_KEY")).unwrap();
    // pin: the supervisor learns from this reply that its own answer deletes the file.
    assert!(reply.prompt.contains("deleted once you confirm"), "{}", reply.prompt);
    assert!(crate::hub::secret_auto_delete::confirm_use(&fixture.cas_dir, OPS_SESSION, chosen).unwrap().is_empty(), "the request id is not the reply");
    assert_eq!(crate::hub::secret_auto_delete::confirm_use(&fixture.cas_dir, OPS_SESSION, reply.id).unwrap(), ["DEPLOY_KEY"]);
    assert!(!saved.exists());
}

/// cas-bd5d: a pairing with only message:send (the incident's had no
/// factory:manage) saves a requested secret. The save settles the request and
/// its identical repeat, in the queue and in a fresh thread's open attention;
/// the same request asked again stays settled; a new reason asks again.
#[tokio::test]
async fn cas_bd5d_provide_from_a_message_send_pairing_settles_the_request_and_its_repeats() {
    use crate::ui::factory::OperatorTurnKind::Secret;
    let fixture = ops_fixture(control_scopes());
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &fixture._temp.path().join("creds").display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let request = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let repeat = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let other = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_URL");
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    let open = || -> Vec<i64> { queue.conversation_open_attention(OPS_SESSION, "*").unwrap().into_iter().map(|row| row.id).collect() };
    assert_eq!(open(), [request, repeat, other]);

    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"value": "sob-value"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(fixture._temp.path().join("creds/SCHOOL_OF_BOTS_API_KEY").exists());
    for id in [request, repeat] {
        assert!(queue.queued_prompt(id).unwrap().unwrap().acked_at.is_some(), "request {id} is settled");
    }
    assert_eq!(open(), [other]);
    record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(open(), [other], "the same request asked again stays settled");
    let new_reason = record_secret_request_because(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY", "Staging needs it too.");
    assert_eq!(open(), [other, new_reason]);
}

/// cas-948d7: a Save whose file the hub has since deleted no longer settles
/// the same request asked again; a Decline keeps settling it.
#[tokio::test]
async fn cas_948d7_an_auto_deleted_save_stops_settling_repeats_but_a_decline_keeps_settling() {
    use crate::ui::factory::OperatorTurnKind::Secret;
    let fixture = ops_fixture(control_scopes());
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &fixture._temp.path().join("creds").display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let saved = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    let declined = record_secret_request(&fixture.cas_dir, Secret, "NPM_TOKEN");
    let queue = crate::store::open_prompt_queue_store(&fixture.cas_dir).unwrap();
    let open = || -> Vec<i64> {
        let released = crate::hub::secret_auto_delete::released_requests(&fixture.cas_dir, OPS_SESSION);
        queue.conversation_open_attention_released(OPS_SESSION, "*", &released).unwrap().into_iter().map(|row| row.id).collect()
    };
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{saved}"), Some(serde_json::json!({"value": "sob-value", "auto_delete": "1h"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{declined}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    record_secret_request(&fixture.cas_dir, Secret, "NPM_TOKEN");
    assert!(open().is_empty(), "a repeat of a declined request stays settled");

    let file = fixture._temp.path().join("creds/SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(
        crate::hub::secret_auto_delete::sweep_due(&fixture.cas_dir, chrono::Utc::now() + chrono::Duration::hours(2)).unwrap(),
        ["SCHOOL_OF_BOTS_API_KEY"]
    );
    assert!(!file.exists());
    let reasked = record_secret_request(&fixture.cas_dir, Secret, "SCHOOL_OF_BOTS_API_KEY");
    assert_eq!(open(), [reasked], "the re-ask after the file is gone waits; the declined request stays settled");
}

/// cas-1996: a read-only pairing cannot answer, only an open secret request
/// of that session is answered, and nothing is written when refused.
/// cas-bd5d: a message:send pairing declines, and the decline answers the
/// request (the incident's pairing could not, so the card stayed forever).
#[tokio::test]
async fn cas_1996_secret_answer_refuses_unscoped_devices_and_other_turns() {
    let read_only = ops_fixture(Scope::default_read_only());
    let request = record_secret_request(&read_only.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let (status, body) = read_only
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["required_scope"], "message:send");

    let declining = ops_fixture(control_scopes());
    let request = record_secret_request(&declining.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "NPM_TOKEN");
    let (status, body) = declining
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{request}"), Some(serde_json::json!({"decline": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let queue = crate::store::open_prompt_queue_store(&declining.cas_dir).unwrap();
    assert!(queue.queued_prompt(request).unwrap().unwrap().acked_at.is_some(), "the decline answers the request");
    let reply = declining.queued().into_iter().find(|row| row.target == "supervisor").expect("the supervisor hears the decline");
    assert!(reply.prompt.starts_with(&format!("[CAS reply: explicitly acknowledges notification_id={request}]\n")), "{}", reply.prompt);

    let fixture = ops_fixture(control_scopes());
    let destination = fixture._temp.path().join("creds");
    let mut config = crate::config::Config::load(&fixture.cas_dir).unwrap();
    config.set("secrets.destination", &destination.display().to_string()).unwrap();
    config.save(&fixture.cas_dir).unwrap();
    let ask = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Ask, "STRIPE_KEY");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{ask}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "an ask is not a secret request: {body}");
    let secret = record_secret_request(&fixture.cas_dir, crate::ui::factory::OperatorTurnKind::Secret, "STRIPE_KEY");
    let (status, _) = fixture
        .call("POST", &format!("/v1/sessions/factory-other/secrets/{secret}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another session cannot answer it");
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk", "decline": true})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // cas-2f55: an unknown deletion choice is refused before anything is saved.
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk", "auto_delete": "forever"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(!destination.exists(), "nothing was written");
    // A name that already holds a file is refused, and the file is kept.
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(destination.join("STRIPE_KEY"), "existing").unwrap();
    let (status, body) = fixture
        .call("POST", &format!("/v1/sessions/{OPS_SESSION}/secrets/{secret}"), Some(serde_json::json!({"value": "sk"})))
        .await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::CONFLICT, Some("secret_exists")), "{body}");
    // pin: the existing file's bytes are untouched.
    assert_eq!(std::fs::read(destination.join("STRIPE_KEY")).unwrap(), b"existing");
    assert!(fixture.queued().iter().all(|row| row.target == "operator"), "nothing was sent");
}

const COMMANDER_PAIR_URI: &str = "/v1/operator/pairings";

fn read_only_wire() -> serde_json::Value {
    serde_json::json!(["machine-read", "session-read", "pane-read"])
}

/// cas-b5c8: a verified operator device (pane:input) creates a read-only
/// pairing link from Commander in place of `cas hub pair`. The link and its QR
/// go back to that device alone: nothing reaches the supervisor's queue, and
/// the audit rows name the origin and scopes but never the link.
#[tokio::test]
async fn cas_b5c8_operator_device_mints_a_read_only_pairing_only_it_sees() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let fixture = ops_fixture(scopes);

    let (status, body) = fixture
        .call(
            "POST",
            COMMANDER_PAIR_URI,
            Some(serde_json::json!({"origin": "https://phone.example/", "scopes": read_only_wire()})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["url"].as_str().expect("the link").to_owned();
    assert!(url.starts_with("https://phone.example/#pair="), "{url}");
    assert_eq!(body["scopes"], read_only_wire(), "{body}");
    assert_eq!(body["origin"], "https://phone.example");
    let size = body["qr"]["size"].as_u64().expect("the QR size") as usize;
    assert_eq!(body["qr"]["modules"].as_str().unwrap().len(), size * size);

    // The link pairs a device, read-only.
    let token = url.split("#pair=").nth(1).unwrap().split('&').next().unwrap().to_owned();
    let device = fixture
        .auth
        .exchange_pairing(
            PairingExchange::test_fixture(token.clone(), "machine-test", "https://phone.example", Scope::default_read_only()),
            chrono::Utc::now(),
        )
        .expect("the minted link pairs a device");
    assert_eq!(device.scopes, Scope::default_read_only());

    assert!(fixture.queued().is_empty(), "the link is never queued to a supervisor");
    let audit = fixture.audit("operator_pair");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"]);
    let rows = serde_json::to_string(&audit).unwrap();
    assert!(rows.contains("https://phone.example") && rows.contains(&fixture.device_id), "{rows}");
    assert!(!rows.contains(&token) && !rows.contains("#pair="), "an audit row never carries the link: {rows}");
}

/// cas-b5c8: an origin the operator confirms in any spelling a URL accepts is
/// minted as the browser's `location.origin`, so the device that opens the
/// link pairs. The hub compares origins byte for byte.
#[tokio::test]
async fn cas_b5c8_pairing_mints_the_browser_origin_not_the_typed_spelling() {
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let fixture = ops_fixture(scopes);

    for (typed, browser) in [
        ("https://PHONE.example:443", "https://phone.example"),
        ("HTTP://Phone.Example:80/", "http://phone.example"),
        ("https://phone.example:8443", "https://phone.example:8443"),
    ] {
        let (status, body) = fixture
            .call("POST", COMMANDER_PAIR_URI, Some(serde_json::json!({"origin": typed, "scopes": read_only_wire()})))
            .await;
        assert_eq!(status, StatusCode::OK, "{typed}: {body}");
        assert_eq!(body["origin"], browser, "{typed}");
        let url = body["url"].as_str().expect("the link");
        assert!(url.starts_with(&format!("{browser}/#pair=")), "{typed}: {url}");
        let token = url.split("#pair=").nth(1).unwrap().split('&').next().unwrap().to_owned();
        fixture
            .auth
            .exchange_pairing(
                PairingExchange::test_fixture(token, "machine-test", browser, Scope::default_read_only()),
                chrono::Utc::now(),
            )
            .unwrap_or_else(|error| panic!("{typed}: the browser's own origin must pair: {error:?}"));
    }
}

/// cas-b5c8: the attestation is the device credential. An agent holds none, a
/// device without pane:input is refused, and a confirmed scope set wider than
/// read-only or an unusable origin mints nothing.
#[tokio::test]
async fn cas_b5c8_pairing_refuses_agents_and_unattested_or_wider_requests() {
    let valid = serde_json::json!({"origin": "https://phone.example", "scopes": read_only_wire()});

    // An agent has no device credential.
    let reader = ops_fixture(control_scopes());
    let bare = Request::builder()
        .method("POST")
        .uri(COMMANDER_PAIR_URI)
        .header("origin", "https://controller.example")
        .header("content-type", "application/json")
        .body(Body::from(valid.to_string()))
        .unwrap();
    assert_eq!(reader.app.clone().oneshot(bare).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    // A paired device without pane:input is not the operator's.
    let (status, response) = reader.call("POST", COMMANDER_PAIR_URI, Some(valid.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    assert_eq!(response["required_scope"], "pane:input");

    // The operator's device still cannot mint control scopes or a bad origin.
    let mut scopes = control_scopes();
    scopes.insert(Scope::PaneInput);
    let operator = ops_fixture(scopes);
    for body in [
        serde_json::json!({"origin": "https://phone.example", "scopes": ["machine-read", "session-read", "pane-read", "pane-input"]}),
        serde_json::json!({"origin": "https://phone.example", "scopes": ["machine-read"]}),
        serde_json::json!({"origin": "https://phone.example/path", "scopes": read_only_wire()}),
        serde_json::json!({"origin": "javascript:alert(1)", "scopes": read_only_wire()}),
    ] {
        let (status, response) = operator.call("POST", COMMANDER_PAIR_URI, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    }
    assert!(reader.audit("operator_pair").is_empty() && operator.audit("operator_pair").is_empty(), "nothing was attested, so nothing was audited");
}

/// A retried `op_id` returns the first outcome and sends nothing twice.
#[tokio::test]
async fn operations_op_id_is_idempotent() {
    let fixture = ops_fixture(control_scopes());
    let op_id = "6f1c2d3e-0000-4000-8000-000000000002";

    let first = fixture.operate(request_merge(op_id, OPS_TIP)).await;
    let retry = fixture.operate(request_merge(op_id, OPS_TIP)).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(retry, first, "a retry returns the first outcome");
    assert_eq!(fixture.queued().len(), 1, "a retry never sends twice");
    assert_eq!(
        fixture
            .audit("operation:request_merge")
            .iter()
            .filter(|row| row["outcome"] == "requested")
            .count(),
        1,
        "a replay runs nothing, so it requests nothing"
    );

    let another = fixture
        .operate(request_merge("6f1c2d3e-0000-4000-8000-000000000003", OPS_TIP))
        .await;
    assert_eq!(another.0, StatusCode::OK);
    assert_eq!(fixture.queued().len(), 2, "a new op_id is a new operation");
}

/// An `expected` precondition the fleet no longer meets returns 409 stale
/// with the current state, and nothing is sent or emitted.
#[tokio::test]
async fn operations_stale_expected_returns_409_without_side_effects() {
    let fixture = ops_fixture(control_scopes());
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(request_merge(
            "6f1c2d3e-0000-4000-8000-000000000004",
            "ffffffffffffffffffffffffffffffffffffffff",
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "stale");
    assert_eq!(body["current"]["status"], "awaiting_merge");
    assert_eq!(body["current"]["tip"], OPS_TIP);

    let stale_status = fixture
        .operate(serde_json::json!({
            "op_id": "6f1c2d3e-0000-4000-8000-000000000005",
            "op": {"kind": "request_merge", "task_id": OPS_TASK},
            "expected": {"status": "in_progress", "tip": OPS_TIP},
        }))
        .await;
    assert_eq!(stale_status.0, StatusCode::CONFLICT, "{}", stale_status.1);

    assert!(fixture.queued().is_empty(), "a stale operation sends nothing");
    let outcomes: Vec<_> = fixture
        .audit("operation:request_merge")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "stale", "requested", "stale"]);
    assert!(matches!(events.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
}

fn operate_scopes() -> std::collections::BTreeSet<Scope> {
    let mut scopes = control_scopes();
    // factory:operate gates O2, O3, O4 and O5 (S2, cas-9b08).
    scopes.insert(Scope::FactoryOperate);
    scopes
}

/// Add an open, unassigned task and return it as stored.
fn ready_task(fixture: &OpsFixture, id: &str) -> cas_types::Task {
    let store = crate::store::open_task_store(&fixture.cas_dir).unwrap();
    let task = cas_types::Task::new(id.to_string(), "Wire the assign op".to_string());
    store.add(&task).unwrap();
    store.get(id).unwrap()
}

fn stored_task(fixture: &OpsFixture, id: &str) -> cas_types::Task {
    crate::store::open_task_store(&fixture.cas_dir).unwrap().get(id).unwrap()
}

fn assign_op(
    op_id: &str,
    task_id: &str,
    assignee: Option<&str>,
    updated_at: &str,
    current: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "op_id": op_id,
        "op": {"kind": "assign_task", "task_id": task_id, "assignee": assignee},
        "expected": {"updated_at": updated_at, "assignee": current},
    })
}

/// A task note without its `[YYYY-MM-DD HH:MM] ` stamp, so two updates made
/// a minute apart compare equal.
fn unstamped_notes(task: &cas_types::Task) -> Vec<String> {
    task.notes
        .split("\n\n")
        .map(|note| {
            note.split_once("] ")
                .filter(|(stamp, _)| stamp.starts_with('['))
                .map_or(note, |(_, body)| body)
                .to_string()
        })
        .collect()
}

async fn supervisor_task_update(fixture: &OpsFixture, id: &str, assignee: &str, notes: Option<&str>) {
    let core = crate::mcp::CasCore::with_daemon(fixture.cas_dir.clone(), None, None);
    let request: crate::mcp::tools::TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": id,
        "assignee": assignee,
        "notes": notes,
    }))
    .unwrap();
    core.cas_task_update_with_target(request, None, None, false, None, None)
        .await
        .expect("the supervisor's task update succeeds");
}

/// O5 (S3): assigning from the hub runs the supervisor's `task_update`: the
/// same assignee and the same task note as that call, audited, followed by
/// FleetChanged, and answered with the inverse operation Undo sends.
/// Unassigning is the same operation with a null assignee.
#[tokio::test]
async fn operations_assign_task_matches_task_update() {
    let fixture = ops_fixture(operate_scopes());
    let mut events = fixture.events.subscribe();
    let hub_task = ready_task(&fixture, "cas-asg1");
    let mcp_task = ready_task(&fixture, "cas-asg2");

    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000101",
            "cas-asg1",
            Some("swift-lark-3"),
            &hub_task.updated_at.to_rfc3339(),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = &body["outcome"];
    assert_eq!(outcome["kind"], "assign_task", "{body}");
    assert_eq!(outcome["task_id"], "cas-asg1");
    assert_eq!(outcome["assignee"], "swift-lark-3");
    assert!(outcome["prior_assignee"].is_null(), "{body}");

    let assigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(assigned.assignee.as_deref(), Some("swift-lark-3"));
    assert_eq!(outcome["updated_at"], assigned.updated_at.to_rfc3339());
    let note = unstamped_notes(&assigned).pop().unwrap_or_default();
    assert!(
        note.contains("swift-lark-3") && note.contains("Commander"),
        "the assignment leaves a task note naming the assignee and Commander: {note:?}"
    );

    // The supervisor's own task update with that note yields the same task.
    supervisor_task_update(&fixture, "cas-asg2", "swift-lark-3", Some(&note)).await;
    let reference = stored_task(&fixture, "cas-asg2");
    assert_eq!(assigned.assignee, reference.assignee);
    assert_eq!(unstamped_notes(&assigned), unstamped_notes(&reference));
    assert_eq!(assigned.status, reference.status);
    assert_eq!(
        assigned.deliverables.handoff_branches,
        reference.deliverables.handoff_branches
    );
    assert_ne!(assigned.updated_at, hub_task.updated_at, "the update is stamped");
    let _ = mcp_task;

    // Undo is the inverse operation, preconditioned on the state just made.
    assert_eq!(
        outcome["inverse"],
        serde_json::json!({
            "op": {"kind": "assign_task", "task_id": "cas-asg1", "assignee": null},
            "expected": {"updated_at": assigned.updated_at.to_rfc3339(), "assignee": "swift-lark-3"},
        })
    );
    let audit = fixture.audit("operation:assign_task");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);

    // Unassign: the inverse, sent as Undo would send it.
    let mut undo = outcome["inverse"].clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000102".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["outcome"]["assignee"].is_null(), "{body}");
    assert_eq!(body["outcome"]["prior_assignee"], "swift-lark-3");
    let unassigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(unassigned.assignee, None);
    supervisor_task_update(&fixture, "cas-asg2", "", None).await;
    assert_eq!(stored_task(&fixture, "cas-asg2").assignee, None);
}

/// O5 (S3): assigning a task another device has assigned since the operator
/// looked returns 409 stale with the current assignee and changes nothing; so
/// does any update since (a changed `updated_at`).
#[tokio::test]
async fn operations_assign_stale_assignee() {
    let fixture = ops_fixture(operate_scopes());
    let mut events = fixture.events.subscribe();
    let seen = ready_task(&fixture, "cas-asg3");
    let seen_at = seen.updated_at.to_rfc3339();

    // Another device (or the supervisor) assigns it first.
    supervisor_task_update(&fixture, "cas-asg3", "other-worker", None).await;
    let current = stored_task(&fixture, "cas-asg3");

    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000103",
            "cas-asg3",
            Some("swift-lark-3"),
            &seen_at,
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "stale");
    assert_eq!(body["current"]["assignee"], "other-worker");
    assert_eq!(body["current"]["updated_at"], current.updated_at.to_rfc3339());
    let after = stored_task(&fixture, "cas-asg3");
    assert_eq!(after.assignee.as_deref(), Some("other-worker"));
    assert_eq!(after.updated_at, current.updated_at, "a stale assign writes nothing");

    // The assignee matches but the task changed since: still stale.
    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000104",
            "cas-asg3",
            Some("swift-lark-3"),
            &seen_at,
            Some("other-worker"),
        ))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored_task(&fixture, "cas-asg3").assignee.as_deref(), Some("other-worker"));

    let outcomes: Vec<_> = fixture
        .audit("operation:assign_task")
        .iter()
        .map(|row| row["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(outcomes, ["requested", "stale", "requested", "stale"]);
    assert!(matches!(events.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
}

fn add_epic(fixture: &OpsFixture, id: &str) {
    let mut epic = cas_types::Task::new(id.to_string(), format!("Epic {id}"));
    epic.task_type = cas_types::TaskType::Epic;
    crate::store::open_task_store(&fixture.cas_dir).unwrap().add(&epic).unwrap();
}

fn focus_op(op_id: &str, epic_id: Option<&str>, current: Option<&str>) -> serde_json::Value {
    let op = match epic_id {
        Some(epic_id) => serde_json::json!({"kind": "focus_epic", "epic_id": epic_id}),
        None => serde_json::json!({"kind": "focus_epic", "clear": true}),
    };
    serde_json::json!({"op_id": op_id, "op": op, "expected": {"epic_id": current}})
}

/// O2 (S3): a focus answers with its inverse operation, which Undo sends as
/// a new operation: it restores the previous focus (a pin or no pin), and it
/// is itself stale once the focus has moved on.
#[tokio::test]
async fn operations_focus_epic_inverse() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = ops_fixture(operate_scopes());
    add_epic(&fixture, "cas-epa1");
    add_epic(&fixture, "cas-epa2");
    let metadata_path = crate::ui::factory::metadata_path(OPS_SESSION);
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let metadata = crate::ui::factory::create_metadata(OPS_SESSION, 12345, "supervisor", &[], None, None, None);
    std::fs::write(&metadata_path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    let pinned = || crate::ops::fleet::pinned_epic(OPS_SESSION);

    // No pin -> pin: the inverse clears, expecting the new pin.
    let (status, body) = fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000201", Some("cas-epa1"), None))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"));
    assert_eq!(body["outcome"]["prior_epic_id"], serde_json::Value::Null, "{body}");
    assert_eq!(
        body["outcome"]["inverse"],
        serde_json::json!({
            "op": {"kind": "focus_epic", "clear": true},
            "expected": {"epic_id": "cas-epa1"},
        })
    );
    let mut undo = body["outcome"]["inverse"].clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000202".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned(), None, "Undo restores no pin");

    // Pin -> another pin: the inverse re-pins the first epic.
    fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000203", Some("cas-epa1"), None))
        .await;
    let (status, body) = fixture
        .operate(focus_op("6f1c2d3e-0000-4000-8000-000000000204", Some("cas-epa2"), Some("cas-epa1")))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["prior_epic_id"], "cas-epa1");
    assert_eq!(
        body["outcome"]["inverse"],
        serde_json::json!({
            "op": {"kind": "focus_epic", "epic_id": "cas-epa1"},
            "expected": {"epic_id": "cas-epa2"},
        })
    );
    let inverse = body["outcome"]["inverse"].clone();
    let mut undo = inverse.clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000205".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"), "Undo restores the previous pin");

    // An Undo sent after the focus moved on is stale and changes nothing.
    let mut late = inverse;
    late["op_id"] = "6f1c2d3e-0000-4000-8000-000000000206".into();
    let (status, body) = fixture.operate(late).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["current"]["epic_id"], "cas-epa1");
    assert_eq!(pinned().as_deref(), Some("cas-epa1"));
}

/// Dismissal belongs to a session birth on the hub, surviving new pairings and restart.
#[tokio::test]
async fn ended_dismissal_is_shared_durable_and_generation_bound() {
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let mut ended = fixture_session("ended-a");
    ended.started_at = Some("2026-10-31T10:00:00Z".into());
    ended.ended = Some(crate::ui::factory::SessionEndOutcome {
        at: "2026-10-31T11:00:00Z".into(), reason: "prompt_input_exit".into(),
        workers_stopped: vec![], orphans: vec![], unverified: vec![],
        worker_states: vec![],
    });
    let app = |auth: AuthStore, rows: Vec<HubSession>| router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(rows)), Arc::new(PreAuthAuthorizer),
        MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), f.events.clone()), f.events.clone(),
    ).with_auth(auth).with_effective_origin("https://controller.example"));
    f.app = app(f.auth.clone(), vec![ended.clone()]);
    let body = serde_json::json!({"started_at": ended.started_at});
    let (status, _) = f.call("POST", "/v1/sessions/ended-a/dismiss", Some(body.clone())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Reopen the store before pairing the second device: the hub's restart
    // fence correctly refuses proofs from pre-boot credentials in that second.
    let reopened = AuthStore::open(&f.hub_root, "machine-test").unwrap();
    // A different signed-in device, with its own credential, reads the same tombstone.
    let signing = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let invite = reopened.mint_pairing("https://controller.example", [Scope::SessionRead].into_iter().collect(), chrono::Utc::now()).unwrap();
    let mut exchange = PairingExchange::test_fixture(invite.token, "machine-test", "https://controller.example", [Scope::SessionRead].into_iter().collect());
    exchange.public_key_jwk = public_jwk(&signing);
    let credential = reopened.exchange_pairing(exchange, chrono::Utc::now()).unwrap();
    f.auth = reopened.clone();
    f.signing = signing; f.credential = credential.credential;
    ended.ended.as_mut().unwrap().at = "2026-10-31T11:01:00Z".into();
    f.app = app(reopened, vec![ended.clone()]);
    let (status, rows) = f.call("GET", "/v1/sessions", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows["sessions"], serde_json::json!([]), "ended history is not a navigation destination");
    let markers = std::fs::read_dir(f.hub_root.join("dismissed-sessions")).unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(markers.len(), 1, "the legacy dismissal stays durable across hub restart");
    let marker: serde_json::Value = serde_json::from_slice(&std::fs::read(markers[0].path()).unwrap()).unwrap();
    assert_eq!(marker, serde_json::json!({"session": ended.name, "started_at": ended.started_at}));
    // The same codename ending again is a new generation; stale dismissal cannot hide it.
    ended.started_at = Some("2026-10-31T12:00:00Z".into());
    f.app = app(f.auth.clone(), vec![ended.clone(), fixture_session("live-a")]);
    let (_, rows) = f.call("GET", "/v1/sessions", None).await;
    assert_eq!(rows["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(rows["sessions"][0]["name"], "live-a");
    assert_eq!(rows["sessions"][0]["dismissed"], false);
    for (path, body) in [
        ("/v1/sessions/ended-a/dismiss", body),
        ("/v1/sessions/live-a/dismiss", serde_json::json!({"started_at": "anything"})),
    ] {
        assert_eq!(f.call("POST", path, Some(body)).await.0, StatusCode::CONFLICT);
    }
    // Restore lifts the tombstone for every paired device, for this birth only.
    ended.started_at = Some("2026-10-31T10:00:00Z".into());
    f.app = app(f.auth.clone(), vec![ended.clone()]);
    let restore = serde_json::json!({"started_at": ended.started_at});
    let other_birth = serde_json::json!({"started_at": "2026-10-31T12:00:00Z"});
    let path = "/v1/sessions/ended-a/restore";
    assert_eq!(f.call("POST", path, Some(other_birth)).await.0, StatusCode::CONFLICT);
    let (_, rows) = f.call("GET", "/v1/sessions", None).await;
    assert_eq!(rows["sessions"], serde_json::json!([]));
    assert!(markers[0].path().is_file(), "a stale restore keeps the legacy tombstone");
    for _repeat in 0..2 {
        assert_eq!(f.call("POST", path, Some(restore.clone())).await.0, StatusCode::NO_CONTENT);
        let (_, rows) = f.call("GET", "/v1/sessions", None).await;
        assert_eq!(rows["sessions"], serde_json::json!([]), "restoring a legacy dismissal cannot list an ended session");
        assert!(!markers[0].path().exists(), "restore removes the hub tombstone idempotently");
    }
}

/// DESIGN-NOTE proof plan: POST /v1/sessions refuses `routing: gateway` for a
/// project whose machine has no ready hub, refuses an unknown route, and
/// launches nothing in either case.
#[tokio::test]
async fn launch_refuses_a_gateway_route_without_a_ready_hub_and_launches_nothing() {
    let home = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = home.home().join("Petrastella").join("gw-repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(crate::bounded_process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap().success());
    crate::store::init_cas_dir(&repo).unwrap();
    let root = super::projects::configured_launch_roots().unwrap().into_iter().next().expect("the Petrastella launch root");
    let mut scopes = control_scopes();
    scopes.insert(Scope::SessionLaunch);
    let fixture = ops_fixture(scopes);
    let manager = crate::ui::factory::SessionManager::new();
    for (routing, status, code) in [("gateway", StatusCode::UNPROCESSABLE_ENTITY, "gateway_unavailable"), ("sideways", StatusCode::BAD_REQUEST, "invalid_routing")] {
        let name = format!("gw-refused-{routing}");
        let (got, body) = fixture
            .call("POST", "/v1/sessions", Some(serde_json::json!({
                "target": {"kind": "browse", "root_id": root.id, "path": "gw-repo"},
                "supervisor_cli": "claude",
                "name": name,
                "routing": routing,
            })))
            .await;
        assert_eq!(got, status, "{routing}: {body}");
        assert_eq!(body["error"], code, "{routing}: {body}");
        assert!(manager.find_session(Some(&name)).unwrap().is_none(), "{routing}: nothing launches");
    }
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
    let manager = crate::ui::factory::SessionManager::new();
    for name in ["q", "q2", "build_dev.v1"] {
        let metadata = crate::ui::factory::create_metadata(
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

// --- cas-9b08: worker lifecycle operations and factory:operate (brief S2) ---

const OPS_WORKER: &str = "swift-lark-3";
const OPS_GENERATION: &str = "swift-lark-3-gen-2";

impl OpsFixture {
    /// A live worker of the session whose current registration (its spawn
    /// generation) is `generation`.
    fn register_worker(&self, generation: &str) {
        let mut agent = cas_types::Agent::new(generation.to_string(), OPS_WORKER.to_string());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(OPS_SESSION.to_string());
        agent.heartbeat();
        crate::store::open_agent_store(&self.cas_dir)
            .unwrap()
            .register(&agent)
            .unwrap();
    }

    fn add_open_epic(&self) {
        let mut epic = cas_types::Task::new("cas-ops-epic".to_string(), "Ops epic".to_string());
        epic.task_type = cas_types::TaskType::Epic;
        crate::store::open_task_store(&self.cas_dir).unwrap().add(&epic).unwrap();
    }

    /// Pin the project's workers to a harness with no account probe, so
    /// the spawn body's login preflight does not depend on which CLIs this
    /// machine has logged in (`probe_account_auth` runs the real CLI).
    fn pin_worker_harness(&self) {
        let path = self.cas_dir.join("config.toml");
        let mut config = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!config.contains("[llm.worker]"), "fixture config already pins a worker harness");
        config.push_str("\n[llm.worker]\nharness = \"grok\"\n");
        std::fs::write(&path, config).unwrap();
    }

    fn spawn_queue(&self) -> Vec<cas_store::SpawnRequest> {
        crate::store::open_spawn_queue_store(&self.cas_dir)
            .unwrap()
            .peek(20)
            .unwrap()
    }
}

/// O3: adding a worker from the hub goes through the same MCP
/// `factory_spawn_workers` body, so it lands in the session's spawn queue
/// exactly as a supervisor's spawn would, under factory:operate.
#[tokio::test]
async fn operations_spawn_uses_factory_spawn_workers_queue() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = ops_fixture(operate_scopes());
    fixture.add_open_epic();
    fixture.pin_worker_harness();
    let mut events = fixture.events.subscribe();

    let (status, body) = fixture
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000001",
            "op": {"kind": "spawn_workers", "count": 1},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "spawn_workers", "{body}");

    let queued = fixture.spawn_queue();
    assert_eq!(queued.len(), 1, "one spawn request: {queued:?}");
    assert_eq!(queued[0].action, cas_store::SpawnAction::Spawn);
    assert_eq!(queued[0].count, Some(1));
    assert_eq!(queued[0].factory_session.as_deref(), Some(OPS_SESSION));

    let audit = fixture.audit("operation:spawn_workers");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    assert!(audit.iter().all(|row| row["required_scope"] == "factory:operate"));
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);

    // Bounds from the wire contract: 1-4 workers.
    let (status, _) = fixture
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000002",
            "op": {"kind": "spawn_workers", "count": 5},
            "expected": {},
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fixture.spawn_queue().len(), 1, "a refused spawn queues nothing");

}

/// O6 and O7 are destructive: factory:operate is refused with the scope that
/// is needed, and factory:manage stops the worker through
/// `factory_shutdown_workers`.
#[tokio::test]
async fn operations_stop_requires_factory_manage() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let operator = ops_fixture(operate_scopes());
    operator.register_worker(OPS_GENERATION);
    for (op_id, op) in [
        (
            "9b080000-0000-4000-8000-000000000011",
            serde_json::json!({"kind": "shutdown_workers", "workers": [OPS_WORKER]}),
        ),
        (
            "9b080000-0000-4000-8000-000000000012",
            serde_json::json!({"kind": "recycle_worker", "worker": OPS_WORKER}),
        ),
        (
            "9b080000-0000-4000-8000-000000000014",
            serde_json::json!({"kind": "bestow_crown"}),
        ),
    ] {
        let (status, body) = operator
            .operate(serde_json::json!({
                "op_id": op_id,
                "op": op,
                "expected": {"worker": OPS_WORKER, "generation": OPS_GENERATION},
            }))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"], "scope_denied");
        assert_eq!(body["required_scope"], "factory:manage");
    }
    assert!(operator.spawn_queue().is_empty(), "a refused stop queues nothing");

    let mut scopes = operate_scopes();
    scopes.insert(Scope::FactoryManage);
    let manager = ops_fixture(scopes);
    manager.register_worker(OPS_GENERATION);
    let (status, body) = manager
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000013",
            "op": {"kind": "shutdown_workers", "workers": [OPS_WORKER]},
            "expected": {"worker": OPS_WORKER, "generation": OPS_GENERATION},
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["kind"], "shutdown_workers");
    let queued = manager.spawn_queue();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].action, cas_store::SpawnAction::Shutdown);
    assert_eq!(queued[0].worker_names, vec![OPS_WORKER.to_string()]);
    let audit = manager.audit("operation:shutdown_workers");
    assert!(audit.iter().all(|row| row["required_scope"] == "factory:manage"), "{audit:?}");
}

/// Worker operations name the spawn generation the operator saw. A worker
/// that has since restarted is a different generation: 409 stale, the
/// current generation, and nothing queued or held.
#[tokio::test]
async fn operations_worker_generation_stale() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut scopes = operate_scopes();
    scopes.insert(Scope::FactoryManage);
    let fixture = ops_fixture(scopes);
    fixture.register_worker(OPS_GENERATION);

    for (op_id, op) in [
        (
            "9b080000-0000-4000-8000-000000000021",
            serde_json::json!({"kind": "shutdown_workers", "workers": [OPS_WORKER]}),
        ),
        (
            "9b080000-0000-4000-8000-000000000022",
            serde_json::json!({"kind": "recycle_worker", "worker": OPS_WORKER}),
        ),
        (
            "9b080000-0000-4000-8000-000000000023",
            serde_json::json!({"kind": "set_worker_hold", "worker": OPS_WORKER, "hold": true}),
        ),
    ] {
        let (status, body) = fixture
            .operate(serde_json::json!({
                "op_id": op_id,
                "op": op,
                "expected": {"worker": OPS_WORKER, "generation": "swift-lark-3-gen-1"},
            }))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "stale");
        assert_eq!(body["current"]["worker"], OPS_WORKER);
        assert_eq!(body["current"]["generation"], OPS_GENERATION);
    }
    assert!(fixture.spawn_queue().is_empty(), "a stale operation queues nothing");
    assert_eq!(
        crate::ui::factory::worker_holds_from_session_metadata_named(OPS_SESSION)
            .unwrap_or_default()
            .len(),
        0,
        "a stale hold holds nothing"
    );
}

/// factory:operate is a real scope in every spelling, and the one scope a
/// control device may grant itself besides session launch. factory:manage is
/// never self-granted.
#[tokio::test]
async fn scope_factory_operate_roundtrip() {
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    assert_eq!(Scope::parse("factory:operate").unwrap(), Scope::FactoryOperate);
    assert_eq!(Scope::parse("factory-operate").unwrap(), Scope::FactoryOperate);
    assert_eq!(Scope::FactoryOperate.as_str(), "factory:operate");
    assert_eq!(Scope::FactoryOperate.as_wire(), "factory-operate");

    let mut full_control = control_scopes();
    full_control.extend([Scope::PaneInput, Scope::PaneInterrupt]);
    let control = ops_fixture(full_control);
    let grant = |body: &'static str| {
        let fixture = &control;
        async move {
            fixture
                .call("POST", "/v1/auth/scopes", Some(serde_json::from_str(body).unwrap()))
                .await
        }
    };
    let (status, _) = grant(r#"{"add":["factory-manage"]}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "factory:manage is never self-granted");
    let (status, body) = grant(r#"{"add":["factory-operate"]}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["scopes"].as_array().unwrap().iter().any(|scope| scope == "factory:operate"
            || scope == "factory-operate"
            || scope == "FactoryOperate"),
        "{body}"
    );
    assert_eq!(control.audit("self_grant_factory_operate").len(), 1);
    let (status, _) = grant(r#"{"add":["factory-operate"]}"#).await;
    assert_eq!(status, StatusCode::OK, "granting again is idempotent");
    assert_eq!(control.audit("self_grant_factory_operate").len(), 1);

    // The granted scope is usable at once.
    control.add_open_epic();
    let (status, body) = control
        .operate(serde_json::json!({
            "op_id": "9b080000-0000-4000-8000-000000000031",
            "op": {"kind": "focus_epic", "epic_id": "cas-ops-epic"},
            "expected": {"epic_id": null},
        }))
        .await;
    assert_ne!(status, StatusCode::FORBIDDEN, "{body}");

    let read_only = ops_fixture(Scope::default_read_only());
    let (status, _) = read_only
        .call(
            "POST",
            "/v1/auth/scopes",
            Some(serde_json::json!({"add": ["factory-operate"]})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a read-only pairing cannot grant itself control");
}

/// cas-eaa3: Commander's app switcher opens Explorer on the session's project,
/// so the session wire shape carries the project's cloud identity, the same
/// canonical id sync uses, and omits it when there is none to name.
#[test]
fn eaa3_session_reports_the_projects_cloud_identity_for_explorer() {
    let project = tempfile::tempdir().unwrap();
    let cas_root = project.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        "[project]\ncanonical_id = \"github.com/acme/widget\"\n",
    )
    .unwrap();
    assert_eq!(
        cloud_project_id(&cas_root).as_deref(),
        Some("github.com/acme/widget"),
        "the pinned identity Explorer filters on"
    );

    let mut session = fixture_session("factory-main");
    assert!(
        !serde_json::to_value(&session)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("cloud_project_id"),
        "no identity, no field"
    );
    session.cloud_project_id = Some("github.com/acme/widget".into());
    assert_eq!(
        serde_json::to_value(&session).unwrap()["cloud_project_id"],
        "github.com/acme/widget"
    );
}

/// cas-6f79: Commander titled a project card with its canonical id ("cas-src").
/// The session's human name is the configured display name, else the main
/// project's folder, and never the canonical id.
#[test]
fn project_name_is_the_display_name_or_folder_never_the_canonical_id_cas_6f79() {
    let parent = tempfile::tempdir().unwrap();
    let cas_root = parent.path().join("widget").join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let config = cas_root.join("config.toml");
    std::fs::write(&config, "[project]\ncanonical_id = \"cas-src\"\ndisplay_name = \" Cassy \"\n").unwrap();
    assert_eq!(project_display_name(&cas_root).as_deref(), Some("Cassy"));
    std::fs::write(&config, "[project]\ncanonical_id = \"cas-src\"\ndisplay_name = \"\"\n").unwrap();
    assert_eq!(project_display_name(&cas_root).as_deref(), Some("widget"));
}

/// cas-2c559: `/v1/projects` needs only machine:read, but a live session's
/// project (cas-0273) is session data. A pairing that can only see machines
/// must not learn the folder of a running session in an unregistered project;
/// one that can read sessions sees it. The folder is not a git checkout, so it
/// is listed through the non-git fallback (its canonical path).
#[tokio::test]
async fn projects_list_live_session_folders_only_to_pairings_that_read_sessions_cas_2c559() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let _env = crate::test_support::TestEnvGuard::temp_home();
    let temp = private_tempdir();
    let folder = temp.path().join("plain-folder");
    std::fs::create_dir(&folder).unwrap();
    let mut session = fixture_session("factory-a");
    session.project_dir = Some(folder.join(".").to_string_lossy().into_owned());
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let pair = |scopes: std::collections::BTreeSet<Scope>| {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth.mint_pairing("https://controller.example", scopes.clone(), Utc::now()).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", "https://controller.example", scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        (signing, auth.exchange_pairing(exchange, Utc::now()).unwrap())
    };
    let machine_only = pair([Scope::MachineRead].into_iter().collect());
    let session_reader = pair([Scope::MachineRead, Scope::SessionRead].into_iter().collect());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![session])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth));
    let listed = |(signing, credential): &(SigningKey, DeviceCredential)| {
        let request = Request::get("/v1/projects")
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", credential.credential))
            .header("dpop", sign_dpop(signing, &credential.credential, "GET", "/v1/projects", Utc::now(), &uuid::Uuid::new_v4().to_string()))
            .body(Body::empty()).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
            body["projects"].as_array().unwrap().iter()
                .map(|p| (p["path"].as_str().unwrap().to_owned(), p["running_session"].as_str().map(str::to_owned)))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(listed(&machine_only).await, Vec::new(), "machine:read alone reveals no running session's folder");
    assert_eq!(
        listed(&session_reader).await,
        vec![(folder.canonicalize().unwrap().to_string_lossy().into_owned(), Some("factory-a".to_owned()))],
    );
}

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

/// cas-0625: a theme's scene opens only through a DPoP-minted ticket, runs
/// script in a sandbox that grants nothing else, is framed by the minting
/// origin alone, and closes when the minting device is revoked.
#[tokio::test]
async fn theme_scene_is_ticketed_and_served_in_a_script_only_sandbox() {
    use crate::theme::store::{Author, Intent, ThemeChoice, ThemeStore};
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let spec: crate::theme::ThemeSpec = serde_json::from_value(serde_json::json!({
        "name": "Gusts", "seeds": {"canvas": "#E4EBF1", "accent": "#2F6A9A"},
        "scene": "<!doctype html><title>scene</title>",
    })).unwrap();
    let theme = crate::theme::solve(&spec).unwrap().theme;
    let id = ThemeChoice::Custom(theme.clone()).id();
    let store = ThemeStore::new(&f.hub_root);
    store.set(ThemeChoice::Custom(theme), Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
    // The scene's theme is now history, not current; a colourway has no scene.
    store.set(ThemeChoice::Colourway("moss".into()), Author::operator(), Intent::Manual, chrono::Utc::now()).unwrap();
    let colourway = ThemeChoice::Colourway("moss".into()).id();
    let get = |path: String| f.app.clone().oneshot(Request::get(path).header("sec-fetch-dest", "iframe").body(Body::empty()).unwrap());

    let unsigned = f.app.clone().oneshot(Request::post(format!("/v1/theme/scene/{id}"))
        .header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED, "minting needs DPoP");
    for refused in [colourway.as_str(), "0000000000000000"] {
        let (status, _) = f.call("POST", &format!("/v1/theme/scene/{refused}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{refused} has no scene");
    }
    let (status, minted) = f.call("POST", &format!("/v1/theme/scene/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let url = minted["url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("/v1/scenes/") && url.ends_with(&format!("/{id}/wrapper")) && url.len() > "/v1/scenes/".len() + 40, "{url}");

    assert_eq!(f.app.clone().oneshot(Request::get(&url).body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::NOT_FOUND, "direct wrapper loads are refused");
    let wrapper = get(url.clone()).await.unwrap();
    assert_eq!(wrapper.status(), StatusCode::OK);
    assert_eq!(wrapper.headers()["content-security-policy"], super::visual_pages::scene_wrapper_csp("https://controller.example"));
    assert!(!wrapper.headers().contains_key("x-frame-options"));
    assert_eq!(to_bytes(wrapper.into_body(), usize::MAX).await.unwrap(), super::visual_pages::scene_wrapper().as_bytes());
    let scene_url = url.strip_suffix("wrapper").unwrap().to_owned() + "scene";
    let response = get(scene_url.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers["content-security-policy"],
        "sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example 'self'"
    );
    assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(headers["cache-control"].to_str().unwrap().contains("no-store"));
    assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
    assert!(!headers.contains_key("access-control-allow-origin"), "no origin may read a scene by script");
    assert_eq!(to_bytes(response.into_body(), usize::MAX).await.unwrap(), b"<!doctype html><title>scene</title>".as_slice());

    // The ticket opens that scene alone, and no visual-reply page.
    for path in [url.replace(&id, "0000000000000000"), url.replace(&id, &colourway), url.replace("/v1/scenes/", "/v1/pages/"), format!("/v1/scenes/not-a-ticket/{id}/wrapper"), format!("/v1/scenes/not-a-ticket/{id}/scene")] {
        let response = get(path.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{path}");
    }

    // Revoking the minting device closes the scene it opened.
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    for path in [url, scene_url] {
        assert_eq!(get(path).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
}

/// cas-3aff: a visual reply page opens only through a DPoP-minted ticket for
/// committed HTML in the session's thread, under a sandbox policy framed by the
/// minting origin alone, and serves only the page and passive sibling assets
/// through the shared session artifact path.
#[tokio::test]
async fn visual_reply_page_is_ticketed_sandboxed_and_serves_only_passive_assets() {
    use cas_store::{NewArtifact, SqliteArtifactStore};
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let upstream = wiremock::MockServer::start().await;
    let artifacts = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    for (id, mime, session) in [
        ("art-page", "text/html", OPS_SESSION),
        ("art-chart", "image/png", OPS_SESSION),
        ("art-diagram", "image/svg+xml", OPS_SESSION),
        ("art-other-page", "text/html", OPS_SESSION),
        ("art-data", "application/json", OPS_SESSION),
        ("art-foreign", "image/png", "another-session"),
    ] {
        artifacts.record_local(&NewArtifact {
            id: id.into(), task_id: OPS_TASK.into(), name: id.into(),
            mime: mime.into(), size_bytes: 6, sha256: "a".repeat(64),
        }).unwrap();
        artifacts.mark_uploaded(id, &format!("cloud-{id}")).unwrap();
        artifacts.mark_committed(id, None).unwrap();
        let row = queue.enqueue_with_session("supervisor", "operator", "report", session).unwrap();
        queue.stamp_operator_reply(row, "status", &[cas_types::ArtifactRef {
            artifact_id: id.into(), name: id.into(), mime: mime.into(), size_bytes: 6, sha256: "a".repeat(64),
        }]).unwrap();
    }
    let mut candidate = fixture_session(OPS_SESSION);
    candidate.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
    let events = MachineEventBus::new(4);
    f.app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![candidate])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()), events,
    ).with_auth(f.auth.clone()).with_artifact_cloud_client(
        crate::artifacts::cloud::ArtifactUploadClient::new(&upstream.uri(), "fixture-cloud-token"),
    ));
    let blob_origin = upstream.uri();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/api/artifacts/"))
        .respond_with(move |request: &wiremock::Request| {
            let id = request.url.path().split('/').nth(3).unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": id, "url": format!("{blob_origin}/blob/{id}"),
                "expires_at": (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
            }))
        }).mount(&upstream).await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/blob/"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"<h1></h1>"[..6].to_vec()))
        .mount(&upstream).await;
    let get = |path: String, origin: Option<&str>| {
        let request = Request::get(path);
        let request = match origin { Some(origin) => request.header("origin", origin), None => request };
        f.app.clone().oneshot(request.body(Body::empty()).unwrap())
    };

    let unsigned = f.app.clone().oneshot(Request::post(format!("/v1/sessions/{OPS_SESSION}/artifacts/art-page/page"))
        .header("origin", "https://controller.example").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(unsigned.status(), StatusCode::UNAUTHORIZED, "minting needs DPoP");
    for refused in ["art-chart", "art-missing", "art-foreign"] {
        let (status, _) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/{refused}/page"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{refused} is not an HTML page in this thread");
    }
    let (status, minted) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/art-page/page"), None).await;
    assert_eq!(status, StatusCode::OK);
    let page_url = minted["url"].as_str().unwrap().to_owned();
    let ticket_root = page_url.strip_suffix("art-page").unwrap().to_owned();
    assert!(ticket_root.starts_with("/v1/pages/") && ticket_root.len() > "/v1/pages/".len() + 40, "{page_url}");
    assert!(upstream.received_requests().await.unwrap().is_empty(), "minting never fetches the page");

    let expected_csp = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self' data:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example";
    for (path, mime) in [(page_url.clone(), "text/html"), (format!("{ticket_root}art-chart"), "image/png")] {
        let response = get(path.clone(), Some("null")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let headers = response.headers();
        assert_eq!(headers["content-security-policy"], expected_csp, "{path}");
        assert_eq!(headers.get_all("content-security-policy").iter().count(), 1);
        assert_eq!(headers["content-type"], mime);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert!(headers["cache-control"].to_str().unwrap().contains("no-store"));
        assert!(!headers.contains_key("x-frame-options"), "frame-ancestors replaces DENY for the minting origin");
        assert!(!headers.contains_key("access-control-allow-origin"), "no origin may read a page by script");
    }
    // cas-a473: an SVG sibling, a document when opened alone, also keeps the
    // media route's own sandbox beside the page policy.
    let svg = get(format!("{ticket_root}art-diagram"), None).await.unwrap();
    assert_eq!(svg.status(), StatusCode::OK);
    let policies: Vec<_> = svg.headers().get_all("content-security-policy").iter().map(|value| value.to_str().unwrap().to_owned()).collect();
    assert_eq!(policies, [expected_csp, "default-src 'none'; sandbox"]);

    // A second page, JSON, another session's file, a missing artifact and an
    // unknown ticket are refused under Commander's own strict policy.
    for path in [
        format!("{ticket_root}art-other-page"),
        format!("{ticket_root}art-data"),
        format!("{ticket_root}art-foreign"),
        format!("{ticket_root}art-missing"),
        "/v1/pages/not-a-ticket/art-page".to_owned(),
    ] {
        let response = get(path.clone(), None).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(response.headers()["x-frame-options"], "DENY", "{path}");
        assert!(response.headers()["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'none'"), "{path}");
    }

    // Revoking the minting device closes the page it opened.
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    assert_ne!(get(page_url, None).await.unwrap().status(), StatusCode::OK);
}

#[cfg(unix)]
#[tokio::test]
async fn paired_session_previews_only_its_intact_local_publication() {
    use crate::artifacts::{PublishContext, paths::PublishRoots, publish};
    use cas_store::SqliteArtifactStore;

    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let artifacts_root = f._temp.path().join("artifacts");
    std::fs::write(
        f.cas_dir.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", artifacts_root.to_str().unwrap()),
    ).unwrap();
    let roots = PublishRoots::new(&f.cas_dir, &artifacts_root, OPS_TASK);
    let source = roots.task_artifacts_dir.join("screenshots/evidence.png");
    let png = include_bytes!("../../../hub-web/e2e/media/evidence.png");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, png).unwrap();
    let store = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let outcome = publish(&PublishContext {
        store: &store,
        roots,
        task_id: OPS_TASK.into(),
        cloud: None,
    }, &source).unwrap();
    assert_eq!(outcome.artifact.status, "local");
    assert!(outcome.artifact.cloud_artifact_id.is_none());
    let id = &outcome.artifact.id;

    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    let row = queue.enqueue_with_session("supervisor", "operator", "media", OPS_SESSION).unwrap();
    queue.stamp_operator_reply(row, "status", &[outcome.artifact_ref()]).unwrap();
    let sessions = [OPS_SESSION, "another-session"].map(|name| {
        let mut session = fixture_session(name);
        session.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
        session
    });
    f.app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(sessions.to_vec())),
        Arc::new(PreAuthAuthorizer),
        MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), f.events.clone()),
        f.events.clone(),
    ).with_auth(f.auth.clone()).with_effective_origin("https://controller.example"));

    let ticket_route = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/ticket");
    let foreign_ticket = format!("/v1/sessions/another-session/artifacts/{id}/ticket");
    assert_eq!(f.call("POST", &foreign_ticket, None).await.0, StatusCode::NOT_FOUND);
    let (status, ticket) = f.call("POST", &ticket_route, None).await;
    assert_eq!(status, StatusCode::OK);
    let content = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content?t={}", ticket["ticket"].as_str().unwrap());
    let fetch = || f.app.clone().oneshot(Request::get(content.as_str()).body(Body::empty()).unwrap());
    let response = fetch().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(&to_bytes(response.into_body(), png.len()).await.unwrap()[..], &png[..]);

    let mut changed = png.to_vec();
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&source, changed).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
    std::fs::remove_file(&source).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
    let foreign = f._temp.path().join("not-in-artifacts.png");
    std::fs::write(&foreign, png).unwrap();
    std::os::unix::fs::symlink(&foreign, &source).unwrap();
    assert_eq!(fetch().await.unwrap().status(), StatusCode::NOT_FOUND);
}

/// Media elements need reusable, narrowly scoped capabilities instead of a
/// pairing credential in a URL (cas-1b35). One table drives the public router.
#[tokio::test]
async fn file_card_tickets_stream_documents_only_as_inert_text_and_recheck_pairing() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let report = f.cas_dir.parent().unwrap().join("report.html");
    let bytes = "<h1>Report</h1><script>parent.compromised=true</script>";
    std::fs::write(&report, bytes).unwrap();
    let id = format!("file-{}", URL_SAFE_NO_PAD.encode(report.to_str().unwrap()));
    let route = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}");
    let (status, ticket) = f.call("POST", &format!("{route}/ticket"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ticket["name"], "report.html");
    assert_eq!(ticket["mime"], "text/html");
    let content = format!("{route}/content?t={}", ticket["ticket"].as_str().unwrap());
    let get = || f.app.clone().oneshot(Request::get(&content).body(Body::empty()).unwrap());
    let response = get().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
    assert!(response.headers().get_all("content-security-policy").iter().any(|policy| policy == "default-src 'none'; sandbox"));
    assert_eq!(axum::body::to_bytes(response.into_body(), 1024).await.unwrap().as_ref(), bytes.as_bytes());
    f.auth.revoke_device(&f.device_id, chrono::Utc::now()).unwrap();
    assert_eq!(get().await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn media_tickets_bind_thread_pairing_and_stream_ranges() {
    use cas_store::{NewArtifact, SqliteArtifactStore};
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let upstream = wiremock::MockServer::start().await;
    let artifacts = SqliteArtifactStore::open(&f.cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir).unwrap();
    for (id, mime, session, size) in [
        ("art-image", "image/png", OPS_SESSION, 6),
        ("art-video", "video/mp4", OPS_SESSION, 6),
        ("art-svg", "image/SvG+xMl", OPS_SESSION, 6),
        ("art-stream", "video/mp4", OPS_SESSION, 2 * 1024 * 1024),
        ("art-pdf", "application/pdf", OPS_SESSION, 6),
        ("art-html", "text/html", OPS_SESSION, 6),
        ("art-large", "image/png", OPS_SESSION, cas_types::ARTIFACT_MAX_BYTES + 1),
        ("art-foreign", "image/png", "another-session", 6),
    ] {
        artifacts.record_local(&NewArtifact {
            id: id.into(), task_id: OPS_TASK.into(), name: id.into(),
            mime: mime.into(), size_bytes: size, sha256: "a".repeat(64),
        }).unwrap();
        artifacts.mark_uploaded(id, &format!("cloud-{id}")).unwrap();
        artifacts.mark_committed(id, None).unwrap();
        let row = queue.enqueue_with_session("supervisor", "operator", "media", session).unwrap();
        queue.stamp_operator_reply(row, "status", &[cas_types::ArtifactRef {
            artifact_id: id.into(), name: id.into(), mime: mime.into(),
            size_bytes: size, sha256: "a".repeat(64),
        }]).unwrap();
    }
    let mut candidate = fixture_session(OPS_SESSION);
    candidate.project_dir = Some(f.cas_dir.parent().unwrap().display().to_string());
    let events = MachineEventBus::new(4);
    let media_state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![candidate])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(4), events.clone()), events,
    ).with_auth(f.auth.clone()).with_artifact_cloud_client(
        crate::artifacts::cloud::ArtifactUploadClient::new(&upstream.uri(), "fixture-cloud-token")
    );
    let tick = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start = std::time::Instant::now();
    let media_state = media_state.with_artifact_stream_clock(Arc::new(move || {
        // First chunk, half a second, one second, then frozen: no wall-clock wait.
        let tick = tick.fetch_add(1, std::sync::atomic::Ordering::SeqCst).min(2);
        start + std::time::Duration::from_millis(tick as u64 * 500)
    }));
    f.app = router(media_state.clone());
    let origin = upstream.uri();
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/api/artifacts/"))
        .respond_with(move |request: &wiremock::Request| {
            let id = request.url.path().split('/').nth(3).unwrap();
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": id, "url": format!("{origin}/blob/{id}"),
                "expires_at": (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
            }))
        }).mount(&upstream).await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path_regex("^/blob/"))
        .respond_with(|request: &wiremock::Request| {
            assert!(request.headers.get("authorization").is_none(), "cloud bearer must stay at Cloud");
            if request.url.path().ends_with("cloud-art-stream") {
                return wiremock::ResponseTemplate::new(200).set_body_bytes(vec![b'v'; 2 * 1024 * 1024]);
            }
            match request.headers.get("range").and_then(|value| value.to_str().ok()) {
                Some("bytes=2-4") => wiremock::ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 2-4/6").set_body_bytes(b"cde"),
                Some("bytes=0-0") => wiremock::ResponseTemplate::new(206)
                    .insert_header("Content-Range", "bytes 0-0/6").set_body_bytes(b"a"),
                None => wiremock::ResponseTemplate::new(200).set_body_bytes(b"abcdef"),
                range => panic!("unexpected fixture Range {range:?}"),
            }
        }).mount(&upstream).await;
    let mut tickets = std::collections::BTreeMap::new();
    for (session, artifact, expected) in [
        (OPS_SESSION, "art-image", StatusCode::OK),
        (OPS_SESSION, "art-video", StatusCode::OK),
        (OPS_SESSION, "art-svg", StatusCode::OK),
        (OPS_SESSION, "art-stream", StatusCode::OK),
        (OPS_SESSION, "art-pdf", StatusCode::OK),
        (OPS_SESSION, "art-html", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-large", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-missing", StatusCode::NOT_FOUND),
        (OPS_SESSION, "art-foreign", StatusCode::NOT_FOUND),
        ("another-session", "art-image", StatusCode::NOT_FOUND),
    ] {
        let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/ticket");
        let (status, body) = f.call("POST", &uri, None).await;
        assert_eq!(status, expected, "{uri}");
        if expected == StatusCode::OK {
            assert!(!body["ticket"].as_str().unwrap().is_empty());
            tickets.insert(artifact, body["ticket"].as_str().unwrap().to_owned());
            assert!(body.get("url").is_none());
            let expires = chrono::DateTime::parse_from_rfc3339(body["expires_at"].as_str().unwrap()).unwrap();
            assert!(expires > chrono::Utc::now());
            assert!(expires <= chrono::Utc::now() + chrono::Duration::minutes(5));
        }
        assert!(upstream.received_requests().await.unwrap().is_empty(), "ticket issuance never fetches upstream");
    }
    // Count actual auth-store reads through the router, across many body chunks.
    let before_checks = f.auth.active_context_check_count();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-stream/content?t={}", tickets["art-stream"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap().len(), 2 * 1024 * 1024);
    let checks = f.auth.active_context_check_count() - before_checks;
    let mut followup_failures = Vec::new();
    if checks != 4 { followup_failures.push(format!("auth reads: expected two eager and two timed checks, got {checks}")); }
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-svg/content?t={}", tickets["art-svg"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/SvG+xMl");
    if !response.headers().get_all("content-security-policy").iter().any(|value| value == "default-src 'none'; sandbox") {
        followup_failures.push("SVG response lacks restrictive sandbox CSP".to_owned());
    }
    assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), &b"abcdef"[..]);
    assert!(followup_failures.is_empty(), "{}", followup_failures.join("; "));
    // The new GET rows fetched upstream; ticket issuance above still did not.
    let initial_fetches = upstream.received_requests().await.unwrap().len();
    // Same paired origin, independently authenticated device, insufficient scope.
    let denied_key = p256::ecdsa::SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
    let denied_scopes = [Scope::MachineRead].into_iter().collect();
    let now = chrono::Utc::now();
    let invitation = f.auth.mint_pairing("https://controller.example", denied_scopes, now).unwrap();
    let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test",
        "https://controller.example", [Scope::MachineRead].into_iter().collect());
    exchange.public_key_jwk = public_jwk(&denied_key);
    let denied = f.auth.exchange_pairing(exchange, now).unwrap();
    let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-image/ticket");
    let response = f.app.clone().oneshot(Request::post(&uri).header("origin", "https://controller.example")
        .header("authorization", format!("DPoP {}", denied.credential))
        .header("dpop", sign_dpop(&denied_key, &denied.credential, "POST", &uri, now, &uuid::Uuid::new_v4().to_string()))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(upstream.received_requests().await.unwrap().len(), initial_fetches);
    let post_uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-image/ticket");
    let now = chrono::Utc::now();
    let context = f.auth.authenticate_dpop(&format!("DPoP {}", f.credential),
        &sign_dpop(&f.signing, &f.credential, "POST", &post_uri, now, &uuid::Uuid::new_v4().to_string()),
        "https://controller.example", "POST", &post_uri, now).unwrap();
    const HTML_MIME_ALLOWLIST: &[&str] = &["text/html"];
    let html = crate::hub::artifact_proxy::issue_session_artifact_ticket(
        &media_state, &context, OPS_SESSION, "art-html", HTML_MIME_ALLOWLIST,
    ).await.unwrap();
    let (bound, principal) = crate::hub::artifact_proxy::authenticate_session_artifact_ticket(
        &media_state, &html.ticket, "art-html",
    ).unwrap();
    assert_eq!(bound, OPS_SESSION);
    let page_bytes = crate::hub::artifact_proxy::fetch_session_artifact(
        &media_state, principal, &bound, "art-html", &axum::http::HeaderMap::new(), HTML_MIME_ALLOWLIST,
    ).await;
    assert_eq!(page_bytes.status(), StatusCode::OK);
    assert_eq!(page_bytes.headers()["content-type"], "text/html");
    assert_eq!(to_bytes(page_bytes.into_body(), 64).await.unwrap(), &b"abcdef"[..]);
    tickets.insert("art-html", html.ticket);
    for (id, requested, expected, mime, bytes) in [
        ("art-image", None, StatusCode::OK, "image/png", &b"abcdef"[..]),
        ("art-video", Some("bytes=2-4"), StatusCode::PARTIAL_CONTENT, "video/mp4", &b"cde"[..]),
        ("art-video", Some("bytes=0-0"), StatusCode::PARTIAL_CONTENT, "video/mp4", &b"a"[..]),
        ("art-pdf", None, StatusCode::OK, "application/pdf", &b"abcdef"[..]),
        // A valid HTML page capability never widens the media facade's fixed MIME list.
        ("art-html", None, StatusCode::NOT_FOUND, "text/html", &b""[..]),
    ] {
        let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content?t={}", tickets[id]);
        let mut request = Request::get(&uri).header("origin", "https://controller.example");
        if let Some(range) = requested { request = request.header("range", range); }
        let before = upstream.received_requests().await.unwrap().len();
        let response = f.app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), expected, "{id}");
        if expected == StatusCode::NOT_FOUND {
            assert_eq!(upstream.received_requests().await.unwrap().len(), before, "HTML media facade fetched upstream");
            continue;
        }
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["accept-ranges"], "bytes");
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        assert!(response.headers()["access-control-expose-headers"].to_str().unwrap().contains("Content-Range"));
        if requested.is_some() {
            assert_eq!(response.headers()["content-range"], if bytes.len() == 1 { "bytes 0-0/6" } else { "bytes 2-4/6" });
        }
        assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), bytes);
    }
    for (id, expected) in [("art-image", StatusCode::OK), ("art-foreign", StatusCode::NOT_FOUND),
        ("art-missing", StatusCode::NOT_FOUND), ("art-html", StatusCode::NOT_FOUND),
        ("art-large", StatusCode::NOT_FOUND)] {
        let before = upstream.received_requests().await.unwrap().len();
        let uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/{id}/content");
        let (status, _) = f.call("GET", &uri, None).await;
        assert_eq!(status, expected, "DPoP {id}");
        if expected != StatusCode::OK {
            assert_eq!(upstream.received_requests().await.unwrap().len(), before, "{id} fetched upstream");
        }
    }
    let range_uri = format!("/v1/sessions/{OPS_SESSION}/artifacts/art-video/content?t={}", tickets["art-video"]);
    let before = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(range_uri).header("range", "bytes=99-")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()["content-range"], "bytes */6");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    let auth_path = f.hub_root.join("auth.json");
    let saved = std::fs::read(&auth_path).unwrap();
    std::fs::write(&auth_path, b"not-json").unwrap();
    let before = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-image/content?t={}", tickets["art-image"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    std::fs::write(auth_path, saved).unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "auth storage outage is retryable");
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    artifacts.revoke("art-pdf", "supervisor", "Harmless media cleanup").unwrap();
    let before_revoke = upstream.received_requests().await.unwrap().len();
    let response = f.app.clone().oneshot(Request::get(format!(
        "/v1/sessions/{OPS_SESSION}/artifacts/art-pdf/content?t={}", tickets["art-pdf"]))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(upstream.received_requests().await.unwrap().len(), before_revoke);
    let expired = f.auth.issue_media_ticket(&context, OPS_SESSION, "art-video", now - chrono::Duration::minutes(6)).unwrap().ticket;
    let valid = tickets["art-image"].clone();
    let mut tampered = valid.clone();
    tampered.replace_range(3..4, if &tampered[3..4] == "A" { "B" } else { "A" });
    for (case, session, artifact, mut ticket) in [
        ("missing", OPS_SESSION, "art-image", String::new()),
        ("expired", OPS_SESSION, "art-video", expired),
        ("tampered", OPS_SESSION, "art-image", tampered),
        ("wrong artifact", OPS_SESSION, "art-pdf", valid.clone()),
        ("wrong session", "another-session", "art-image", valid.clone()),
        ("epoch", OPS_SESSION, "art-image", valid.clone()),
        ("revoked", OPS_SESSION, "art-image", valid),
    ] {
        if case == "epoch" {
            let uri = "/v1/auth/refresh";
            f.auth.refresh_device_credential(&format!("DPoP {}", f.credential),
                &sign_dpop(&f.signing, &f.credential, "POST", uri, now, &uuid::Uuid::new_v4().to_string()),
                "https://controller.example", "POST", uri, now).unwrap();
        }
        if case == "revoked" {
            // Use a freshly issued capability in the new epoch, so this row
            // proves revocation instead of merely repeating the epoch case.
            let fresh = f.auth.list_devices().unwrap().into_iter().find(|device| device.device_id == f.device_id).unwrap();
            let fresh_context = AuthContext { credential_id: fresh.credential_id, ..context.clone() };
            ticket = f.auth.issue_media_ticket(&fresh_context, OPS_SESSION, "art-image", now).unwrap().ticket;
            f.auth.revoke_device(&f.device_id, now).unwrap();
        }
        let before = upstream.received_requests().await.unwrap().len();
        let uri = format!("/v1/sessions/{session}/artifacts/{artifact}/content?t={ticket}");
        let response = f.app.clone().oneshot(Request::get(&uri).header("range", "bytes=0-0")
            .body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{case}");
        assert_eq!(upstream.received_requests().await.unwrap().len(), before, "{case} fetched upstream");
        if case == "expired" {
            let (status, fresh) = f.call("POST", &format!("/v1/sessions/{OPS_SESSION}/artifacts/art-video/ticket"), None).await;
            assert_eq!(status, StatusCode::OK);
            let response = f.app.clone().oneshot(Request::get(format!(
                "/v1/sessions/{OPS_SESSION}/artifacts/art-video/content?t={}", fresh["ticket"].as_str().unwrap()))
                .header("range", "bytes=0-0").body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()["content-range"], "bytes 0-0/6");
            assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), &b"a"[..]);
        }
    }
}

/// Terminal facts survive metadata deletion and hub restart; a replacement
/// with the same name cannot inherit the old generation's end state.
#[test]
fn cec1_session_end_projection_survives_cleanup_without_ending_a_replacement() {
    use crate::ui::factory::{SessionManager, create_metadata};
    use crate::ui::factory::SessionEndOutcome;
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    let env = crate::test_support::TestEnvGuard::temp_home();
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
    let manager = SessionManager::new();
    let mut metadata = create_metadata("ended-session", std::process::id(), "supervisor-a", &[], None, project.to_str(), Some(4173));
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

/// A connected Commander reads the catalog and the selected sessions' status
/// every five seconds. Over idle projects a minute of those reads asks git
/// nothing: each read used to resolve every listed session's project with
/// `git rev-parse`, several times per row, thousands of times a minute.
#[test]
fn idle_minute_of_catalog_and_status_reads_spawns_no_git() {
    use crate::ui::factory::{SessionEndOutcome, SessionManager, create_metadata};
    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let manager = SessionManager::new();
    let mut live = Vec::new();
    for project in ["alpha", "beta"] {
        let dir = env.home().join(project);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&dir).status().unwrap().success());
        crate::store::init_cas_dir(&dir).unwrap();
        let ended = create_metadata(&format!("{project}-ended"), std::process::id(), "supervisor", &[], None, dir.to_str(), None);
        manager.save_metadata(&ended).unwrap();
        manager.record_ended(&ended.name, SessionEndOutcome {
            at: "2026-12-08T18:00:00Z".into(), reason: "prompt_input_exit".into(),
            workers_stopped: vec![], worker_states: vec![], orphans: vec![], unverified: vec![],
        }).unwrap();
        manager.remove_metadata(&ended.name).unwrap();
        let session = create_metadata(&format!("{project}-live"), std::process::id(), "supervisor", &[], None, dir.to_str(), Some(4173));
        manager.save_metadata(&session).unwrap();
        live.push(session.name);
    }
    let trace = env.home().join("git.trace");
    env.set("GIT_TRACE", &trace);
    let model = LocalSessionReadModel::default();
    let heartbeat = || {
        assert_eq!(model.list_sessions().unwrap().len(), 4);
        for name in &live {
            let session = crate::bridge::server::session::resolve_session_by_name(name).unwrap();
            let root = crate::bridge::server::session::cas_root_for_session_with_fallback(&session, None).unwrap();
            crate::bridge::server::session::build_status_json(&session, &root, 20).unwrap();
        }
    };
    heartbeat();
    std::fs::write(&trace, "").unwrap();
    for _ in 0..12 {
        heartbeat();
    }
    let gits = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(gits.is_empty(), "{gits}");
}

#[path = "accounts_route_tests.rs"]
mod accounts_route_tests;

/// Native model observations reach both read APIs without borrowing another role/session.
#[test]
fn native_model_switch_projects_role_scoped_model_effort_in_catalog_and_status() {
    use crate::store::{AgentStore, init_cas_dir};
    use crate::ui::factory::create_metadata;
    use cas_types::{Agent, AgentRole};
    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let project = env.home().join("model-project");
    let root = init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    // A Claude host's own effort would otherwise answer for an unreported one.
    env.remove("CLAUDE_EFFORT");
    let store = crate::store::open_agent_store(&root).unwrap();
    let session = SessionInfo { name: "model-session".into(),
        metadata: create_metadata("model-session", std::process::id(), "lead", &["helper".into()], None, project.to_str(), Some(4173)),
        is_running: true, socket_exists: true };
    for (id, role, harness, model, effort) in [
        ("lead", AgentRole::Supervisor, "claude", "claude-opus-5-5", "high"),
        ("helper", AgentRole::Worker, "codex", "gpt-6.1-sol", "xhigh"),
    ] {
        let mut agent = Agent::new_with_role(id.into(), id.into(), role);
        agent.factory_session = Some(session.name.clone());
        let prefix = if role == AgentRole::Worker { "worker" } else { "supervisor" };
        agent.metadata.insert(format!("{prefix}_cli"), harness.into());
        // Opposite-role launch defaults cannot supply this pane's observations.
        agent.metadata.insert(if role == AgentRole::Worker { "supervisor_model" } else { "worker_model" }.into(), "wrong-model".into());
        store.register(&agent).unwrap();
        let input = serde_json::from_value(serde_json::json!({
            "session_id": id, "hook_event_name":"PostModelSwitch",
            "from_model":"old", "to_model":model, "effort":{"level":effort}
        })).unwrap();
        crate::hooks::handle_hook("PostModelSwitch", input).unwrap();
    }
    let catalog = serde_json::to_value(hub_session(&session)).unwrap();
    assert_eq!(catalog["model"], "claude-opus-5-5");
    assert_eq!(catalog["effort"], "high");
    assert_eq!(catalog["workers"], serde_json::json!(["helper"]));
    let status = serde_json::to_value(crate::bridge::server::session::build_status_json(&session, &root, 20).unwrap()).unwrap();
    for view in [&catalog, &status] {
        let agents = view["agents"].as_array().unwrap();
        for (name, harness, model, effort) in [("lead", "claude", "claude-opus-5-5", "high"), ("helper", "codex", "gpt-6.1-sol", "xhigh")] {
            let row = agents.iter().find(|row| row["name"] == name).unwrap();
            assert_eq!(row["harness"], harness);
            assert_eq!(row["model"], model);
            assert_eq!(row["effort"], effort);
        }
    }
    // Re-registration from the original launch cannot undo the observed selection.
    let mut launch = cas_types::Agent::new_with_role("lead".into(), "lead".into(), AgentRole::Supervisor);
    launch.factory_session = Some(session.name.clone());
    launch.metadata.insert("supervisor_cli".into(), "claude".into());
    launch.metadata.insert("supervisor_model".into(), "stale-launch".into());
    crate::mcp::daemon::register_with_role_reconciliation(store.as_ref(), &launch, Some(AgentRole::Supervisor)).unwrap();
    assert_eq!(serde_json::to_value(hub_session(&session)).unwrap()["model"], "claude-opus-5-5");
    // A pre-switch attempt is not a completed selection.
    crate::hooks::handle_hook("PreModelSwitch", serde_json::from_value(serde_json::json!({"session_id":"lead", "to_model":"unconfirmed"})).unwrap()).unwrap();
    assert_eq!(serde_json::to_value(hub_session(&session)).unwrap()["model"], "claude-opus-5-5");
    // A same-model selection can also change effort; absence cannot retain stale high.
    crate::hooks::handle_hook("PostModelSwitch", serde_json::from_value(serde_json::json!({"session_id":"lead", "to_model":"claude-opus-5-5"})).unwrap()).unwrap();
    assert!(serde_json::to_value(hub_session(&session)).unwrap().get("effort").is_none());
    // Changing models without an effort observation clears the old model's effort.
    crate::hooks::handle_hook("PostModelSwitch", serde_json::from_value(serde_json::json!({"session_id":"lead", "to_model":"claude-sonnet-5-5"})).unwrap()).unwrap();
    let changed = serde_json::to_value(hub_session(&session)).unwrap();
    assert_eq!(changed["model"], "claude-sonnet-5-5");
    assert!(changed.get("effort").is_none());
    let missing = serde_json::to_value(hub_session(&SessionInfo { name:"unreported".into(), ..session })).unwrap();
    assert!(missing.get("model").is_none());
    assert!(missing.get("effort").is_none());
}

/// cas-8125: the catalog never borrows another session's, worker's, or hub's version.
#[test]
fn supervisor_mcp_versions_stay_bound_to_the_live_session_cas_8125() {
    use crate::factory_binary_skew::{ServerVersion, Snapshot};
    use crate::store::{AgentStore, init_cas_dir};
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_support::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = init_cas_dir(project.path()).unwrap();
    let mut supervisor = Agent::new_with_role("lead-id".into(), "lead".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("badge-session".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let session = SessionInfo {
        name: "badge-session".into(),
        metadata: crate::ui::factory::create_metadata("badge-session", std::process::id(), "lead", &[], None, project.path().to_str(), Some(4173)),
        is_running: true, socket_exists: true,
    };
    let observed = ServerVersion { name: "lead".into(), role: AgentRole::Supervisor,
        session: Some("badge-session".into()), pid: 42, version: Some("9.99.1".into()), build: None, front_version: None, older: true };
    for (name, role, owner, version, duplicate, live, expected) in [
        ("lead", AgentRole::Supervisor, "badge-session", Some("9.99.1"), None, true, Some("9.99.1")),
        ("lead", AgentRole::Supervisor, "another-session", Some("9.99.1"), None, true, None),
        ("another-lead", AgentRole::Supervisor, "badge-session", Some("9.99.1"), None, true, None),
        ("lead", AgentRole::Worker, "badge-session", Some("9.99.1"), None, true, None),
        ("lead", AgentRole::Supervisor, "badge-session", None, None, true, None),
        ("lead", AgentRole::Supervisor, "badge-session", Some("9.99.1"), Some("9.99.2"), true, None),
        ("lead", AgentRole::Supervisor, "badge-session", Some("9.99.1"), None, false, None),
    ] {
        let model = LocalSessionReadModel::default();
        let mut servers = vec![ServerVersion { name: name.into(), role, session: Some(owner.into()),
            version: version.map(str::to_owned), older: version.is_some(), ..observed.clone() }];
        if let Some(version) = duplicate {
            servers.push(ServerVersion { pid: 43, version: Some(version.into()), older: false, ..observed.clone() });
        }
        // Inject the already independently tested Factory MCP snapshot boundary;
        // exercise the real registry/session projection and wire omission below.
        model.versions.lock().unwrap().insert(root.clone(), CachedVersions {
            read_at: std::time::Instant::now(),
            snapshot: Some((Snapshot { installed: "9.99.2".into(), servers }, Some("d140f3f".into()))),
            fronts: super::mcp_fronts_stamp(&root),
            installed_at: chrono::DateTime::from_timestamp(1_800_000_000, 0),
        });
        let row = model.project(&[SessionInfo { is_running: live, ..session.clone() }]).remove(0);
        let wire = serde_json::to_value(row).unwrap();
        assert_eq!(wire.get("mcp_version").and_then(|value| value.as_str()), expected, "{name}/{role:?}/{owner}/{live}");
        assert_eq!(wire["mcp_reload_needed"], expected.is_some());
        if expected.is_some() {
            assert_eq!(wire["installed_version"], "9.99.2");
            assert_eq!(wire["installed_at"], "2027-01-15T08:00:00Z");
            for (build, reload_needed) in [("c140f3f", true), ("d140f3f", false)] {
                {
                    let mut versions = model.versions.lock().unwrap();
                    let (snapshot, _) = versions.get_mut(&root).unwrap().snapshot.as_mut().unwrap();
                    snapshot.servers[0].version = Some(snapshot.installed.clone());
                    snapshot.servers[0].build = Some(build.into());
                    snapshot.servers[0].older = false;
                }
                let row = model.project(std::slice::from_ref(&session)).remove(0);
                assert_eq!(serde_json::to_value(row).unwrap()["mcp_reload_needed"], reload_needed);
            }
            // cas-8c4f: a reload's new MCP front makes the cached pre-reload version stale at once.
            std::fs::create_dir_all(root.join("mcp-fronts")).unwrap();
            std::fs::write(root.join("mcp-fronts").join(format!("{}.json", std::process::id())), "{}").unwrap();
            let row = model.project(std::slice::from_ref(&session)).remove(0);
            assert_ne!(row.mcp_version.as_deref(), Some("9.99.2"), "the cached pre-reload version must not outlive a new front");
            std::fs::remove_dir_all(root.join("mcp-fronts")).unwrap();
        }
    }
}

/// cas-93d1: a `cas hub preview` origin reads live data, but its device holds
/// only read scopes, every mutation class is refused (including mutation
/// routes that name a read scope, self-grant and pane input), and the device
/// stops authenticating, refresh included, when the preview window ends. A
/// live-origin device on the same hub is unaffected.
#[tokio::test]
async fn preview_origin_reads_but_every_mutation_class_is_refused_until_its_window_ends_cas_93d1() {
    use chrono::{Duration, Utc};
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    let temp = private_tempdir();
    let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
    let now = Utc::now();
    let until = now + Duration::hours(1);
    let every: std::collections::BTreeSet<Scope> = [
        Scope::MachineRead, Scope::SessionRead, Scope::SessionLaunch, Scope::PaneRead, Scope::PaneInput,
        Scope::MessageSend, Scope::PaneInterrupt, Scope::FactoryOperate, Scope::FactoryManage, Scope::HubAdmin,
    ].into_iter().collect();
    let pair = |origin: &str, preview: bool, scopes: std::collections::BTreeSet<Scope>| {
        let signing = SigningKey::random(&mut OsRng);
        let invitation = if preview { auth.mint_preview_pairing(origin, Some("cas-93d1"), until, now) } else { auth.mint_pairing(origin, scopes.clone(), now) }.unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", origin, scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        auth.exchange_pairing(exchange, now).map(|credential| (signing, credential))
    };
    let preview = "http://127.0.0.1:4999";
    assert!(pair(preview, true, every.clone()).is_err(), "a preview invitation never yields a mutating scope");
    let (preview_key, preview_device) = pair(preview, true, Scope::default_read_only()).unwrap();
    let (live_key, live_device) = pair("https://controller.example", false, every.clone()).unwrap();
    let events = MachineEventBus::new(16);
    let state = HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![])),
        Arc::new(PreAuthAuthorizer), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ).with_auth(auth.clone());
    let headers = |key: &SigningKey, credential: &DeviceCredential, origin: &str, method: &str, at| {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("origin", origin.parse().unwrap());
        headers.insert("authorization", format!("DPoP {}", credential.credential).parse().unwrap());
        headers.insert("dpop", sign_dpop(key, &credential.credential, method, "/v1/probe", at, &uuid::Uuid::new_v4().to_string()).parse().unwrap());
        headers
    };
    let read = super::server::authorize(&state, HubAction::SessionRead, Scope::SessionRead, &headers(&preview_key, &preview_device, preview, "GET", now), "GET", "/v1/probe")
        .unwrap().unwrap();
    assert!(read.preview);
    assert_eq!(read.scopes, Scope::default_read_only());
    for scope in every.iter().copied() {
        assert!(super::server::authorize(&state, HubAction::Mutation, scope, &headers(&preview_key, &preview_device, preview, "POST", now), "POST", "/v1/probe").is_err(),
            "preview mutation with {scope:?} must be refused");
        assert!(super::server::authorize(&state, HubAction::Mutation, scope, &headers(&live_key, &live_device, "https://controller.example", "POST", now), "POST", "/v1/probe").is_ok(),
            "a live device holding {scope:?} is unaffected");
    }
    let input = ClientMessage::Input { pane_id: "worker-1".into(), data: b"x".to_vec() };
    assert!(!read.has(required_scope(&input).unwrap()), "pane input over the socket needs a scope the preview never holds");
    assert!(auth.grant_own_scope(&read, Scope::SessionLaunch, now).is_err());
    // The window ends: no authentication, and no refresh that extends it.
    let after = until + Duration::seconds(1);
    let authenticate = |key: &SigningKey, credential: &DeviceCredential, origin: &str, jti: &str| auth.authenticate_dpop(
        &format!("DPoP {}", credential.credential), &sign_dpop(key, &credential.credential, "GET", "/v1/probe", after, jti), origin, "GET", "/v1/probe", after);
    assert!(authenticate(&preview_key, &preview_device, preview, "preview-after").is_err());
    let refresh = sign_dpop(&preview_key, &preview_device.credential, "POST", "/v1/auth/refresh", after, "refresh-after-preview");
    assert!(auth.refresh_device_credential(&format!("DPoP {}", preview_device.credential), &refresh, preview, "POST", "/v1/auth/refresh", after).is_err());
    assert!(authenticate(&live_key, &live_device, "https://controller.example", "live-after").is_ok());
    // Commander links the parked task to the preview only while it runs.
    assert_eq!(auth.live_previews(now).unwrap().iter().map(|window| (window.origin.as_str(), window.task.as_deref())).collect::<Vec<_>>(), [(preview, Some("cas-93d1"))]);
    assert!(auth.live_previews(after).unwrap().is_empty());
}

/// cas-b521: Commander reads a command's retained receipt after its daemon is gone.
mod retained_command_receipts {
    use super::*;
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    use crate::store::supervisor_commands::{Write, write};

    struct Device { signing: SigningKey, credential: String, id: String }
    struct Fixture { _env: crate::test_support::TestEnvGuard, _hub: tempfile::TempDir, app: axum::Router, root: std::path::PathBuf, project: std::path::PathBuf, devices: [Device; 2] }

    fn fixture() -> Fixture {
        let env = crate::test_support::TestEnvGuard::temp_home();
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
        let manager = SessionManager::new();
        let mut metadata = crate::ui::factory::create_metadata(name, pid, "lead", &[], None, f.project.to_str(), None);
        metadata.daemon_pid_starttime = starttime;
        manager.save_daemon_metadata(metadata, &f.root).unwrap();
        if ended {
            manager.record_ended(name, crate::ui::factory::SessionEndOutcome {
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
        let birth = birth(&f, "orderly", pid, crate::mcp::daemon::read_pid_starttime(pid), true);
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
        let birth = birth(&f, "live", pid, crate::mcp::daemon::read_pid_starttime(pid), false);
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
        let birth = birth(&f, "live", pid, crate::mcp::daemon::read_pid_starttime(pid), false);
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
        let mut replacement = crate::ui::factory::create_metadata("reused", pid, "lead-2", &[], None, f.project.to_str(), None);
        replacement.daemon_pid_starttime = crate::mcp::daemon::read_pid_starttime(pid);
        SessionManager::new().save_daemon_metadata(replacement, &f.root).unwrap();
        assert_eq!(get(&f, 0, "/v1/sessions/reused/commands/cmd-earlier").await.0, StatusCode::NOT_FOUND);
    }
}

/// cas-b01a: Commander's "Restart hub" is an operator mutation. A pairing
/// without factory:manage is refused and restarts nothing.
#[tokio::test]
async fn machine_restart_needs_factory_manage_and_restarts_the_hub_once() {
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;

    let origin = "http://127.0.0.1:4173";
    let mut manage = Scope::default_read_only();
    manage.insert(Scope::FactoryManage);
    for (scopes, status, restarts) in [
        (Scope::default_read_only(), StatusCode::FORBIDDEN, 0),
        (manage, StatusCode::ACCEPTED, 1),
    ] {
        let temp = private_tempdir();
        let auth = AuthStore::open(temp.path().join("hub"), "machine-test").unwrap();
        let now = chrono::Utc::now();
        let signing = SigningKey::random(&mut OsRng);
        let invitation = auth.mint_pairing(origin, scopes.clone(), now).unwrap();
        let mut exchange = PairingExchange::test_fixture(invitation.token, "machine-test", origin, scopes);
        exchange.public_key_jwk = public_jwk(&signing);
        let credential = auth.exchange_pairing(exchange, now).unwrap();
        let source = RecordingReadModel::with_sessions(vec![]);
        let events = MachineEventBus::new(16);
        let app = router(
            HubState::new(
                SessionCatalog::new(source.clone()),
                Arc::new(PreAuthAuthorizer),
                MachineIdentity { id: "machine-test".into() },
                DaemonConnector::new(SessionMultiplexer::new(8), events.clone()),
                events,
            )
            .with_auth(auth.clone())
            .with_effective_origin(origin),
        );
        let response = app
            .oneshot(
                Request::post("/v1/machine/restart")
                    .header("origin", origin)
                    .header("authorization", format!("DPoP {}", credential.credential))
                    .header("dpop", sign_dpop(&signing, &credential.credential, "POST", "/v1/machine/restart", now, &uuid::Uuid::new_v4().to_string()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(source.restart_count(), restarts);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
        if status == StatusCode::FORBIDDEN {
            assert_eq!(body["error"], "scope_denied");
            assert_eq!(body["required_scope"], "factory:manage");
        }
    }
}

/// cas-b01a: the restart runs the installed binary's own lifecycle command at
/// the address the hub already serves.
#[test]
fn hub_restart_command_runs_the_installed_binary_at_the_recorded_address() {
    let command = super::hub_restart_command(std::path::Path::new("/opt/cas/bin/cas"), "127.0.0.1", 4317);
    assert_eq!(command.get_program(), "/opt/cas/bin/cas");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["hub", "restart", "--bind", "127.0.0.1", "--port", "4317"]
    );
}

/// The hub and agent apply and revert the local choice, then report its palette.
#[tokio::test]
async fn theme_write_is_read_back_and_announced() {
    use crate::theme::capture::Shots;
    use crate::theme::ops::{SetRequest, Themes};
    use crate::theme::store::Author;
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{Value, json};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request as CloudRequest, ResponseTemplate};

    async fn next_report(
        reports: &mut tokio::sync::mpsc::UnboundedReceiver<(Value, bool)>,
    ) -> (Value, bool) {
        tokio::time::timeout(std::time::Duration::from_secs(10), reports.recv())
            .await
            .expect("Cloud received a theme report")
            .unwrap()
    }

    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: cloud.uri(),
        token: Some("fixture-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(f.hub_root.parent().unwrap())
    .unwrap();
    let machine = super::MachineIdentityStore::new(&f.hub_root)
        .load_or_create()
        .unwrap()
        .id;
    let (send, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let latest = std::sync::Mutex::new(None::<DateTime<Utc>>);
    Mock::given(method("PUT"))
        .and(path("/api/me/commander-theme"))
        .and(header("Authorization", "Bearer fixture-token"))
        .respond_with(move |request: &CloudRequest| {
            let body: Value = request.body_json().unwrap();
            let at: DateTime<Utc> = body["set_at"].as_str().unwrap().parse().unwrap();
            if body["colourway"] == "graphite" {
                send.send((body, false)).unwrap();
                return ResponseTemplate::new(503).set_delay(std::time::Duration::from_secs(4));
            }
            let mut latest = latest.lock().unwrap();
            let applied = latest.is_none_or(|winner| at > winner);
            if applied {
                *latest = Some(at);
            }
            let lost_response = body["colourway"] == "moss" && applied;
            send.send((body, applied)).unwrap();
            if lost_response {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"applied": applied}))
            }
        })
        .expect(7)
        .mount(&cloud)
        .await;

    let mut events = f.events.subscribe();
    let (status, body) = f
        .call("PUT", "/v1/theme", Some(json!({"colourway": "moss"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let moss = json!({"kind": "colourway", "colourway": "moss", "machine_id": machine, "set_at": body["current"]["set_at"]});
    assert_eq!(next_report(&mut reports).await, (moss.clone(), true));
    assert_eq!(next_report(&mut reports).await, (moss, false));
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("ThemeChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::ThemeChanged);
    assert_eq!(event.payload.expect("payload")["revision"], 1);
    let (status, theme) = f.call("GET", "/v1/theme", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(theme["current"]["choice"], json!({"colourway": "moss"}));
    assert_eq!(theme["owner"], "operator");

    let applied_at: DateTime<Utc> = theme["set_at"].as_str().unwrap().parse().unwrap();
    let themes = Themes::new(&f.hub_root);
    let agent = || Author {
        name: "agent-test".into(),
        role: "supervisor".into(),
    };
    let preview = themes
        .preview_with(
            json!({
                "name": "Fixture Rose",
                "seeds": {"canvas": "#EFE6EC", "accent": "#C2416B"},
                "scene": "<!doctype html><svg></svg>",
            }),
            applied_at,
            |_, _| {
                Ok(Shots {
                    captures: vec![],
                    unreadable: vec![],
                })
            },
        )
        .unwrap();
    let custom_at = applied_at + Duration::nanoseconds(1);
    themes
        .set(
            agent(),
            SetRequest {
                preview_id: Some(preview.preview_id),
                intent: Some("requested".into()),
                ..Default::default()
            },
            custom_at,
        )
        .unwrap();
    assert_eq!(preview.theme.light.len(), 15);
    assert_eq!(preview.theme.dark.len(), 15);
    let custom = json!({"kind": "custom", "name": "Fixture Rose", "machine_id": machine, "set_at": custom_at,
        "light": preview.theme.light, "dark": preview.theme.dark});
    assert_eq!(next_report(&mut reports).await, (custom, true));

    // An older report from a local revert cannot replace a newer Cloud choice.
    let stale_at = applied_at - Duration::nanoseconds(1);
    themes.revert(agent(), None, stale_at).unwrap();
    let stale = json!({"kind": "colourway", "colourway": "moss", "machine_id": machine, "set_at": stale_at});
    assert_eq!(next_report(&mut reports).await, (stale, false));

    let (status, body) = f
        .call("POST", "/v1/theme/revert", Some(json!({"to": "default"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let slate = json!({"kind": "colourway", "colourway": "slate", "machine_id": machine, "set_at": body["current"]["set_at"]});
    assert_eq!(next_report(&mut reports).await, (slate, true));

    // The local result is readable while Cloud is still unavailable.
    let changed = tokio::task::spawn_blocking(move || {
        themes.set(
            agent(),
            SetRequest {
                colourway: Some("graphite".into()),
                intent: Some("requested".into()),
                ..Default::default()
            },
            Utc::now(),
        )
    });
    let changed = tokio::time::timeout(std::time::Duration::from_secs(3), changed)
        .await
        .expect("local apply did not wait for Cloud")
        .unwrap()
        .unwrap();
    let (status, theme) = f.call("GET", "/v1/theme", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(theme["current"]["choice"], json!({"colourway": "graphite"}));
    assert_eq!(theme["set_at"], changed["set_at"]);
    let graphite = json!({"kind": "colourway", "colourway": "graphite", "machine_id": machine, "set_at": changed["set_at"]});
    assert_eq!(next_report(&mut reports).await, (graphite.clone(), false));
    assert_eq!(next_report(&mut reports).await, (graphite, false));
    cloud.verify().await;
}

/// A show a supervisor fires is announced once as ShowFired, with its author,
/// and a show fired before the hub started is never announced.
#[tokio::test]
async fn a_fired_show_is_announced_once_with_its_author() {
    let root = tempfile::tempdir().unwrap();
    let theme = root.path().join("theme");
    let heart = crate::theme::show::validate(serde_json::json!({"shells": [{"shape": "heart"}]})).unwrap();
    let author = |name: &str| crate::theme::store::Author { name: name.into(), role: "supervisor".into() };
    let store = crate::theme::show::ShowStore::new(&theme);
    store.fire(heart.clone(), author("old-owl-1"), chrono::Utc::now() - chrono::Duration::minutes(5)).unwrap();

    let events = MachineEventBus::new(16);
    let mut stream = events.subscribe();
    let _watch = super::watch_theme(root.path(), events.clone()).unwrap();
    store.fire(heart, author("agile-hawk-33"), chrono::Utc::now()).unwrap();

    let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.recv())
        .await
        .expect("ShowFired is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::ShowFired);
    let record = event.payload.expect("payload");
    assert_eq!((record["seq"].as_u64(), record["author"]["name"].as_str()), (Some(2), Some("agile-hawk-33")));
    assert_eq!(record["show"]["shells"][0]["shape"], "heart");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), stream.recv()).await.is_err(),
        "one show is announced once"
    );
}

#[tokio::test]
async fn commander_plays_a_saved_show_once_on_two_hub_streams() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_support::TestEnvGuard::temp_home();
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: cloud.uri(),
        default_team_id: Some("fixture".into()),
        token: Some("fixture-token".into()),
        ..Default::default()
    }.save_user().unwrap();
    let cloud_show_list = "/api/teams/fixture/shows";
    Mock::given(method("GET"))
        .and(path(cloud_show_list))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "shows": [{"name":"Encore", "description":"A heart in pink"}]
        })))
        .up_to_n_times(1)
        .mount(&cloud).await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fixture/shows/Encore"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "show": {"spec":{"name":"Encore", "shells":[{"shape":"heart"}]}}
        })))
        .expect(1)
        .mount(&cloud).await;

    let f = ops_fixture([Scope::MachineRead, Scope::SessionRead].into_iter().collect());
    let _watch = super::watch_theme(&f.hub_root, f.events.clone()).unwrap();
    let route = "/v1/theme/shows";
    let (status, list) = f.call("GET", route, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["shows"][0]["name"], "release");
    assert_eq!(list["shows"][0]["builtin"], true);
    assert_eq!(list["shows"][1], json!({"name":"Encore", "description":"A heart in pink", "builtin":false}));

    let mut clients = Vec::new();
    let timeout = std::time::Duration::from_secs(5);
    for _ in 0..2 {
        let response = f.response("GET", "/v1/events", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        tokio::time::timeout(timeout, async {
            while let Some(frame) = stream.next().await {
                if std::str::from_utf8(&frame.unwrap()).unwrap().contains("event: replay_complete") {
                    return;
                }
            }
            panic!("the event stream ended during replay");
        }).await.expect("each client completes replay before playback");
        clients.push(stream);
    }

    let (status, fired) = f.call("POST", route, Some(json!({"name":"Encore"}))).await;
    assert_eq!(status, StatusCode::OK, "{fired}");
    let before_retry = chrono::Utc::now();
    let (status, refused) = f.call("POST", route, Some(json!({"name":"release"}))).await;
    let after_retry = chrono::Utc::now();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
    assert_eq!(refused["code"], "show_rate_limited");
    let retry_at: chrono::DateTime<chrono::Utc> = serde_json::from_value(refused["retry_at"].clone()).unwrap();
    let retry_after_ms = refused["retry_after_ms"].as_i64().unwrap();
    let remaining = |now| retry_at.signed_duration_since(now).num_milliseconds().max(0);
    assert!((remaining(after_retry)..=remaining(before_retry)).contains(&retry_after_ms), "{refused}");
    for mut stream in clients {
        let frame = tokio::time::timeout(timeout, stream.next()).await
            .expect("each client receives the live event").unwrap().unwrap();
        let event: serde_json::Value = std::str::from_utf8(&frame).unwrap().lines()
            .find_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap()).unwrap();
        assert_eq!(event["kind"], "show_fired", "{event}");
        assert_eq!(event["payload"]["seq"], fired["seq"]);
        assert_eq!(event["payload"]["author"]["role"], "operator");
        assert_eq!(event["payload"]["show"]["name"], "Encore");
        assert_eq!(event["payload"]["show"]["shells"][0]["shape"], "heart");
        assert!(tokio::time::timeout(std::time::Duration::from_millis(250), stream.next()).await.is_err());
    }

    Mock::given(method("GET"))
        .and(path(cloud_show_list))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&cloud).await;
    let (status, list) = f.call("GET", route, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["shows"].as_array().unwrap().len(), 1);
    assert_eq!(list["shows"][0]["name"], "release");
    assert_eq!(list["shows"][0]["builtin"], true);
    assert_eq!(list["library_error"]["code"], "library_unavailable");
    let fallback = ops_fixture([Scope::MachineRead].into_iter().collect());
    let (status, body) = fallback.call("POST", route, Some(json!({"name":"release"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn theme_image_is_served_by_its_id() {
    let f = ops_fixture([Scope::MachineRead].into_iter().collect());
    let images = f.hub_root.join("theme/images");
    std::fs::create_dir_all(&images).unwrap();
    std::fs::write(images.join("0123456789abcdef"), b"\xff\xd8\xff\xe0 dusk").unwrap();
    std::fs::write(images.join("fedcba9876543210"), b"GIF89a").unwrap();

    let get = |id: &'static str| {
        let uri = format!("/v1/theme/image/{id}");
        let proof = sign_dpop(&f.signing, &f.credential, "GET", &uri, chrono::Utc::now(), &uuid::Uuid::new_v4().to_string());
        let request = Request::builder()
            .uri(uri)
            .header("origin", "https://controller.example")
            .header("authorization", format!("DPoP {}", f.credential))
            .header("dpop", proof)
            .body(Body::empty())
            .unwrap();
        f.app.clone().oneshot(request)
    };
    let kept = get("0123456789abcdef").await.unwrap();
    assert_eq!(kept.status(), StatusCode::OK);
    assert_eq!(kept.headers()["content-type"], "image/jpeg");
    assert_eq!(to_bytes(kept.into_body(), usize::MAX).await.unwrap(), b"\xff\xd8\xff\xe0 dusk".as_slice());
    for absent in ["fedcba9876543210", "0000000000000000", "state.json"] {
        assert_eq!(get(absent).await.unwrap().status(), StatusCode::NOT_FOUND, "{absent}");
    }
}
