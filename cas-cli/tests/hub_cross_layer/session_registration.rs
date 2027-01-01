use super::*;

/// The catalog follows each recorded supervisor account, never the hub's
/// provider environment; a machine-only pairing cannot read those identities.
#[tokio::test]
async fn conversation_catalog_uses_recorded_accounts_and_session_read_scope_cas_c021() {
    use chrono::Utc;
    use p256::ecdsa::SigningKey;
    use p256::elliptic_curve::rand_core::OsRng;
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    use crate::ui::factory::create_metadata;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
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
        ("unbound", "opencode", None, None),
        ("mismatched", "opencode", None, None),
        ("work", "opencode", Some(home.join(".opencode-work")), None),
        ("legacy", "claude", None, None),
        ("unknown", "new-harness", None, None),
    ];
    let mut sessions = Vec::new();
    for (name, harness, selector, _) in &cases {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        if *name == "work" {
            env.set("CAS_OPENCODE_ACCOUNT_DIR", home.join(".opencode-work"));
        } else {
            env.remove("CAS_OPENCODE_ACCOUNT_DIR");
        }
        env.set("CLAUDE_CONFIG_DIR", &claude);
        env.set("CODEX_HOME", &codex);
        if name.starts_with("default-") {
            env.remove("CLAUDE_CONFIG_DIR");
            env.remove("CODEX_HOME");
        }
        if *name == "claude" {
            env.set(cas_mux::gateway::TRANSPORT_ENV, "gateway");
        } else {
            env.remove(cas_mux::gateway::TRANSPORT_ENV);
        }
        let mut agent = cas_types::Agent::new(format!("catalog-{name}"), name.to_string());
        agent.role = cas_types::AgentRole::Supervisor;
        agent.factory_session = Some(name.to_string());
        crate::mcp::daemon::apply_factory_worker_metadata(&mut agent, None);
        if *name == "unbound" {
            agent.metadata.remove("supervisor_account_profile");
            agent.metadata.remove("supervisor_account_harness");
        } else if *name == "mismatched" {
            agent.metadata.insert("supervisor_account_harness".into(), "codex".into());
        } else if *name == "legacy" {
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
    let transcript = cas_mux::opencode_session_transcript_path(&cas_root, "catalog-opencode");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(transcript, r#"{"type":"step_usage","tokens":{"input":17000,"output":24,"cache":{"read":2300,"write":700}},"window":100000}"#).unwrap();
    // Valid but unrelated ambient accounts must not fill in legacy identities.
    env.set("CLAUDE_CONFIG_DIR", &codex);
    env.set("CODEX_HOME", &claude);
    env.set("CAS_OPENCODE_ACCOUNT_DIR", home.join(".opencode-unrelated"));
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
            assert_eq!(row["supervisor_route"].as_str(), (*name == "claude").then_some("gateway"), "{name}");
        }
        let row = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
        for (name, key) in [("default-claude", Some("claude:main")), ("default-codex", Some("codex:main")), ("grok", Some("grok:default")), ("claude", None), ("legacy", None), ("opencode", Some("opencode:main")), ("unbound", None), ("mismatched", None), ("work", Some("opencode:work"))] {
            assert_eq!(row(name)["account"].as_str(), key, "{name}");
        }
        assert_eq!(row("default-claude")["usage"]["source"], "Claude Code statusline snapshot");
        assert_eq!(row("default-codex")["usage"]["source"], "Codex session snapshot");
        assert_eq!(row("grok")["usage"], serde_json::json!({"source":"Grok's usage panel","read_at":"2026-01-01T00:00:00Z",
            "windows":[{"name":"weekly","used_percent":12.5,"resets_at":"2099-01-01T00:00:00Z"}]}));
        let opencode = &row("opencode")["usage"];
        assert_eq!(opencode["source"], "OpenCode's session record");
        assert_eq!(opencode["windows"], serde_json::json!([{"name":"Context","used_percent":20.0,"resets_at":null}]));
        assert!(row("legacy").get("usage").is_none());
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
    assert_eq!(on_gateway["claude"], on_gateway["default-claude"],
        "gateway-routed supervisor without a matching local OAuth folder still shows live gateway usage");
    assert_eq!(on_gateway["default-codex"], serde_json::json!({"source":"Home gateway","windows":[],"reason":"Not on the home gateway: no usage reading."}));
    assert_eq!(on_gateway["grok"]["source"], "Grok's usage panel", "Grok has no gateway");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "one dashboard read for every session");

    let claude_base = crate::accounts::Provider::Claude.base_dir(&home);
    std::fs::create_dir_all(&claude_base).unwrap();
    let mut neutral = cas_types::Agent::new("catalog-neutral-gw".into(), "neutral-gw".into());
    neutral.role = cas_types::AgentRole::Supervisor;
    neutral.factory_session = Some("neutral-gw".into());
    neutral.metadata.insert("supervisor_cli".into(), "claude".into());
    neutral.metadata.insert("supervisor_account_harness".into(), "claude".into());
    neutral.metadata.insert("supervisor_account_dir".into(), claude_base.to_string_lossy().into_owned());
    neutral.metadata.insert("supervisor_transport".into(), "gateway".into());
    agents.register(&neutral).unwrap();
    let neutral_session = SessionInfo {
        name: "neutral-gw".into(),
        metadata: create_metadata("neutral-gw", std::process::id(), "neutral-gw", &[], None, project.to_str(), Some(4173)),
        is_running: true,
        socket_exists: true,
    };
    let projected_neutral = LocalSessionReadModel::default().project(&[neutral_session]);
    assert_eq!(projected_neutral[0].supervisor_route.as_deref(), Some("gateway"));
    assert_eq!(
        serde_json::to_value(&projected_neutral[0].usage).unwrap(),
        on_gateway["default-claude"],
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "reuses cached dashboard read");
}

/// Native model observations reach both read APIs without borrowing another role/session.
#[test]
fn native_model_switch_projects_role_scoped_model_effort_in_catalog_and_status() {
    use crate::store::{AgentStore, init_cas_dir};
    use crate::ui::factory::create_metadata;
    use cas_types::{Agent, AgentRole};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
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
