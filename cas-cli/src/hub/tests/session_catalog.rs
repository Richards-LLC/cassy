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
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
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

#[cfg(unix)]
#[tokio::test]
async fn launch_profiles_follow_the_resolved_projects_account_policy() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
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
    let target = crate::hub::projects::list_projects(&[]).unwrap().pop().unwrap().target;
    std::fs::write(home.join(".cas/config.toml"), format!("[hub]\nlaunch_roots = [{}]\n", serde_json::to_string(repos.path()).unwrap())).unwrap();
    let browse = crate::hub::projects::LaunchTarget::Browse {
        root_id: crate::hub::projects::configured_launch_roots().unwrap()[0].id.clone(),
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

/// `GET /v1/sessions` reported "0 workers" for a session running five, because
/// the read model trusted the session file's `workers[]` — which the factory
/// leaves empty — instead of the live roster the TUI already reads.
#[test]
fn h5_session_worker_roster_comes_from_the_live_registry_not_the_session_file() {
    use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
    use crate::ui::factory::{SessionInfo, create_metadata};
    use cas_types::{AgentRole, AgentStatus, AgentType};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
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

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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
        crate::hub::activity_label("supervisor", "worker-1"),
        "supervisor → worker-1"
    );
    assert_eq!(
        crate::hub::activity_label("commander:Daniel@Pixel 10", "supervisor"),
        "Commander → supervisor"
    );
    assert_eq!(
        crate::hub::activity_label("relay-watchdog", "operator"),
        "relay-watchdog → Commander"
    );
    assert_eq!(
        crate::hub::activity_label("lifecycle-wake:worker-died:8290", "supervisor"),
        "lifecycle-wake → supervisor"
    );
    assert_eq!(
        crate::hub::activity_label("terminal", "terminal-history"),
        "terminal → supervisor"
    );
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
    let root = crate::hub::projects::configured_launch_roots().unwrap().into_iter().next().expect("the Petrastella launch root");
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
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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

/// A connected Commander reads the catalog and the selected sessions' status
/// every five seconds. Over idle projects a minute of those reads asks git
/// nothing: each read used to resolve every listed session's project with
/// `git rev-parse`, several times per row, thousands of times a minute.
#[test]
fn idle_minute_of_catalog_and_status_reads_spawns_no_git() {
    use crate::ui::factory::{SessionEndOutcome, SessionManager, create_metadata};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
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

/// cas-8125: the catalog never borrows another session's, worker's, or hub's version.
#[test]
fn supervisor_mcp_versions_stay_bound_to_the_live_session_cas_8125() {
    use crate::factory_binary_skew::{ServerVersion, Snapshot};
    use crate::store::{AgentStore, init_cas_dir};
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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
            fronts: crate::hub::mcp_fronts_stamp(&root),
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
