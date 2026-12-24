//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/spawn_spec_tests.rs` that need the `cas` application.

use crate::mcp::tools::service::factory_ops::account_preflight::preflight_codex_config_dir;
use crate::mcp::tools::service::factory_ops::spawn_specs::{
    build_lane_spawn_specs, build_spawn_specs_with_project_config, recommend_spawn_accounts,
    spawn_specs_summary,
};
#[cfg(unix)]
use crate::test_env_guard::TestEnvGuard;

/// Fill a mock hub listing with the registry's stock models.
#[cfg(unix)]
fn stock(listing: &str) -> String {
    listing.replace("STOCK_CLAUDE", cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude))
        .replace("STOCK_AGY", cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy))
        .replace("STOCK_CODEX", cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex))
}

#[cfg(unix)]
#[test]
fn concurrent_claude_spawn_observations_stay_consistent_gh_2590() {
    use crate::account_registry::{LoginState, collect_for};
    use crate::accounts::Provider;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let folder = home.join(".claude-fixture");
    let alias = home.join(".claude-zalias");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join(".claude.json"),
        r#"{"oauthAccount":{"accountUuid":"stable-account"}}"#).unwrap();
    symlink(&folder, &alias).unwrap();
    let binary = home.join("claude-fixture");
    std::fs::write(&binary, r#"#!/bin/sh
if /bin/mkdir "$CLAUDE_CONFIG_DIR/probed" 2>/dev/null; then
    echo '{"loggedIn":true}'
else
    echo '{"loggedIn":false}'
fi
"#).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set("CAS_TEST_CLAUDE_BIN", &binary);
    let now = chrono::Utc::now();
    let identity = crate::account_registry::account(Provider::Claude, &home, folder.clone()).identity;
    let write_usage = |used: f64, observed_at: chrono::DateTime<chrono::Utc>| {
        std::fs::write(folder.join(".cas-claude-usage.json"), serde_json::to_vec(&serde_json::json!({
            "identity": serde_json::to_string(&identity).unwrap(),
            "observed_at": observed_at,
            "windows": [{"name":"weekly", "used_percent":used,
                "reset_at":(now + chrono::Duration::days(1)).to_rfc3339(), "spend_dollars":null}]
        })).unwrap()).unwrap();
    };
    let observed_at = now - chrono::Duration::hours(3);
    write_usage(0.0, observed_at);
    let recommend = || {
        let mut specs = build_spawn_specs_with_project_config(1, Some("claude"), None, None, None, None, None).unwrap();
        let mut rows = Vec::new();
        let receipt = recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(), now,
            |provider| {
                rows = collect_for(provider, &home, false)?;
                Ok(rows.clone())
            });
        (rows, specs[0].config_dir.clone(), receipt)
    };
    let start = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let calls: Vec<_> = (0..2).map(|_| scope.spawn(|| { start.wait(); recommend() })).collect();
        calls.into_iter().map(|call| call.join().unwrap()).collect::<Vec<_>>()
    });
    let login_at = results[0].0[0].login_observed_at.unwrap();
    for (rows, selected, receipt) in &results {
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.login_state == LoginState::LoggedIn));
        assert!(rows.iter().all(|row| row.login_observed_at == Some(login_at)));
        assert_eq!(rows[1].flags.duplicate_of.as_ref(), Some(&folder));
        assert_eq!(selected.as_deref(), folder.to_str());
        let receipt = receipt.as_ref().unwrap();
        assert_eq!(receipt.matches(folder.to_str().unwrap()).count(), 1);
        assert!(!receipt.contains(alias.to_str().unwrap()));
        assert!(receipt.contains("source=claude_statusline"));
        assert!(receipt.contains(&format!("observed_at={}", observed_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))));
        assert!(receipt.contains("age=3h"));
    }
    write_usage(100.0, now);
    let (rows, selected, receipt) = recommend();
    assert!(selected.is_none());
    assert_eq!(rows[0].windows[0].used_percent, Some(100.0));
    assert_eq!(rows[0].usage_observed_at, Some(now));
    let receipt = receipt.unwrap_err();
    assert_eq!(receipt.matches(folder.to_str().unwrap()).count(), 1);
    assert!(!receipt.contains(alias.to_str().unwrap()));
    assert!(receipt.contains("age=0s"));

    std::fs::remove_file(folder.join(".cas-claude-usage.json")).unwrap();
    std::fs::write(folder.join(".credentials.json"), "{}").unwrap();
    let (rows, selected, receipt) = recommend();
    assert!(selected.is_none());
    assert_eq!(rows[0].login_state, LoginState::StaleLogin);
    assert!(rows[0].windows.is_empty());
    assert!(rows[0].usage_observed_at.is_none());
    assert!(rows[0].login_observed_at.unwrap() >= login_at);
    let receipt = receipt.unwrap();
    assert_eq!(receipt.matches(folder.to_str().unwrap()).count(), 1);
    assert!(!receipt.contains(alias.to_str().unwrap()));
    assert!(receipt.contains("state=stale_login"));
    assert!(receipt.contains("source=claude_auth_status"));
}

#[cfg(unix)]
#[test]
fn spawn_selection_ranks_on_the_home_gateway_when_it_is_on_cas_571f() {
    use crate::accounts::Provider;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let binary = home.join("claude-fixture");
    std::fs::write(&binary, "#!/bin/sh\necho '{\"loggedIn\":true}'\n").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set("CAS_TEST_CLAUDE_BIN", &binary);
    let now = chrono::Utc::now();
    let reset = now + chrono::Duration::days(2);
    let login = |name: &str, local_used: f64| {
        let folder = home.join(format!(".claude-{name}"));
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".claude.json"), serde_json::json!({"oauthAccount": {"emailAddress": format!("{name}@example.com"), "accountUuid": name}}).to_string()).unwrap();
        let identity = crate::account_registry::account(Provider::Claude, &home, folder.clone()).identity;
        std::fs::write(folder.join(".cas-claude-usage.json"), serde_json::json!({
            "identity": serde_json::to_string(&identity).unwrap(), "observed_at": now - chrono::Duration::hours(24),
            "windows": [{"name": "weekly", "used_percent": local_used, "reset_at": reset.to_rfc3339(), "spend_dollars": null}]
        }).to_string()).unwrap();
        folder
    };
    let (a, b) = (login("a", 5.0), login("b", 80.0));
    let gateway_at = now - chrono::Duration::minutes(3);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dashboard = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0u8; 2048]);
            let file = |email: &str, used: &str| serde_json::json!({"provider": "claude", "email": email, "quota": {"observed_at": gateway_at.to_rfc3339(), "signals": {
                "Anthropic-Ratelimit-Unified-7d-Utilization": used, "Anthropic-Ratelimit-Unified-7d-Reset": reset.timestamp().to_string()}}});
            let body = serde_json::json!({"files": [file("a@example.com", "0.8"), file("b@example.com", "0.05")]}).to_string();
            let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
        }
    });
    let key = home.join("admin.key");
    std::fs::write(&key, "admin-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gateway = |url: &str| std::fs::write(home.join(".cas/config.toml"),
        format!("[factory.gateway]\ndashboard = \"{url}\"\ndashboard_key_file = \"{}\"\n", key.display())).unwrap();
    let recommend = || {
        let mut specs = build_spawn_specs_with_project_config(1, Some("claude"), None, None, None, None, None).unwrap();
        let receipt = recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(), now,
            |provider| crate::account_registry::collect_for(provider, &home, false)).unwrap();
        (specs[0].config_dir.clone(), receipt)
    };

    let (selected, receipt) = recommend();
    assert_eq!(selected.as_deref(), a.to_str(), "{receipt}");
    assert!(receipt.contains("source=claude_statusline") && receipt.contains("age=24h"), "{receipt}");

    gateway(&dashboard);
    let (selected, receipt) = recommend();
    assert_eq!(selected.as_deref(), b.to_str(), "{receipt}");
    assert!(receipt.contains(&format!("usage source=gateway observed_at={} age=3m", gateway_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))), "{receipt}");
    assert!(!receipt.contains("claude_statusline"), "{receipt}");

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    gateway(&format!("http://{closed}"));
    let (selected, receipt) = recommend();
    assert!(selected.is_none(), "{receipt}");
    assert!(receipt.contains("usage source=gateway state=unreachable last_read="), "{receipt}");
    assert!(!receipt.contains("claude_statusline"), "{receipt}");
}

#[test]
fn recommended_spawn_accounts_preserve_explicit_and_override_inherited() {
    let now = "2026-10-27T12:00:00Z".parse().unwrap();
    let mut specs = Vec::new();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let base = build_spawn_specs_with_project_config(1, Some(cli.backend().name()), None, None, None, None, None).unwrap().remove(0);
        let mut explicit = base.clone(); explicit.config_dir = Some("/explicit/account".into());
        let mut requester = base.clone(); requester.requester_config_dir = Some("/requester/account".into());
        specs.extend([base, explicit, requester]);
    }
    recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(), now, |provider| {
        let mut idle = crate::account_selection::tests::row(provider, "chosen", 6, 59.0, 0.0);
        idle.windows.remove(0);
        Ok(vec![idle, crate::account_selection::tests::row(provider, "later", 48, 80.0, 0.0)])
    }).unwrap();
    for (offset, provider) in [(0, crate::accounts::Provider::Claude), (3, crate::accounts::Provider::Codex)] {
        assert_eq!(specs[offset].config_dir.as_deref(), Some(format!("/fixture/{}chosen", provider.prefix()).as_str()));
        assert_eq!(specs[offset + 1].config_dir.as_deref(), Some("/explicit/account"));
        assert_eq!(specs[offset + 2].requester_config_dir.as_deref(), Some("/requester/account"));
        assert_eq!(specs[offset + 2].config_dir, specs[offset].config_dir);
    }

    assert!(spawn_specs_summary(&specs, &[]).contains("account=/fixture/.codex-chosen"));
    // Recommendation-populated directories pass through the same final preflight.
    assert!(preflight_codex_config_dir(specs[3].config_dir.as_deref().unwrap()).unwrap_err().contains("auth.json"));
    specs[0].config_dir = None;
    specs[0].requester_config_dir = Some("/fallback/account".into());

    // Registry -> persisted disabled flag -> selection -> spawn. Capacity is
    // fixture data; discovery and the policy write use their real paths.
    let home = tempfile::tempdir().unwrap();
    for provider in crate::accounts::Provider::ALL {
        for name in ["soonest", "later"] {
            std::fs::create_dir(home.path().join(format!("{}{name}", provider.prefix()))).unwrap();
        }
        crate::account_lifecycle::set_disabled(home.path(),
            &home.path().join(format!("{}soonest", provider.prefix())), true).unwrap();
    }
    specs[0].config_dir = None;
    specs[3].config_dir = None;
    let receipt = recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(), now, |provider| {
        let mut rows = crate::account_registry::discover_with(provider, home.path(), false,
            |_, _| crate::account_registry::LoginState::LoggedIn)?;
        for row in &mut rows {
            row.windows = crate::account_selection::tests::row(provider, &row.name,
                if row.name == "soonest" { 6 } else { 48 }, 20.0, 10.0).windows;
        }
        let selection = crate::account_selection::recommend(&rows, provider, now, &Default::default());
        assert_eq!(selection.recommended.unwrap().account.name, "later");
        assert!(selection.excluded.iter().any(|(row, reason)| row.name == "soonest"
            && row.flags.disabled && reason == "disabled"));
        Ok(rows)
    }).unwrap();
    for (offset, provider) in [(0, crate::accounts::Provider::Claude), (3, crate::accounts::Provider::Codex)] {
        assert_eq!(specs[offset].config_dir.as_deref(),
            Some(home.path().join(format!("{}later", provider.prefix())).to_str().unwrap()));
        assert!(receipt.contains(&format!("{} recommended account=later", provider.name())));
    }
    assert_eq!(specs[0].requester_config_dir.as_deref(), Some("/fallback/account"));

    // Lane requests retain an inherited Codex account even when the
    // shared recommender would prefer a different subscription.
    let provider = crate::accounts::Provider::Codex;
    let mut lane_specs = build_lane_spawn_specs(2, "light", None, None,
        &cas_factory::CapabilitySnapshot::default()).unwrap().0;
    lane_specs[0].requester_config_dir = Some("/fixture/.codex-a-low".into());
    let receipt = recommend_spawn_accounts(&mut lane_specs, true, &Default::default(), &Default::default(), now, |p| {
        assert_eq!(p, provider);
        Ok(vec![crate::account_selection::tests::row(p, "a-low", 6, 84.0, 0.0),
            crate::account_selection::tests::row(p, "z-headroom", 6, 34.0, 0.0)])
    }).unwrap();
    assert!(lane_specs[0].config_dir.is_none(), "a lane must not override the requester's account");
    assert_eq!(lane_specs[0].requester_config_dir.as_deref(), Some("/fixture/.codex-a-low"));
    assert_eq!(lane_specs[1].config_dir.as_deref(), Some("/fixture/.codex-z-headroom"),
        "without a requester, use shared quota policy rather than path order");
    assert!(receipt.contains("codex recommended account=z-headroom") && receipt.contains("66% left"),
        "account substitution must name the recommended account and headroom: {receipt}");

    let full = crate::account_selection::tests::row(provider, "a-low", 6, 100.0, 0.0);
    let alternate = crate::account_selection::tests::row(provider, "z-headroom", 6, 34.0, 0.0);
    for (accounts, refused, chosen) in [
        (vec![], false, None),
        (vec![full.clone()], true, None),
        (vec![full, alternate], false, Some("/fixture/.codex-z-headroom")),
    ] {
        let mut lane_slot = lane_specs[0].clone();
        let result = recommend_spawn_accounts(std::slice::from_mut(&mut lane_slot), true,
            &Default::default(), &Default::default(), now, |_| Ok(accounts.clone()));
        assert_eq!(result.is_err(), refused);
        assert_eq!(lane_slot.config_dir.as_deref(), chosen);
        assert_eq!(lane_slot.requester_config_dir, lane_specs[0].requester_config_dir);
    }
}

/// cas-2940: when factory.gateway.enabled = true, worker spawns (Claude, Codex,
/// Agy via inferred gemini-*, and lanes) skip all 4 local OAuth preflight gates
/// (auth.json, .credentials.json/Keychain, models_cache.json, local login probes),
/// succeed with zero or stale local OAuth folders, fail closed when the hub is
/// unreachable, and preserve direct local checks when gateway is disabled.
#[cfg(unix)]
#[tokio::test]
async fn gateway_enabled_spawn_skips_local_oauth_and_fails_closed_cas_2940() {
    use cas_store::SpawnQueueStore;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // Both fake binaries affirm "logged out" if a local login probe ever runs.
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 99.0.0'; exit 0; fi\n\
         if [ \"$1\" = sandbox ]; then exit 0; fi\n\
         echo 'Not logged in'; exit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '{\"loggedIn\":false}'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let test_name = "mcp_app_tests::spawn_account_selection::gateway_enabled_spawn_skips_local_oauth_and_fails_closed_cas_2940";
    if std::env::var_os("GATEWAY_SPAWN_FIXTURE_CHILD").is_none() {
        let paths = std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", paths)
            .env("GATEWAY_SPAWN_FIXTURE_CHILD", "1")
            .env_remove(cas_mux::gateway::ROUTE_ENV)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), test_name);
        return;
    }

    env.set("CAS_TEST_CLAUDE_BIN", &claude);
    env.remove("CODEX_HOME");
    env.remove("CLAUDE_CONFIG_DIR");
    env.remove(cas_mux::gateway::ROUTE_ENV);

    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-m", "fixture"]);
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-gw-epic".into(), "Gateway spawn".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();

    let key = env.home().join("gateway.key");
    std::fs::write(&key, "fixture-gateway-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let body = stock(r#"{"data":[{"id":"claude-opus-5-5"},{"id":"claude-fable-5-2"},{"id":"gpt-6.2-sol"},{"id":"gpt-6.1-sol"},{"id":"STOCK_AGY"}]}"#);
        for mut stream in listener.incoming().flatten() {
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            let ok = String::from_utf8_lossy(&req[..n]).contains("Bearer fixture-gateway-key");
            let status = if ok { "200 OK" } else { "401 Unauthorized" };
            let _ = stream.write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        }
    });

    let write_gateway = |enabled: bool, url: &str| {
        std::fs::write(
            root.join("config.toml"),
            format!("[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\n", key.display()),
        )
        .unwrap();
    };
    write_gateway(true, &endpoint);

    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::tools::service::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::tools::service::CasService::new(core);
    let ctx = crate::mcp::fleet::FleetContext::operator("gw-fixture");
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();

    // A: Zero local ~/.claude* / ~/.codex* folders — all three harnesses + lanes succeed via gateway.
    for (label, req) in [
        ("claude-zero", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-claude","cli":"claude","model":"claude-opus-5-5"})),
        ("codex-zero", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-codex","cli":"codex","model":"gpt-6.1-sol"})),
        ("agy-gemini-inferred", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-agy","model":cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy)})),
        ("lane-light", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-light","lane":"light"})),
        ("lane-taste", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-taste","lane":"taste"})),
    ] {
        let before = queue.peek(32).unwrap().len();
        service
            .factory_spawn_workers_in_with_name_source(&ctx, serde_json::from_value(req).unwrap(), None, &mut || panic!("explicit"))
            .await
            .unwrap_or_else(|e| panic!("{label} must succeed with zero local OAuth folders: {e}"));
        let rows = queue.peek(32).unwrap();
        assert_eq!(rows.len(), before + 1, "{label}");
        let spec: cas_mux::WorkerSpec = serde_json::from_str(rows.last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
        if label == "agy-gemini-inferred" {
            assert_eq!(spec.cli, cas_mux::SupervisorCli::Agy);
            assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy)));
        }
    }

    // No daemon drains this queue, and a queued spawn holds a worker slot:
    // each group of independent scenarios starts with an empty queue.
    queue.clear().unwrap();

    // B: Neutral shared base dirs + stale local folders lacking auth.json / .credentials.json / fresh models_cache.json.
    let claude_base = env.home().join(".cas/claude-base");
    let codex_base = env.home().join(".cas/codex-base");
    let stale_claude = env.home().join(".claude-stale");
    let stale_codex = env.home().join(".codex-stale");
    for dir in [&claude_base, &codex_base, &stale_claude, &stale_codex] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        stale_codex.join("models_cache.json"),
        serde_json::json!({"fetched_at": chrono::Utc::now(), "client_version": "99.0.0", "models": [{"slug": "gpt-5.6-sol"}]}).to_string(),
    )
    .unwrap();
    for (label, req, expected_dir) in [
        ("claude-neutral-base", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-cbase","cli":"claude","model":"claude-opus-5-5"}), &claude_base),
        ("codex-neutral-base", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-xbase","cli":"codex","model":"gpt-6.1-sol"}), &codex_base),
        ("claude-stale-explicit", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-cstale","cli":"claude","model":"claude-opus-5-5","config_dir":stale_claude}), &stale_claude),
        ("codex-stale-explicit", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-xstale","cli":"codex","model":"gpt-6.1-sol","config_dir":stale_codex}), &stale_codex),
    ] {
        service
            .factory_spawn_workers_in_with_name_source(&ctx, serde_json::from_value(req).unwrap(), None, &mut || panic!("explicit"))
            .await
            .unwrap_or_else(|e| panic!("{label} must succeed via gateway without local credentials: {e}"));
        let rows = queue.peek(32).unwrap();
        let spec: cas_mux::WorkerSpec = serde_json::from_str(rows.last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
        assert_eq!(spec.config_dir.as_deref(), expected_dir.to_str(), "{label}");
    }

    // C: Unreachable gateway fails closed before queueing anything.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    write_gateway(true, &format!("http://{closed}"));
    let before = queue.peek(32).unwrap().len();
    for (label, req) in [
        ("down-claude", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-down-c","cli":"claude","model":"claude-opus-5-5"})),
        ("down-codex", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-down-x","cli":"codex","model":"gpt-6.1-sol"})),
        ("down-agy", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-down-a","model":cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy)})),
        ("down-lane", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"gw-down-l","lane":"light"})),
    ] {
        let err = service
            .factory_spawn_workers_in_with_name_source(&ctx, serde_json::from_value(req).unwrap(), None, &mut || panic!("explicit"))
            .await
            .expect_err(&format!("{label} must fail closed when gateway is unreachable"));
        assert!(!err.message.is_empty(), "{label}");
    }
    assert_eq!(queue.peek(32).unwrap().len(), before, "failed gateway spawns must queue nothing");

    // D: Negative control — gateway disabled restores direct local auth preflight.
    write_gateway(false, &endpoint);
    let direct_err = service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"direct-codex","cli":"codex","model":"gpt-6.1-sol","config_dir":stale_codex})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .expect_err("direct mode must still reject a Codex folder missing auth.json");
    assert!(direct_err.message.contains("auth.json"), "{}", direct_err.message);
}

/// cas-df20e: end-to-end quota-aware frontier balancing on a clean machine with
/// zero local ~/.claude-*/~/.codex-* folders, fusing local `agy usage` when the
/// hub omits Antigravity quota signals, respecting hub cooldowns, surfacing one
/// compact headroom line in `worker_status` and `<cas-state>`, and honoring
/// explicit `cli=` overrides (failing closed when gateway=on and unreachable).
#[cfg(unix)]
#[tokio::test]
async fn gateway_quota_aware_frontier_worker_balancing_visibility_and_explicit_override_cas_df20e() {
    use cas_store::SpawnQueueStore;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    let mut env = TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 99.0.0'; exit 0; fi\n\
         if [ \"$1\" = sandbox ]; then exit 0; fi\n\
         home_dir=\"${CODEX_HOME:-$HOME/.codex}\"\n\
         if [ -f \"$home_dir/auth.json\" ]; then echo 'Logged in using API key'; exit 0; fi\n\
         echo 'Not logged in'; exit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, r#"#!/bin/sh
printf '{"loggedIn":%s}\n' "${QB_LOCAL_CLAUDE:-false}"
"#).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Fake `agy usage --json` returning Gemini 20% used (80% left).
    let agy = bin.join("agy");
    std::fs::write(
        &agy,
        r#"#!/bin/sh
if [ "$1" = usage ]; then
  printf '%s\n' '{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini models","buckets":[{"window":"weekly","remaining_fraction":0.8,"reset_time":"2027-01-01T00:00:00Z"}]}]}}}'
  exit 0
fi
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    let test_name = "mcp_app_tests::spawn_account_selection::gateway_quota_aware_frontier_worker_balancing_visibility_and_explicit_override_cas_df20e";
    if std::env::var_os("GATEWAY_QUOTA_BALANCE_CHILD").is_none() {
        let paths = std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("PATH", paths)
            .env("GATEWAY_QUOTA_BALANCE_CHILD", "1")
            .env_remove(cas_mux::gateway::ROUTE_ENV)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), test_name);
        return;
    }

    env.set("CAS_TEST_CLAUDE_BIN", &claude);
    env.remove("CODEX_HOME");
    env.remove("CLAUDE_CONFIG_DIR");
    env.remove(cas_mux::gateway::ROUTE_ENV);

    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-m", "fixture"]);
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-qb-epic".into(), "Quota balancing".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();

    let key = env.home().join("gateway.key");
    std::fs::write(&key, "fixture-gateway-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Mock gateway /v1/models serving Claude, Codex, and Antigravity frontier models
    // (mutable so we can also verify bare unpinned fallback when gemini-4-neon is unserved).
    let gw_body = Arc::new(Mutex::new(
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"claude-fable-5-2"},{"id":"STOCK_CODEX"},{"id":"gpt-6.2-sol"},{"id":"STOCK_AGY"}]}"#),
    ));
    let gw_body_srv = gw_body.clone();
    let gw_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", gw_listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in gw_listener.incoming().flatten() {
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            let ok = String::from_utf8_lossy(&req[..n]).contains("Bearer fixture-gateway-key");
            let status = if ok { "200 OK" } else { "401 Unauthorized" };
            let body = gw_body_srv.lock().unwrap().clone();
            let _ = stream.write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        }
    });

    // Mock dashboard /v0/management/auth-files with mutable response body so we can
    // exercise both Agy-wins and Codex-wins (Claude exhausted + Agy in cooldown).
    let now = chrono::Utc::now();
    let reset = (now + chrono::Duration::hours(6)).timestamp();
    let observed = now.to_rfc3339();
    let cooldown = (now + chrono::Duration::minutes(20)).to_rfc3339();
    let dash_body = Arc::new(Mutex::new(
        serde_json::json!({"files": [
            {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
                "Anthropic-Ratelimit-Unified-7d-Utilization": "0.85", "Anthropic-Ratelimit-Unified-7d-Reset": reset
            }}},
            {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
                "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "60", "X-Codex-Primary-Reset-At": reset
            }}},
            {"provider": "antigravity", "email": "a@example.com", "disabled": false, "unavailable": false},
        ]})
        .to_string(),
    ));
    let dash_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dash_hits_srv = dash_hits.clone();
    let dash_body_srv = dash_body.clone();
    let dash_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dashboard = format!("http://{}", dash_listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in dash_listener.incoming().flatten() {
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            let line = String::from_utf8_lossy(&req[..n]).lines().next().unwrap_or_default().to_string();
            let body = if line.starts_with("GET /v0/management/auth-files ") {
                dash_hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                dash_body_srv.lock().unwrap().clone()
            } else {
                r#"{"items":[]}"#.to_string()
            };
            let _ = stream.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        }
    });

    std::fs::create_dir_all(env.home().join(".cas")).unwrap();
    std::fs::write(
        env.home().join(".cas/config.toml"),
        format!(
            "[factory.gateway]\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
            key.display()
        ),
    )
    .unwrap();
    let write_project_gw = |url: &str| {
        std::fs::write(
            root.join("config.toml"),
            format!("[factory.gateway]\nenabled = true\nendpoint = \"{url}\"\nkey_file = \"{}\"\n", key.display()),
        )
        .unwrap();
    };
    write_project_gw(&endpoint);

    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::tools::service::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::tools::service::CasService::new(core);
    let ctx = crate::mcp::fleet::FleetContext::operator("qb-fixture");
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();

    // 1. Zero local OAuth folders: Claude 15% left, Codex 40% left, Agy 80% left (fused) ->
    //    standard and bare spawns prefer healthy Opus while heavy picks Agy.
    for (name, req) in [
        ("qb-std-opus", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-std-opus","lane":"standard"})),
        ("qb-hvy-agy", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-hvy-agy","lane":"heavy"})),
        ("qb-bare-opus", serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-bare-opus"})),
    ] {
        service
            .factory_spawn_workers_in_with_name_source(&ctx, serde_json::from_value(req).unwrap(), None, &mut || panic!("explicit"))
            .await
            .unwrap_or_else(|e| panic!("{name} failed: {e}"));
        let rows = queue.peek(32).unwrap();
        let spec: cas_mux::WorkerSpec = serde_json::from_str(rows.last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
        if name == "qb-hvy-agy" {
            assert_eq!(spec.cli, cas_mux::SupervisorCli::Agy);
            assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy)));
        } else {
            assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude, "{name}");
            assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)), "{name}");
            assert_eq!(spec.effort, Some(cas_mux::Effort::Medium), "{name}");
        }
    }

    // 2. Visibility: worker_status (summary=true & default) and <cas-state> surface compact headroom line.
    let status_res = service
        .factory_worker_status(serde_json::from_value(serde_json::json!({"action":"worker_status","summary":true})).unwrap())
        .await
        .unwrap();
    let status_text = status_res
        .content
        .iter()
        .filter_map(|block| block.as_text())
        .map(|text| text.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        status_text.contains("Quota headroom: claude 15% left · codex 40% left · agy 80% left"),
        "{status_text}"
    );
    let snap = crate::state_snapshot::render(&root, "qb-fixture", "sup").unwrap();
    assert!(
        snap.text.contains("quota: claude 15% left · codex 40% left · agy 80% left"),
        "{}",
        snap.text
    );

    // 3. Explicit cli=claude override stays honored even when Agy has 80% headroom.
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-explicit-claude","cli":"claude"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);

    // No daemon drains this queue, and a queued spawn holds a worker slot:
    // each group of independent scenarios starts with an empty queue.
    queue.clear().unwrap();

    // 4. Claude exhausted (95%) + Agy in hub cooldown -> lane=standard shifts to Codex automatically.
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "45", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
    ]})
    .to_string();
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-std-codex","lane":"standard"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex)));

    // 4b. Bare unpinned spawn falls through to Codex when Claude is exhausted and hub lists active Agy
    //     (80% left via agy usage) whose /v1/models only serves gemini-2.5-pro
    //     (missing the stock Agy model).
    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"STOCK_CODEX"},{"id":"gemini-2.5-pro"}]}"#);
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "50", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "disabled": false, "unavailable": false},
    ]})
    .to_string();
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-bare-unserved-agy"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex)));

    // 4b-ii. When `factory.gateway.clients` excludes `agy` (even if the hub
    //        serves the stock Agy model), bare unpinned spawn falls through to Codex.
    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"STOCK_CODEX"},{"id":"STOCK_AGY"}]}"#);
    std::fs::write(
        root.join("config.toml"),
        format!(
            "[factory.gateway]\nenabled = true\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\nclients = [\"claude\", \"codex\"]\n",
            key.display()
        ),
    )
    .unwrap();
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-bare-clients-no-agy"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    write_project_gw(&endpoint);

    // 4c. Hub with ZERO Antigravity accounts (even though local `agy usage`
    //     returns 80% left) reports `agy unavailable` and bare spawn selects
    //     Codex; canonical Claude cooldown on the stock model also skips Claude.
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com",
         "cooldowns": [{"scope": "model", "model_key": cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude), "retry_at": cooldown}],
         "quota": {"observed_at": observed, "signals": {
             "Anthropic-Ratelimit-Unified-7d-Utilization": "0.20", "Anthropic-Ratelimit-Unified-7d-Reset": reset
         }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "50", "X-Codex-Primary-Reset-At": reset
        }}},
    ]})
    .to_string();
    // Refresh live quota via bare spawn, which also updates the 60s disk cache.
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-bare-no-agy-claude-cd"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    let status_no_agy = service
        .factory_worker_status(serde_json::from_value(serde_json::json!({"action":"worker_status","summary":true})).unwrap())
        .await
        .unwrap();
    let status_no_agy_text = status_no_agy
        .content
        .iter()
        .filter_map(|block| block.as_text())
        .map(|text| text.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        status_no_agy_text.contains("Quota headroom: claude 80% left · codex 50% left · agy unavailable"),
        "{status_no_agy_text}"
    );

    queue.clear().unwrap();

    // 4d. End-to-end lane=heavy model cooldown fallback:
    //     - claude-fable-5-2 cooled down -> intra-harness fallback to the stock model
    //     - when the stock model is also unlisted on /v1/models -> cross-harness fallback to Codex
    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"claude-fable-5-2"},{"id":"STOCK_CODEX"},{"id":"gpt-6.2-sol"},{"id":"STOCK_AGY"}]}"#);
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com",
         "cooldowns": [{"scope": "model", "model_key": "claude-fable-5-2", "retry_at": cooldown}],
         "quota": {"observed_at": observed, "signals": {
             "Anthropic-Ratelimit-Unified-7d-Utilization": "0.20", "Anthropic-Ratelimit-Unified-7d-Reset": reset
         }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "50", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
    ]})
    .to_string();
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-heavy-intra-claude","lane":"heavy"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(spec.effort, Some(cas_mux::Effort::Max));

    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"claude-sonnet-5-6"},{"id":"claude-fable-5-2"},{"id":"STOCK_CODEX"},{"id":"gpt-6.2-sol"},{"id":"STOCK_AGY"}]}"#);
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-heavy-cross-codex","lane":"heavy"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex)));

    // 4e. End-to-end lane=standard model cooldown fallback:
    //     - Opus unlisted and the stock model cooled down -> intra-harness fallback to gpt-6.2-sol
    //     - when Opus returns and gpt-6.2-sol is unlisted -> cross-harness fallback to Claude
    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CODEX"},{"id":"gpt-6.2-sol"},{"id":"STOCK_AGY"}]}"#);
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.70", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"},
         "cooldowns": [{"scope": "model", "model_key": cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex), "retry_at": cooldown}],
         "quota": {"observed_at": observed, "signals": {
             "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "30", "X-Codex-Primary-Reset-At": reset
         }}},
        {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
    ]})
    .to_string();
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-std-intra-codex","lane":"standard"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(spec.model.as_deref(), Some("gpt-6.2-sol"));

    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"STOCK_CODEX"},{"id":"STOCK_AGY"}]}"#);
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-std-cross-claude","lane":"standard"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    let spec: cas_mux::WorkerSpec = serde_json::from_str(queue.peek(32).unwrap().last().unwrap().worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(spec.effort, Some(cas_mux::Effort::Medium));

    // 5. Explicit cli= override fails closed when gateway=on and hub is unreachable.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    write_project_gw(&format!("http://{closed}"));
    let before = queue.peek(32).unwrap().len();
    let err = service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-down-claude","cli":"claude"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .expect_err("explicit cli= must fail closed when gateway=on and unreachable");
    assert!(!err.message.is_empty());
    assert_eq!(queue.peek(32).unwrap().len(), before);

    // 6 (cas-bd5e0): Build-routing `Host::worker_spec` resolves all 5 lanes on
    // a gateway-only host (zero local OAuth), balances frontier lanes by hub
    // quota, and fails closed when the gateway is unreachable.
    use crate::factory_build_routing::{BuildRoutingHooks, Recipe};
    let host = crate::ops::workflow_host::Host;
    let lane_recipe_req = |lane: &str| Recipe {
        cli: None,
        model: None,
        effort: None,
        lane: Some(lane.to_string()),
    };
    let down_err = host
        .worker_spec(&root, &lane_recipe_req("standard"))
        .expect_err("Host::worker_spec must fail closed when gateway is unreachable");
    assert!(!down_err.is_empty());

    write_project_gw(&endpoint);
    *gw_body.lock().unwrap() =
        stock(r#"{"data":[{"id":"STOCK_CLAUDE"},{"id":"claude-fable-5-2"},{"id":"STOCK_CODEX"},{"id":"gpt-6.2-sol"},{"id":"STOCK_AGY"}]}"#);
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.85", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "60", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "disabled": false, "unavailable": false},
    ]})
    .to_string();
    for (lane, expected_cli, expected_model) in [
        ("standard", cas_mux::SupervisorCli::Claude, cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)),
        ("heavy", cas_mux::SupervisorCli::Agy, cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Agy)),
        ("taste", cas_mux::SupervisorCli::Claude, "claude-fable-5-2"),
        ("light", cas_mux::SupervisorCli::Codex, "gpt-6.2-sol"),
        ("supervisor", cas_mux::SupervisorCli::Claude, cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)),
    ] {
        let json = host
            .worker_spec(&root, &lane_recipe_req(lane))
            .unwrap_or_else(|e| panic!("Host::worker_spec({lane}) failed: {e}"));
        let spec: cas_mux::WorkerSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec.cli, expected_cli, "Host::worker_spec({lane})");
        assert_eq!(spec.model.as_deref(), Some(expected_model), "Host::worker_spec({lane})");
    }

    // 7 (cas-bd5e0): Project-only `[factory.gateway] dashboard` (absent from
    // user ~/.cas/config.toml) works end-to-end through `provider_quota::read_for_root`.
    std::fs::write(env.home().join(".cas/config.toml"), "").unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!(
            "[factory.gateway]\nenabled = true\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
            key.display(),
            key.display(),
        ),
    )
    .unwrap();
    let proj_quota = crate::provider_quota::read_for_root(Some(&root), false);
    assert_eq!(
        proj_quota.status,
        crate::provider_quota::HubQuotaStatus::Ok,
        "project-only dashboard must return HubQuotaStatus::Ok"
    );

    // 8 (cas-bd5e0): Direct-mode negative controls — when `enabled = false`
    // (both globally and as a project override over user `enabled = true`) with
    // `dashboard` configured, bare `spawn_workers` MUST NOT apply hub
    // `provider_quota`: it stays on direct-mode Claude (never routing to
    // unprobed `agy` when hub Claude/Codex are 95% used, and never refusing
    // when all three hub providers are exhausted/cooled down), and verifier
    // gateway resolution returns `Ok(None)`.
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "95", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "disabled": false, "unavailable": false},
    ]})
    .to_string();

    queue.clear().unwrap();

    // 8a. Global enabled = false with user dashboard set (hub says Claude/Codex
    //     95% used, Agy 80% left): stays on Claude (never unprobed `agy`).
    env.set("QB_LOCAL_CLAUDE", "true");
    std::fs::write(
        env.home().join(".cas/config.toml"),
        format!(
            "[factory.gateway]\nenabled = false\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
            key.display()
        ),
    )
    .unwrap();
    std::fs::write(root.join("config.toml"), "").unwrap();
    let hits_before_global_off = dash_hits.load(std::sync::atomic::Ordering::SeqCst);
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-direct-global-off"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    assert!(
        dash_hits.load(std::sync::atomic::Ordering::SeqCst) - hits_before_global_off <= 1,
        "direct mode (global enabled=false) must not make a separate provider_quota hub read"
    );
    let spec: cas_mux::WorkerSpec = serde_json::from_str(
        queue.peek(64).unwrap().last().unwrap().worker_spec.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert!(cas_mux::gateway::resolve_for_verifier(&root).unwrap().is_none());

    // 8b. Project enabled = false overriding user enabled = true + dashboard set,
    //     with ALL THREE hub providers exhausted/cooled down: direct mode still
    //     succeeds on healthy local Claude instead of refusing on hub exhaustion.
    *dash_body.lock().unwrap() = serde_json::json!({"files": [
        {"provider": "claude", "email": "c@example.com", "quota": {"observed_at": observed, "signals": {
            "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95", "Anthropic-Ratelimit-Unified-7d-Reset": reset
        }}},
        {"provider": "codex", "email": "x@example.com", "id_token": {"plan_type": "pro"}, "quota": {"observed_at": observed, "signals": {
            "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "95", "X-Codex-Primary-Reset-At": reset
        }}},
        {"provider": "antigravity", "email": "a@example.com", "next_retry_after": cooldown},
    ]})
    .to_string();
    std::fs::write(
        env.home().join(".cas/config.toml"),
        format!(
            "[factory.gateway]\nenabled = true\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
            key.display(),
            key.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory.gateway]\nenabled = false\n",
    )
    .unwrap();
    let hits_before_proj_off = dash_hits.load(std::sync::atomic::Ordering::SeqCst);
    service
        .factory_spawn_workers_in_with_name_source(
            &ctx,
            serde_json::from_value(serde_json::json!({"action":"spawn_workers","count":1,"isolate":true,"worker_names":"qb-direct-project-off"})).unwrap(),
            None,
            &mut || panic!("explicit"),
        )
        .await
        .unwrap();
    assert!(
        dash_hits.load(std::sync::atomic::Ordering::SeqCst) - hits_before_proj_off <= 1,
        "direct mode (project enabled=false override) must not make a separate provider_quota hub read"
    );
    let spec: cas_mux::WorkerSpec = serde_json::from_str(
        queue.peek(64).unwrap().last().unwrap().worker_spec.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert!(cas_mux::gateway::resolve_for_verifier(&root).unwrap().is_none());
}
