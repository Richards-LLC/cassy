use super::*;

#[path = "../../../tests/hub_cross_layer/session_registration.rs"]
mod registration;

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
async fn claude_picker_refreshes_only_the_routed_session_and_rechecks_the_pick() {
    use cas_factory_runtime::factory::daemon::runtime::supervisor_commands::tests::claude_gateway_picker;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{header, method, path}};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let account = env.home().join(".claude-work");
    let (project, pick) = claude_gateway_picker(&account).await;
    let gateway = MockServer::start().await;
    let key = project.path().join("client.key");
    std::fs::write(&key, "test-key").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(project.path().join(".cas/config.toml"), format!(
        "[factory.gateway]\nenabled = true\nendpoint = {:?}\nkey_file = {:?}\nclients = ['claude']\n",
        gateway.uri(), key,
    )).unwrap();
    let mut direct = fixture_session("direct");
    direct.harness = Some("claude".into());
    direct.project_dir = Some(project.path().display().to_string());
    direct.account = Some("claude:work".into());
    let mut routed = direct.clone();
    routed.name = "routed".into();
    routed.supervisor_route = Some("gateway".into());
    let events = MachineEventBus::new(16);
    let app = router(HubState::new(
        SessionCatalog::new(RecordingReadModel::with_sessions(vec![direct, routed])),
        Arc::new(ExactOriginReadAuthorizer("https://controller.example")), MachineIdentity { id: "machine-test".into() },
        DaemonConnector::new(SessionMultiplexer::new(8), events.clone()), events,
    ));
    let read = |session: &str| {
        let request = Request::get(format!("/v1/sessions/{session}/models"))
            .header("origin", "https://controller.example").body(Body::empty()).unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
            let ids = body["groups"][0]["models"].as_array().unwrap().iter()
                .map(|model| model["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
            (ids, body["stale"].as_bool().unwrap())
        }
    };
    let listing = |ids: &[&str]| Mock::given(method("GET")).and(path("/v1/models"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": ids.iter().map(|id| serde_json::json!({"id": id})).collect::<Vec<_>>()
        })));
    let fresh = "claude-opus-99-7";
    let default = cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude);
    let (baseline, _) = read("direct").await;
    assert!(gateway.received_requests().await.unwrap().is_empty());
    assert!(!baseline.iter().any(|id| id == fresh));
    listing(&["claude-sonnet-99-1"]).mount(&gateway).await;
    tokio::time::pause();
    let (before, stale) = read("routed").await;
    assert!(!stale && before.iter().any(|id| id == "claude-sonnet-99-1"));
    assert!(!before.iter().any(|id| id == fresh));
    assert_eq!(read("routed").await.0, before);
    assert_eq!(gateway.received_requests().await.unwrap().len(), 1);
    gateway.reset().await;
    listing(&[fresh, fresh, "claude-haiku-99", "opus", "gpt-99", "claude-opus-99x"]).mount(&gateway).await;
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join(".claude.json"), r#"{"additionalModelOptionsCache":[{"value":"local-only","label":"Local"}]}"#).unwrap();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    let (mut after, stale) = read("routed").await;
    assert!(!stale);
    assert_eq!(after.pop().as_deref(), Some(fresh));
    assert_eq!(after.pop().as_deref(), Some("local-only"));
    assert_eq!(after, baseline);
    assert!(!read("direct").await.0.iter().any(|id| id == fresh));
    assert_eq!(gateway.received_requests().await.unwrap().len(), 1);
    assert_eq!(pick(fresh).await.unwrap(), format!("/model {fresh}"));
    gateway.reset().await;
    assert!(pick(fresh).await.is_err(), "a withdrawn ID must not reach the pane");
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    let (fallback, stale) = read("routed").await;
    assert!(stale && fallback.iter().any(|id| id == "local-only"));
    assert!(!fallback.iter().any(|id| id == fresh));
    assert_eq!(read("direct").await, (fallback, false));
    assert_eq!(gateway.received_requests().await.unwrap().len(), 2);
    assert_eq!(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude), default);
    assert!(!cas_factory::registry().unwrap().recipes.values().any(|recipe| recipe.model == fresh));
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
        metadata: factory_test_host().create_metadata(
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
    assert!(!mapped.agents.is_empty());
    assert!(
        !mapped.dormant,
        "a fresh registered supervisor keeps the row live"
    );
    assert_eq!(mapped.epic_id.as_deref(), Some("cas-5d94"));
    assert_eq!(mapped.liveness, DaemonLiveness::Live);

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
        metadata: factory_test_host().create_metadata(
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
        metadata: factory_test_host().create_metadata(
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

#[tokio::test]
async fn sessions_catalog_lists_live_supervisors_with_empty_rosters() {
    let mut metadata = factory_test_host().create_metadata(
        "remote", std::process::id(), "supervisor", &[], None, None, Some(4175),
    );
    metadata.worker_host = Some(cas_workflow::factory_session_scope::WorkerHost {
        machine: "Mac".into(), name: "supervisor".into(), session: "factory-a".into(),
        train: "private".into(), owner: "private".into(), generation: "1".into(), predecessor: None,
    });
    let host = hub_session(&SessionInfo {
        name: "remote".into(), metadata, is_running: true, socket_exists: true,
    });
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
        host,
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
        cas_runtime::agent_liveness::WORKER_STALE_SECS
    );
    assert_eq!(default_catalog["stopped_sessions"][0]["name"], "stopped");
    assert_eq!(default_catalog["worker_hosts"][0]["worker_host"], serde_json::json!({
        "machine": "Mac", "name": "supervisor", "session": "factory-a"
    }));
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

#[test]
fn e335_catalog_passes_keep_listed_registries_open() {
    use crate::store::init_cas_dir;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = private_tempdir();
    let cas_root = init_cas_dir(project.path()).unwrap();
    let session_name = "hub-pinned-registry";
    let session = SessionInfo {
        name: session_name.to_string(),
        metadata: factory_test_host().create_metadata(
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

    let pinned = LocalSessionReadModel::pinned_registry_count;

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

/// Dismissal belongs to a session birth on the hub, surviving new pairings and restart.
#[tokio::test]
async fn ended_dismissal_is_shared_durable_and_generation_bound() {
    let mut f = ops_fixture([Scope::SessionRead].into_iter().collect());
    let mut ended = fixture_session("ended-a");
    ended.started_at = Some("2026-10-31T10:00:00Z".into());
    ended.ended = Some(SessionEndOutcome {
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
    let manager = factory_test_host().session_manager();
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
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let manager = factory_test_host().session_manager();
    let mut live = Vec::new();
    for project in ["alpha", "beta"] {
        let dir = env.home().join(project);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&dir).status().unwrap().success());
        crate::store::init_cas_dir(&dir).unwrap();
        let ended = factory_test_host().create_metadata(&format!("{project}-ended"), std::process::id(), "supervisor", &[], None, dir.to_str(), None);
        manager.save_metadata(&ended).unwrap();
        manager.record_ended(&ended.name, SessionEndOutcome {
            at: "2026-12-08T18:00:00Z".into(), reason: "prompt_input_exit".into(),
            workers_stopped: vec![], worker_states: vec![], orphans: vec![], unverified: vec![],
        }).unwrap();
        manager.remove_metadata(&ended.name).unwrap();
        let session = factory_test_host().create_metadata(&format!("{project}-live"), std::process::id(), "supervisor", &[], None, dir.to_str(), Some(4173));
        manager.save_metadata(&session).unwrap();
        live.push(session.name);
    }
    let trace = env.home().join("git.trace");
    env.set("GIT_TRACE", &trace);
    let model = LocalSessionReadModel::default();
    let heartbeat = || {
        assert_eq!(model.list_sessions().unwrap().len(), 4);
        for name in &live {
            bridge_host().session_status(name).unwrap();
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

#[test]
fn supervisor_mcp_versions_stay_bound_to_the_live_session_cas_8125() {
    use crate::factory_binary_skew::{ServerVersion, Snapshot};
    use crate::store::init_cas_dir;
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = init_cas_dir(project.path()).unwrap();
    let mut supervisor = Agent::new_with_role("lead-id".into(), "lead".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("badge-session".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let session = SessionInfo {
        name: "badge-session".into(),
        metadata: factory_test_host().create_metadata("badge-session", std::process::id(), "lead", &[], None, project.path().to_str(), Some(4173)),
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
        model.cached_versions().insert(root.clone(), CachedVersions {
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
                    let mut versions = model.cached_versions();
                    let (snapshot, _) = versions.get_mut(&root).unwrap().snapshot.as_mut().unwrap();
                    snapshot.servers[0].version = Some(snapshot.installed.clone());
                    snapshot.servers[0].build = Some(build.into());
                    snapshot.servers[0].older = false;
                }
                let row = model.project(std::slice::from_ref(&session)).remove(0);
                assert_eq!(serde_json::to_value(row).unwrap()["mcp_reload_needed"], reload_needed);
            }
            std::fs::create_dir_all(root.join("mcp-fronts")).unwrap();
            std::fs::write(root.join("mcp-fronts").join(format!("{}.json", std::process::id())), "{}").unwrap();
            let row = model.project(std::slice::from_ref(&session)).remove(0);
            assert_ne!(row.mcp_version.as_deref(), Some("9.99.2"), "the cached pre-reload version must not outlive a new front");
            std::fs::remove_dir_all(root.join("mcp-fronts")).unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn launch_profiles_and_sessions_enforce_gateway_skip_local_probes_and_balance_frontier_cas_1d28() {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.remove("CAS_ROOT");
    env.remove(cas_mux::gateway::ROUTE_ENV);
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let probe_marker = home.join("local-probe-ran");
    for (cli, body) in [
        (
            "claude",
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.316 (Claude Code)'; exit 0; fi\ntouch {}\necho '{{\"loggedIn\":false}}'\n",
                probe_marker.display()
            ),
        ),
        (
            "codex",
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'codex 0.162.0'; exit 0; fi\ntouch {}\necho 'Not logged in'\nexit 1\n",
                probe_marker.display()
            ),
        ),
        ("agy", "#!/bin/sh\necho 'agy 1.5.26'\n".to_string()),
        ("grok", "#!/bin/sh\necho 'grok 1.0.112'\n".to_string()),
    ] {
        crate::test_paths::warm_stub(&bin.join(cli), &body);
    }
    env.set("CAS_TEST_HUB_PATH", &bin);

    let key = home.join(".cas/client.key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, "hub-client-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let admin_key = home.join(".cas/admin.key");
    std::fs::write(&admin_key, "hub-admin-key\n").unwrap();
    std::fs::set_permissions(&admin_key, std::fs::Permissions::from_mode(0o600)).unwrap();

    let now_rfc = chrono::Utc::now().to_rfc3339();
    let reset_ts = (chrono::Utc::now() + chrono::Duration::hours(24)).timestamp();
    let auth_files = serde_json::json!({
        "files": [
            {
                "provider": "claude",
                "email": "claude@example.com",
                "status": "active",
                "quota": {
                    "observed_at": now_rfc,
                    "signals": {
                        "Anthropic-Ratelimit-Unified-7d-Utilization": 0.92,
                        "Anthropic-Ratelimit-Unified-7d-Reset": reset_ts
                    }
                }
            },
            {
                "provider": "codex",
                "email": "codex@example.com",
                "status": "active",
                "quota": {
                    "observed_at": now_rfc,
                    "signals": {
                        "X-Codex-Primary-Window-Minutes": 10080,
                        "X-Codex-Primary-Used-Percent": 15.0,
                        "X-Codex-Primary-Reset-At": reset_ts
                    }
                }
            }
        ]
    })
    .to_string();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let auth_files_body = auth_files.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let text = String::from_utf8_lossy(&req);
            let body = if text.starts_with("GET /v1/models ") {
                r#"{"data":[{"id":"claude-opus-5-5"},{"id":"gpt-6.3-astra"},{"id":"gemini-4-neon-xhigh"},{"id":"grok-4.7"}]}"#
                    .to_string()
            } else if text.starts_with("GET /v0/management/auth-files ") {
                auth_files_body.clone()
            } else {
                r#"{"items":[]}"#.to_string()
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });

    let repo = home.join("Petrastella").join("fresh-gw-repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(
        crate::bounded_process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    crate::store::init_cas_dir(&repo).unwrap();
    let root = crate::hub::projects::configured_launch_roots()
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    std::fs::write(
        home.join(".cas/config.toml"),
        format!(
            "[factory.gateway]\nenabled = true\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\ndashboard = \"{endpoint}\"\ndashboard_key_file = \"{}\"\n",
            key.display(),
            admin_key.display()
        ),
    )
    .unwrap();

    let mut scopes = control_scopes();
    scopes.insert(Scope::SessionLaunch);
    let fixture = ops_fixture(scopes);
    let target = serde_json::json!({"kind": "browse", "root_id": root.id, "path": "fresh-gw-repo"});
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("target", &target.to_string())
        .finish();
    let (status, body) = fixture.call("GET", &format!("/v1/launch/profiles?{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!probe_marker.exists(), "gateway mode must skip local CLI OAuth probes");
    assert_eq!(body["claude"], serde_json::json!({"installed": true, "profiles": []}));
    assert_eq!(body["codex"], serde_json::json!({"installed": true, "profiles": []}));
    assert_eq!(body["agy"], serde_json::json!({"installed": true, "profiles": []}));
    assert_eq!(body["grok"], serde_json::json!({"installed": true, "profiles": []}));
    assert_eq!(body["gateway"]["preselected"], "gateway");
    assert_eq!(body["gateway"]["available"], true);
    assert_eq!(
        body["gateway"]["supervisor_clients"],
        serde_json::json!(["claude", "codex", "agy", "grok"])
    );
    assert_eq!(body["recommended_cli"], "codex");
    for (model, cli) in [("claude-nova-7", "claude"), ("gemini-9-nova", "agy")] {
        std::fs::write(repo.join(".cas/config.toml"), format!("[llm.supervisor]\nmodel = \"{model}\"\n")).unwrap();
        let (_, configured) = fixture.call("GET", &format!("/v1/launch/profiles?{query}"), None).await;
        assert_eq!(configured["recommended_cli"], cli, "the project's {model} beats the quota pick");
    }

    let (direct_status, direct_body) = fixture
        .call(
            "POST",
            "/v1/sessions",
            Some(serde_json::json!({
                "target": target,
                "supervisor_cli": "codex",
                "name": "gw-no-direct-bypass",
                "routing": "direct",
            })),
        )
        .await;
    assert_eq!(direct_status, StatusCode::UNPROCESSABLE_ENTITY, "{direct_body}");
    assert_eq!(direct_body["error"], "gateway_unavailable", "{direct_body}");

    let account = home.join(".opencode-work");
    let settings = account.join("config/opencode");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("opencode.json"), "{}").unwrap();
    let script = r#"#!/bin/sh
case "$*" in
  *--cassy-flag-check*) echo "  Unrecognized flag: --cassy-flag-check in command opencode" >&2; exit 1 ;;
  debug*)
    if [ "$OPENCODE_CONFIG_DIR" = "$HOME/.opencode-work/config/opencode" ]; then
      : > "$HOME/work-hit"
      if [ -f "$OPENCODE_CONFIG_DIR/disabled" ]; then
        echo '[{"info":{"providers":{"local":{"settings":{"baseURL":"ENDPOINT/v1"},"models":{"gpt-6.3-astra":{"disabled":true},"alias":{"disabled":true,"modelID":"grok-4.7"}}}}}}]'
      else
        echo '[{"info":{"providers":{"local":{"settings":{"baseURL":"ENDPOINT/v1"},"models":{"custom model":{"modelID":"gpt-6.3-astra"},"gpt-6.3-astra":{},"monkey-7b":{"modelID":"gpt-6.3-astra"},"tokenizer-v2":{"modelID":"gpt-6.3-astra"},"author-chat":{"modelID":"gpt-6.3-astra"},"disk-helper":{"modelID":"gpt-6.3-astra"},"unlisted-alias":{"modelID":"gpt-6.3-astra"},"cold-effort":{"modelID":"gpt-6.3-astra","variants":[{"id":"high","settings":{"baseURL":"http://127.0.0.1:1/v1"}}]}}}},"model":{"providerID":"local","model":"cold-effort","variant":"high"}}}]'
      fi
    else
      : > "$HOME/home-hit"
      exit 1
    fi ;;
  models*)
    echo 'local/stderr-hidden' >&2
    printf 'local/gpt-6.3-astra\nlocal/custom model\nlocal/monkey-7b\nlocal/tokenizer-v2\nlocal/author-chat\nlocal/disk-helper\nlocal/cold-effort\nwarning /raw-secret\nauth/hidden\nlocal/refresh_token:hidden\nlocal/x-api-key:hidden\nlocal/prefix-sk-hidden\nhttps://example.invalid/hidden\n' ;;
  auth*) echo '[]' ;;
  --version) echo '2.7.0' ;;
esac
"#;
    crate::test_paths::warm_stub(&bin.join("opencode"), &script.replace("ENDPOINT", &endpoint));
    let (status, catalog) = fixture.call("GET", &format!("/v1/launch/profiles?{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let profiles = &catalog["opencode"]["profiles"];
    assert_eq!(profiles[0]["name"], "main");
    assert_eq!(profiles[0]["error"], "cli_probe_failed");
    assert_eq!(profiles[1]["name"], "work");
    assert!(profiles[1].get("models").is_none() && profiles[1].get("error").is_none());
    assert!(!home.join("work-hit").exists());
    let home_hit = home.join("home-hit");
    std::fs::remove_file(&home_hit).unwrap();

    let url = format!("/v1/launch/profiles?{query}&opencode_profile=");
    let (status, body) = fixture.call("GET", &format!("{url}missing"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_profile");
    let (status, catalog) = fixture.call("GET", &format!("{url}work"), None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    let profiles = &catalog["opencode"]["profiles"];
    let models = profiles[1]["models"].as_array().unwrap();
    let model = "local/gpt-6.3-astra";
    for alias in [model, "local/monkey-7b", "local/tokenizer-v2", "local/author-chat", "local/disk-helper", "local/custom model"] {
        assert!(models.iter().any(|row| row["id"] == alias && row["checked"] == true
            && row["local"] == true && row["reason"].is_null()), "{alias}: {profiles}");
    }
    for private in ["raw-secret", "hidden"] {
        assert!(!catalog.to_string().contains(private), "{catalog}");
    }

    let refused = ["local/unlisted-alias", "local/cold-effort"];
    for id in refused {
        assert!(models.iter().any(|row| row["id"] == id && row["reason"].is_string()), "{id}: {profiles}");
        let (_, body) = fixture.call("POST", "/v1/sessions", Some(serde_json::json!({
            "target": target, "supervisor_cli": "opencode", "routing": "gateway", "profile": "work", "model": id,
        }))).await;
        assert_eq!(body["error"], "model_unavailable", "{id}: {body}");
    }

    std::fs::write(settings.join("disabled"), "").unwrap();
    for (profile, selection, code) in [
        (None, model, "invalid_profile"),
        (Some("missing"), model, "invalid_profile"),
        (Some("work"), "local/not-loaded", "model_unavailable"),
        (Some("work"), model, "model_unavailable"),
        (Some("work"), "local/grok-4.7", "model_unavailable"),
    ] {
        let (status, body) = fixture.call("POST", "/v1/sessions", Some(serde_json::json!({
            "target": target, "supervisor_cli": "opencode", "routing": "gateway",
            "workers": 1, "profile": profile, "model": selection,
        }))).await;
        assert!(status.is_client_error(), "{body}");
        assert_eq!(body["error"], code, "{body}");
        assert!(!body.to_string().contains("hidden"), "{body}");
    }

    std::fs::remove_file(settings.join("disabled")).unwrap();
    let launch = crate::hub::launch_env::resolve_for_launch(
        cas_mux::SupervisorCli::OpenCode, Some("work"), Some(&repo.join(".cas")), false,
    ).unwrap();
    let key = cas_pty::opencode::ACCOUNT_ROOT_ENV;
    assert!(launch.set.iter().any(|(k, v)| k == key && v == account.as_os_str()));
    env.set(key, &account);
    let settle = |model: &str| {
        let mut config = cas_pty::PtyConfig::opencode(
            "boss", "supervisor", repo.clone(), None, None, None, Some(model), None, None,
        );
        config.env.push(("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())));
        cas_pty::settle_opencode_launch(&mut config).map(|()| config)
    };
    for id in refused {
        assert!(settle(id).is_err(), "startup accepted {id}");
    }
    settle("local/monkey-7b").unwrap();
    let config = settle(model).unwrap();
    let (_, inline) = config.env.iter().rev().find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT").unwrap();
    let settled: serde_json::Value = serde_json::from_str(inline).unwrap();
    assert_eq!(settled["providers"]["local"]["models"]["custom model"]["disabled"], true);
    assert!(!home_hit.exists(), "the named launch probed the home provider");
}
