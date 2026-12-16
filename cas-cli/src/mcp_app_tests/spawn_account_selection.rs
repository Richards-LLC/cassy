//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/spawn_spec_tests.rs` that need the `cas` application.

use crate::mcp::tools::service::factory_ops::account_preflight::preflight_codex_config_dir;
use crate::mcp::tools::service::factory_ops::spawn_specs::{
    build_lane_spawn_specs, build_spawn_specs_with_project_config, recommend_spawn_accounts,
    spawn_specs_summary,
};
#[cfg(unix)]
use crate::test_env_guard::TestEnvGuard;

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
