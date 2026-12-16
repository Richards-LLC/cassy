//! MCP tests from `crates/cas-mcp-server/src/preflight_hooks/factory_preflight_tests.rs` that need the `cas` application.

#[cfg(feature = "mcp-proxy")]
#[test]
fn forged_cached_proxy_health_is_sanitized_before_preflight_json() {
    // cas-c220 (GH #89): the snapshot below is only readable while its
    // `config_fingerprint` still matches the merged USER + project proxy
    // config, and the user half resolves through XDG_CONFIG_HOME/HOME at
    // call time. Pin both for the whole body (fixture write through
    // `collect_proxy_facts`) so a concurrent test repointing HOME cannot
    // invalidate the fingerprint and empty out `optional_upstreams`.
    let config_root = tempfile::tempdir().unwrap();
    let config_home = config_root.path().join(".config");
    std::fs::create_dir_all(&config_home).unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("HOME", Some(config_root.path().to_str().unwrap())),
        ("XDG_CONFIG_HOME", Some(config_home.to_str().unwrap())),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let first_name = "https://user:token@example.invalid/private";
    let second_name = "/home/operator/.config/secret-token";
    let forged = cmcp_core::ProxyHealthSnapshot {
        session_id: "forged-cache".to_string(),
        generated_at_ms: 42,
        healthy: 0,
        degraded: 2,
        servers: vec![
            cmcp_core::UpstreamHealth {
                name: first_name.to_string(),
                transport: "Bearer cache-secret".to_string(),
                state: cmcp_core::UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("token=cache-secret\ncontrol".to_string()),
                last_error: Some("token=cache-secret\ncontrol".to_string()),
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            },
            cmcp_core::UpstreamHealth {
                name: second_name.to_string(),
                transport: "http".to_string(),
                state: cmcp_core::UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("timeout".to_string()),
                last_error: None,
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            },
        ],
    };
    let mut config = cmcp_core::config::Config::default();
    for name in [first_name, second_name] {
        config.add_server(
            name.to_string(),
            cmcp_core::config::ServerConfig::Http {
                url: "https://example.invalid/mcp".to_string(),
                auth: None,
                headers: std::collections::HashMap::new(),
                oauth: false,
            },
        );
    }
    config.save_to(&temp.path().join("proxy.toml")).unwrap();
    let merged =
        cmcp_core::config::Config::load_merged(Some(temp.path().join("proxy.toml").as_path()))
            .unwrap();
    let generated_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let snapshot = crate::mcp::ProxySnapshotCache {
        schema_version: 1,
        generation: "snapshot-forged-1".to_string(),
        generated_at_ms,
        config_fingerprint: Some(crate::mcp::proxy_config_fingerprint(&merged)),
        state: crate::mcp::ProxySnapshotState::Ready,
        failure: None,
        catalog: std::collections::BTreeMap::new(),
        health: cmcp_core::ProxyHealthSnapshot {
            generated_at_ms,
            ..forged
        },
    };
    std::fs::write(
        temp.path().join("proxy_snapshot.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();

    let report = crate::factory_preflight::test_support::report_with_cached_proxy(temp.path());
    let servers = &report.optional_upstreams.servers;
    assert_eq!(servers.len(), 2);
    assert_ne!(servers[0].name, servers[1].name);
    for server in servers {
        assert!(server.name.starts_with("upstream-"));
        assert_eq!(server.name.len(), "upstream-".len() + 32);
    }
    assert_eq!(servers[0].transport, "unknown");
    assert_eq!(servers[0].last_error_code.as_deref(), Some("unknown"));
    assert_eq!(
        servers[0].last_error.as_deref(),
        Some("token=[redacted] control")
    );
    assert_eq!(servers[1].transport, "http");
    assert_eq!(servers[1].last_error_code.as_deref(), Some("timeout"));

    let json = serde_json::to_string(&report).unwrap();
    for forbidden in [
        first_name,
        second_name,
        "Bearer cache-secret",
        "token=cache-secret",
    ] {
        assert!(!json.contains(forbidden), "{forbidden:?} leaked: {json}");
    }
}
