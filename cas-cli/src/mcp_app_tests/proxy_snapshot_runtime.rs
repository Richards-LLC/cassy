//! MCP tests from `crates/cas-mcp-server/src/server/runtime.rs` that need the `cas` application.

// `crate::mcp::server` is this crate's own test module, so name the server
// crate's runtime directly.
#[cfg(feature = "mcp-proxy")]
use cas_mcp_server::server::runtime;
#[cfg(feature = "mcp-proxy")]
use crate::test_env_guard::TestEnvGuard;
#[cfg(feature = "mcp-proxy")]
use tempfile::TempDir;

#[cfg(feature = "mcp-proxy")]
#[tokio::test]
async fn local_only_checks_configured_image_route_and_reports_public_id() {
    use crate::mcp::{CasCore, CasService};
    use cas_mcp::ExecuteRequest;
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = TestEnvGuard::temp_home();
    env.remove("CAS_TEST_MISSING_IMAGE_KEY");
    let dir = TempDir::new().unwrap();
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    core.register_agent("image-caller".into(), "image caller".into(), None).unwrap();

    let raw = "private/image";
    let public = cas_types::public_upstream_id(raw);
    // The route exists in config even while its HTTP transport is offline.
    let config = cmcp_core::config::ServerConfig::Http {
        url: "https://outside.invalid/mcp".into(),
        auth: Some("env:CAS_TEST_MISSING_IMAGE_KEY".into()),
        headers: Default::default(),
        oauth: false,
    };
    let engine = cmcp_core::ProxyEngine::from_configs([(raw.into(), config)].into()).await.unwrap();
    let service = CasService::new(core, Some(std::sync::Arc::new(engine)));

    for (servers, refusal) in [("[]", "image_mcp_servers"), ("['private/image']", "image_hosts")] {
        std::fs::write(dir.path().join("config.toml"), format!(
            "[llm]\nlocal_only = true\n[llm.local]\nimage_mcp_servers = {servers}\n"
        )).unwrap();
        for server in [raw, public.as_str()] {
            let code = serde_json::json!({"server": server, "tool": "generate"}).to_string();
            let error = service.mcp_execute(Parameters(ExecuteRequest { code, max_length: None }))
                .await.unwrap_err();
            assert!(error.message.contains(refusal), "{error}");
            assert!(error.message.contains(&format!("{public}.generate")), "{error}");
            assert!(!error.message.contains(raw), "{error}");
        }
    }
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn worker_proxy_strips_denied_literal_stdio_env_before_connect_and_reload_gh_1047() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\nsupervisor_only_env = ['DENIED_LITERAL_FIXTURE_TOKEN']\n",
    ).unwrap();
    std::fs::write(root.join("proxy.toml"), r#"
allowlist = ["allowed-fixture.*"]
[servers.allowed-fixture]
transport = "stdio"
command = "never-executed-fixture"
env = { DENIED_LITERAL_FIXTURE_TOKEN = "synthetic-denied", ALLOWED_LITERAL_FIXTURE = "synthetic-allowed" }
"#).unwrap();
    env.remove("DENIED_LITERAL_FIXTURE_TOKEN");
    env.set("CAS_AGENT_ROLE", "worker");
    for _ in 0..2 {
        let worker = runtime::load_proxy_config_for_process(&root).unwrap();
        let cmcp_core::config::ServerConfig::Stdio { env, .. } =
            &worker.servers["allowed-fixture"] else { panic!("stdio fixture retained") };
        assert!(!env.contains_key("DENIED_LITERAL_FIXTURE_TOKEN"));
        assert_eq!(env.get("ALLOWED_LITERAL_FIXTURE").map(String::as_str), Some("synthetic-allowed"));
    }
    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = runtime::load_proxy_config_for_process(&root).unwrap();
    let cmcp_core::config::ServerConfig::Stdio { env, .. } =
        &supervisor.servers["allowed-fixture"] else { panic!("stdio fixture retained") };
    assert_eq!(env.get("DENIED_LITERAL_FIXTURE_TOKEN").map(String::as_str), Some("synthetic-denied"));
    assert_eq!(env.get("ALLOWED_LITERAL_FIXTURE").map(String::as_str), Some("synthetic-allowed"));
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn worker_proxy_filters_boot_and_reload_config_preserving_supervisor_gh_1047() {
    // A runner may inherit an XDG directory with unrelated machine upstreams.
    let inherited = tempfile::tempdir().unwrap();
    let user_proxy = inherited.path().join("code-mode-mcp/config.toml");
    std::fs::create_dir_all(user_proxy.parent().unwrap()).unwrap();
    std::fs::write(
        &user_proxy,
        "[servers.review]\ntransport = 'http'\n\
             url = 'https://review.invalid/mcp'\n\
             auth = 'env:CAS_7401_MISSING_REVIEW_KEY'\n",
    )
    .unwrap();
    let _ambient =
        crate::test_env_guard::AmbientEnvRestore::set("XDG_CONFIG_HOME", inherited.path());
    // The shared guard redirects XDG and scrubs provider credentials;
    // keep the poisoned ambient config above to prove that boundary.
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nsupervisor_only_mcp = [\"vercel\", \"neon\"]\nsupervisor_only_env = [\"VERCEL_TOKEN\", \"NEON_API_KEY\"]\n").unwrap();
    std::fs::write(root.join("proxy.toml"), r#"
allowlist = ["vercel.*", "neon.*", "context7.*"]
[servers.vercel]
transport = "http"
url = "https://vercel.invalid/mcp"
[servers.neon]
transport = "http"
url = "https://neon.invalid/mcp"
[servers.context7]
transport = "http"
url = "https://context7.invalid/mcp"
"#).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    for _ in 0..2 {
        let worker = runtime::load_proxy_config_for_process(&root).unwrap();
        assert_eq!(worker.servers.keys().cloned().collect::<Vec<_>>(), ["context7"]);
        assert!(worker.allowlist.iter().all(|route| route.server == "context7"));
    }
    let snapshot = root.join(runtime::PROXY_SNAPSHOT_CACHE);
    std::fs::write(&snapshot, "supervisor-health-sentinel").unwrap();
    runtime::write_empty_proxy_snapshot_cache(&root).unwrap();
    assert_eq!(std::fs::read_to_string(snapshot).unwrap(), "supervisor-health-sentinel");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = runtime::load_proxy_config_for_process(&root).unwrap();
    assert!(supervisor.servers.contains_key("vercel") && supervisor.servers.contains_key("neon"));
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    core.register_agent("registered-supervisor".into(), "supervisor-fixture".into(), None).unwrap();
    let agents = core.open_agent_store().unwrap();
    let mut agent = agents.get("registered-supervisor").unwrap();
    agent.role = crate::types::AgentRole::Supervisor;
    agents.update(&agent).unwrap();
    env.set("CAS_SESSION_ID", "registered-supervisor");
    env.set("CAS_AGENT_ROLE", "worker");
    assert!(runtime::load_proxy_config_for_process(&root).unwrap().servers.contains_key("vercel"),
        "durable supervisor registration wins over a stale launch stamp");
    agent.role = crate::types::AgentRole::Worker;
    agents.update(&agent).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    assert!(!runtime::load_proxy_config_for_process(&root).unwrap().servers.contains_key("vercel"),
        "registered workers cannot acquire supervisor upstreams through an environment stamp");
}

#[cfg(feature = "mcp-proxy")]
#[tokio::test(flavor = "current_thread")]
async fn empty_proxy_state_clears_stale_catalog_and_writes_health() {
    let tmp = TempDir::new().unwrap();
    let cas_root = tmp.path();
    let home = tmp.path().join("home");
    let config_home = home.join(".config");
    std::fs::create_dir_all(&config_home).unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("HOME", Some(home.to_str().unwrap())),
        ("XDG_CONFIG_HOME", Some(config_home.to_str().unwrap())),
    ]);
    std::fs::write(cas_root.join("proxy_catalog.json"), r#"{"stale":["tool"]}"#).unwrap();
    std::fs::write(
        cas_root.join("proxy_health.json"),
        r#"{"session_id":"proxy-1","generated_at_ms":1,"healthy":1,"degraded":0,"servers":[{"name":"stale","transport":"http","state":"healthy","attempts":1,"consecutive_failures":0,"tool_count":1,"last_error_code":null,"last_attempt_at_ms":1,"next_retry_at_ms":null}]}"#,
    )
    .unwrap();

    runtime::write_empty_proxy_snapshot_cache(cas_root).unwrap();

    let catalog: serde_json::Value =
        serde_json::from_slice(&runtime::read_proxy_catalog_cache(cas_root).unwrap()).unwrap();
    assert_eq!(catalog, serde_json::json!({}));

    let health: serde_json::Value =
        serde_json::from_slice(&runtime::read_proxy_health_cache(cas_root).unwrap()).unwrap();
    assert_eq!(health["healthy"], 0);
    assert_eq!(health["degraded"], 0);
    assert!(
        health["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(health["servers"], serde_json::json!([]));
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn failed_manifest_commit_never_exposes_mixed_compatibility_members() {
    let tmp = TempDir::new().unwrap();
    let cas_root = tmp.path();
    let home = tmp.path().join("home");
    let config_home = home.join(".config");
    std::fs::create_dir_all(&config_home).unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("HOME", Some(home.to_str().unwrap())),
        ("XDG_CONFIG_HOME", Some(config_home.to_str().unwrap())),
    ]);
    let config = cmcp_core::config::Config::default();
    runtime::publish_non_live_proxy_snapshot(
        cas_root,
        Some(&config),
        runtime::ProxySnapshotState::Empty,
        None,
    )
    .unwrap();
    let old = runtime::read_proxy_snapshot_cache(cas_root).unwrap();
    let mut replacement = old.clone();
    replacement.generated_at_ms += 1;
    replacement.generation = runtime::next_proxy_generation(replacement.generated_at_ms);
    replacement.health.generated_at_ms = replacement.generated_at_ms;
    replacement.health.session_id = "proxy-replacement".to_string();
    let bytes = serde_json::to_vec_pretty(&replacement).unwrap();

    let error = runtime::with_proxy_cache_lock(cas_root, true, || {
        // Simulate the historical first member changing before the
        // authoritative manifest commit is interrupted.
        std::fs::write(cas_root.join("proxy_catalog.json"), br#"{"new":["tool"]}"#)?;
        runtime::atomic_write_proxy_cache_file_with(
            cas_root,
            runtime::PROXY_SNAPSHOT_CACHE,
            &bytes,
            |_| Err(std::io::Error::other("injected before manifest commit")),
        )
    })
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);

    let observed = runtime::read_proxy_snapshot_cache(cas_root).unwrap();
    assert_eq!(observed.generation, old.generation);
    assert_eq!(observed.health.session_id, old.health.session_id);
    runtime::publish_proxy_snapshot(cas_root, &replacement).unwrap();
    let recovered = runtime::read_proxy_snapshot_cache(cas_root).unwrap();
    assert_eq!(recovered.generation, replacement.generation);
    assert_eq!(recovered.generated_at_ms, replacement.generated_at_ms);
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn expired_or_future_manifest_is_fail_honest_when_configuration_is_unchanged() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let config_home = home.join(".config");
    std::fs::create_dir_all(&config_home).unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("HOME", Some(home.to_str().unwrap())),
        ("XDG_CONFIG_HOME", Some(config_home.to_str().unwrap())),
    ]);
    let mut config = cmcp_core::config::Config::default();
    config.add_server(
        "optional".to_string(),
        cmcp_core::config::ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: None,
            headers: std::collections::HashMap::new(),
            oauth: false,
        },
    );
    config.save_to(&tmp.path().join("proxy.toml")).unwrap();
    runtime::publish_non_live_proxy_snapshot(
        tmp.path(),
        Some(&config),
        runtime::ProxySnapshotState::Ready,
        None,
    )
    .unwrap();
    let mut snapshot = runtime::read_proxy_snapshot_cache(tmp.path()).unwrap();
    snapshot.generated_at_ms = runtime::now_millis()
        .unwrap()
        .saturating_sub(runtime::PROXY_SNAPSHOT_MAX_AGE_MS + 1);
    snapshot.health.generated_at_ms = snapshot.generated_at_ms;
    std::fs::write(
        tmp.path().join(runtime::PROXY_SNAPSHOT_CACHE),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    assert_eq!(
        runtime::read_proxy_snapshot_cache(tmp.path())
            .unwrap_err()
            .kind,
        runtime::ProxySnapshotReadErrorKind::ConfigMismatch
    );

    // Stay a full minute beyond the accepted 30s skew so serialization,
    // filesystem I/O, and scheduler delay cannot cross the boundary.
    snapshot.generated_at_ms = runtime::now_millis().unwrap().saturating_add(90_000);
    snapshot.health.generated_at_ms = snapshot.generated_at_ms;
    std::fs::write(
        tmp.path().join(runtime::PROXY_SNAPSHOT_CACHE),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    assert_eq!(
        runtime::read_proxy_snapshot_cache(tmp.path())
            .unwrap_err()
            .kind,
        runtime::ProxySnapshotReadErrorKind::Invalid
    );
}
