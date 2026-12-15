use std::path::Path;
use std::time::Duration;

use crate::bounded_process::{Command, Deadline};
use crate::factory_preflight::{
    RepositoryFacts, RepositoryFailure, RepositoryProbe, classify_repository,
};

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

#[test]
fn repository_collection_keeps_host_home_separate_from_project_cas_root() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(project.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "fixture@example.invalid:/org/preflight-boundary.git",
    ]);
    std::fs::create_dir(project.path().join(".cas")).unwrap();

    let active =
        crate::mcp::tools::core::task::repo_context::resolve_path_context(project.path(), "main")
            .unwrap();
    let configured =
        crate::mcp::tools::core::task::repo_context::resolve_path_context(project.path(), "main")
            .unwrap();
    assert_eq!(
        active.repo_selector,
        "remote:example.invalid/org/preflight-boundary"
    );
    assert_eq!(active.repo_selector, configured.repo_selector);
    let resolved = crate::mcp::tools::core::task::repo_context::resolve_repo_context(
        &project.path().join(".cas"),
        &cas_types::WorkTarget {
            repo_selector: active.repo_selector.clone(),
            target_branch: "main".to_string(),
        },
    );
    assert!(resolved.is_ok(), "direct resolution failed: {resolved:?}");

    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let facts = probe.collect_repository_facts(project.path(), &project.path().join(".cas"));
    assert!(
        matches!(facts, Ok(RepositoryFacts { ref selector, ref target_branch })
            if selector == "remote:example.invalid/org/preflight-boundary" && target_branch == "main"),
        "unexpected repository facts: {facts:?}"
    );
}

#[test]
fn repository_preflight_honors_binding_without_disclosing_host_paths() {
    use cas_store::KnownRepoStore;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let home = dirs::home_dir().unwrap();
    let clone_a = home.join("clone-a");
    let clone_b = home.join("clone-b");
    let git = |repo: &Path, args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    for repo in [&clone_a, &clone_b] {
        std::fs::create_dir(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:org/preflight-shared.git",
            ],
        );
        std::fs::create_dir(repo.join(".cas")).unwrap();
        crate::store::known_repos::register_repo_strict(repo).unwrap();
    }
    let (selector, root_b, common_b) =
        crate::mcp::tools::core::task::repo_context::binding_identity_for_path(&clone_b).unwrap();
    crate::store::known_repos::open_host_known_repo_store()
        .unwrap()
        .bind(&selector, &root_b, &common_b)
        .unwrap();

    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let ready = probe.collect_repository_facts(&clone_b, &clone_b.join(".cas"));
    assert!(matches!(ready, Ok(RepositoryFacts { ref selector, .. })
        if selector == "remote:github.com/org/preflight-shared"));
    assert!(matches!(
        probe.collect_repository_facts(&clone_a, &clone_a.join(".cas")),
        Err(RepositoryFailure::Wrong)
    ));

    git(
        &clone_b,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:org/changed.git",
        ],
    );
    let stale = probe.collect_repository_facts(&clone_a, &clone_a.join(".cas"));
    assert!(matches!(stale, Err(RepositoryFailure::StaleBinding)));
    let mut findings = Vec::new();
    let report = classify_repository(stale, &mut findings);
    let serialized = serde_json::to_string(&(report, findings)).unwrap();
    assert!(serialized.contains("repository.binding_stale"));
    assert!(!serialized.contains(home.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_a.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_b.to_string_lossy().as_ref()));
}
