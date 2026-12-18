//! Account mutations through the paired-device router, on disposable profiles.
use super::*;
use serde_json::{Value, json};

async fn operation(kind: &str) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set_current_dir(&home);
    let folder = home.join(".claude-disposable");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"test@example.test"}}"#,
    )
    .unwrap();
    let base = home.join(".cas/claude-base");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("settings.json"), "{}").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(base.join("settings.json"), folder.join("settings.json")).unwrap();
    let mut request = json!({"operation":kind,"account":"claude:disposable","confirmation":"claude:disposable","new_name":"renamed"});
    // The same real operation is refused without the management grant.
    let read = ops_fixture([Scope::MachineRead].into());
    let (status, body) = read
        .call("POST", "/v1/accounts/operations", Some(request.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(folder.is_dir());
    let fixture = ops_fixture([Scope::MachineRead, Scope::FactoryManage].into());
    if kind == "remove" || kind == "disable" {
        request["confirmation"] = json!("wrong account");
        assert_eq!(
            fixture
                .call("POST", "/v1/accounts/operations", Some(request.clone()))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert!(folder.is_dir());
        request["confirmation"] = json!("claude:disposable");
    }
    if kind == "rename" {
        let hooks = HubRuntimeHooks {
            validate_profile: |_, _| Err("Reserved by host".into()),
            ..Default::default()
        };
        let restricted = ops_fixture_with_hooks([Scope::MachineRead, Scope::FactoryManage].into(), hooks);
        let (status, body) = restricted.call("POST", "/v1/accounts/operations", Some(request.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(folder.is_dir());
    }
    if kind == "enable" {
        crate::account_lifecycle::set_disabled(&home, &folder, true).unwrap();
    }
    let (status, body) = fixture
        .call("POST", "/v1/accounts/operations", Some(request))
        .await;
    if cfg!(target_os = "macos") && kind == "rename" {
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "Claude path-keyed login stays protected: {body}"
        );
        return;
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    match kind {
        "remove" => {
            assert!(!folder.exists());
            assert!(base.join("settings.json").is_file());
        }
        "rename" => {
            assert!(!folder.exists());
            assert!(home.join(".claude-renamed").is_dir());
        }
        "disable" => assert!(crate::account_lifecycle::disabled(&home, &folder)),
        "enable" => assert!(!crate::account_lifecycle::disabled(&home, &folder)),
        "set_default" => assert_eq!(
            super::super::launch_env::default_profile_name(cas_mux::SupervisorCli::Claude).unwrap(),
            "disposable"
        ),
        _ => unreachable!(),
    }
    let audit = fixture.audit(&format!("accounts:{kind}"));
    assert!(
        audit.iter().any(|row| row["outcome"] == "requested"),
        "{audit:?}"
    );
    assert_eq!(audit.last().unwrap()["outcome"], "allowed");
    let (status, listed) = read.call("GET", "/v1/accounts", None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "read-only pairing can list: {listed}"
    );
    let serialized = listed.to_string();
    assert!(
        !serialized.contains(home.to_str().unwrap()),
        "no filesystem paths cross the wire"
    );
    if kind == "remove" {
        assert!(!serialized.contains("test@example.test"));
        let (status, _) = fixture
            .call(
                "POST",
                "/v1/accounts/operations",
                Some(json!({"operation":"shell","account":"claude:disposable"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    if kind == "rename" {
        assert!(serialized.contains("claude:renamed"));
    }
    let _: Value = body;
}

#[tokio::test]
async fn remove_requires_management_and_confirmation_preserves_shared_base() {
    operation("remove").await;
}
#[tokio::test]
async fn disable_is_confirmed_and_audited() {
    operation("disable").await;
}
#[tokio::test]
async fn enable_restores_selection_and_audits() {
    operation("enable").await;
}
#[tokio::test]
async fn rename_moves_only_the_resolved_profile() {
    operation("rename").await;
}
#[tokio::test]
async fn set_default_persists_launch_selection() {
    operation("set_default").await;
}

#[tokio::test]
async fn account_usage_check_rereads_native_limits_without_switching_or_a_model_turn() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set_current_dir(&home);
    let fixture = ops_fixture([Scope::MachineRead].into());
    for provider in ["claude", "codex"] {
        let folder = home.join(format!(".{provider}-spare"));
        std::fs::create_dir_all(folder.join("sessions")).unwrap();
        let path = format!("/v1/accounts/usage?account={provider}%3Aspare");
        let (status, missing) = fixture.call("GET", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert!(missing["reason"].as_str().is_some_and(|reason| !reason.is_empty()));
        for used in [23, 48] {
            let now = chrono::Utc::now() - chrono::Duration::hours(if used == 48 { 1 } else { 0 });
            if provider == "claude" {
                std::fs::write(folder.join(".cas-claude-usage.json"), json!({"identity":null,"observed_at":now,"windows":[{"name":"5h","used_percent":used,"reset_at":"2050-11-03T20:00:00Z","spend_dollars":null},{"name":"weekly","used_percent":44,"reset_at":"2050-11-08T16:57:00Z","spend_dollars":null}]}).to_string()).unwrap();
            } else {
                std::fs::write(folder.join("sessions/rollout.jsonl"), json!({"timestamp":now,"rate_limits":{"primary":{"used_percent":used,"window_minutes":300,"resets_at":2551118400_i64},"secondary":{"used_percent":44,"window_minutes":10080,"resets_at":2551539420_i64}}}).to_string()).unwrap();
            }
            let (status, usage) = fixture.call("GET", &path, None).await;
            assert_eq!(status, StatusCode::OK, "{usage}");
            assert_eq!(usage["windows"][0]["used_percent"].as_f64(), Some(used as f64));
            if used == 48 { assert!(usage["reason"].as_str().unwrap().contains("stale")); }
            assert_eq!(usage["windows"].as_array().unwrap().len(), 2);
            assert!(usage["checked_at"].is_string() && usage["observed_at"].is_string());
            assert!(!usage.to_string().contains(home.to_str().unwrap()));
        }
    }
    let (status, _) = fixture.call("GET", "/v1/accounts/usage?account=claude%3A..%2Fsecret", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let denied = ops_fixture([Scope::SessionRead].into());
    let (status, refused) = denied.call("GET", "/v1/accounts/usage?account=claude%3Aspare", None).await;
    // Read routes use unauthorized_for: a missing scope is the bare 401.
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(refused.get("windows").is_none());
    assert!(!home.join(".cas/config.toml").exists(), "checking never changes the default account");
}

#[cfg(unix)]
#[tokio::test]
async fn gateway_accounts_routes_project_authoritative_hub_meters_and_direct_control() {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set_current_dir(&home);
    env.remove(cas_mux::gateway::ROUTE_ENV);

    let stale_dir = home.join(".claude-stale");
    std::fs::create_dir_all(&stale_dir).unwrap();
    std::fs::write(
        stale_dir.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"stale@example.test"}}"#,
    )
    .unwrap();
    std::fs::write(stale_dir.join(".credentials.json"), "{}").unwrap();

    let fake_claude = home.join("fake-claude");
    std::fs::write(&fake_claude, "#!/bin/sh\necho '{\"loggedIn\":false}'\n").unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set("CAS_TEST_CLAUDE_BIN", &fake_claude);

    let observed = chrono::Utc::now() - chrono::Duration::minutes(2);
    let reset = chrono::Utc::now() + chrono::Duration::hours(4);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hub_url = format!("http://{}", listener.local_addr().unwrap());
    let observed_rfc = observed.to_rfc3339();
    let reset_secs = reset.timestamp().to_string();
    let fresh_ms = observed.timestamp_millis();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read])
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
            let body = if line.starts_with("GET /v1/models ") {
                json!({"data": [{"id": "claude-opus-5-5"}, {"id": "gemini-4-neon"}]})
            } else if line.starts_with("GET /v0/management/auth-files ") {
                json!({"files": [
                    {"provider": "claude", "email": "hello@gabber.studio", "plan": "max", "quota": {"observed_at": observed_rfc, "signals": {
                        "Anthropic-Ratelimit-Unified-5h-Utilization": "0.17",
                        "Anthropic-Ratelimit-Unified-5h-Reset": reset_secs,
                        "Anthropic-Ratelimit-Unified-7d-Utilization": "0.83",
                        "Anthropic-Ratelimit-Unified-7d-Reset": reset_secs
                    }}},
                    {"provider": "codex", "email": "pippenz@gmail.com", "auth_index": "cx1", "id_token": {"plan_type": "pro"}},
                    {"provider": "antigravity", "email": "agy@example.test"},
                    {"provider": "xai", "label": "xai-main"}
                ]})
            } else if line.starts_with("GET /v0/management/codex-inspection/runs?limit=5 ") {
                json!({"items": [{"id": 9, "status": "completed", "finishedAtMs": fresh_ms}]})
            } else if line.starts_with("GET /v0/management/codex-inspection/runs/9 ") {
                json!({"run": {"id": 9, "status": "completed", "finishedAtMs": fresh_ms}, "results": [
                    {"authIndex": "cx1", "quotaWindows": [
                        {"limitWindowSeconds": 18000, "usedPercent": 12.0, "resetAtMs": reset.timestamp_millis()},
                        {"limitWindowSeconds": 604800, "usedPercent": 44.0, "resetAtMs": reset.timestamp_millis()}
                    ]}
                ]})
            } else {
                json!({})
            }
            .to_string();
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });

    let key = home.join("gateway.key");
    std::fs::write(&key, "hub-secret-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::create_dir_all(home.join(".cas")).unwrap();
    let write_cfg = |enabled: bool, url: &str| {
        std::fs::write(
            home.join(".cas/config.toml"),
            format!(
                "[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\ndashboard = \"{url}\"\ndashboard_key_file = \"{}\"\n",
                key.display(),
                key.display(),
            ),
        )
        .unwrap();
    };
    let hooks = HubRuntimeHooks {
        antigravity_usage: || crate::hub::UsageReading {
            observed_at: Some(chrono::Utc::now()),
            windows: vec![crate::account_registry::UsageWindow {
                name: "Gemini models 5h".into(),
                used_percent: Some(25.0),
                resets_at: Some(chrono::Utc::now() + chrono::Duration::hours(2)),
            }],
            rejected: false,
            note: None,
        },
        ..Default::default()
    };
    let fixture = ops_fixture_with_hooks([Scope::MachineRead].into(), hooks);

    write_cfg(true, &hub_url);
    let (status, gw) = fixture.call("GET", "/v1/accounts/gateway", None).await;
    assert_eq!(status, StatusCode::OK, "{gw}");
    assert_eq!(gw["enabled"], true);
    assert_eq!(gw["status"], "ready");
    assert_eq!(gw["inventory"], "ok");
    let rows = gw["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["provider"], "claude");
    assert_eq!(rows[0]["label"], "hel***@gabber.studio");
    assert_eq!(rows[0]["windows"].as_array().unwrap().len(), 2);
    assert_eq!(rows[1]["provider"], "codex");
    assert_eq!(rows[1]["windows"][0]["used_percent"], 12.0);
    assert_eq!(rows[2]["provider"], "antigravity");
    assert_eq!(rows[2]["usage_source"], "agy_usage");
    assert_eq!(rows[2]["windows"][0]["name"], "Gemini models 5h");
    assert_eq!(rows[3]["provider"], "xai");
    assert!(!gw.to_string().contains("hello@gabber.studio"));

    let (status, catalog) = fixture.call("GET", "/v1/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(catalog["gateway_enabled"], true);
    let local_stale = catalog["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == "claude:stale")
        .unwrap();
    assert_ne!(local_stale["login_state"], "stale_login");

    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    write_cfg(true, &format!("http://{closed}"));
    let (status, down) = fixture.call("GET", "/v1/accounts/gateway", None).await;
    assert_eq!(status, StatusCode::OK, "{down}");
    assert_eq!(down["enabled"], true);
    assert_eq!(down["status"], "unavailable");
    assert!(down["reason"].as_str().is_some_and(|r| !r.is_empty()));
    assert_eq!(down["inventory"], "unavailable");

    write_cfg(false, &hub_url);
    let (status, direct_gw) = fixture.call("GET", "/v1/accounts/gateway", None).await;
    assert_eq!(status, StatusCode::OK, "{direct_gw}");
    assert_eq!(direct_gw["enabled"], false);
    assert_eq!(direct_gw["status"], "off");
    let (status, direct_catalog) = fixture.call("GET", "/v1/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{direct_catalog}");
    assert_eq!(direct_catalog["gateway_enabled"], false);
    let local_stale = direct_catalog["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == "claude:stale")
        .unwrap();
    assert_eq!(local_stale["login_state"], "stale_login");
}
