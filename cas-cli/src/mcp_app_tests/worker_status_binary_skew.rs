//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/tests/transcript_tests.rs` that need the `cas` application.

use crate::mcp::tools::service::agent_search_system::message::response_text;
use crate::mcp::{CasCore, CasService};

#[tokio::test]
async fn cas_3963_worker_status_flags_old_mcp_against_installed_binary() {
    use cas_store::{AgentStore, HistoryStore, SqliteHistoryStore};
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cas = bin.join("cas");
    std::fs::write(&cas, "#!/bin/sh\necho 'cas 9.99.2'\n").unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("PATH", &path), ("CAS_FACTORY_SESSION", "release-session"),
    ]);
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let daemon = Child(crate::bounded_process::Command::new("sleep").arg("30").spawn().unwrap());
    let (hash, _) = cas_factory_ops::host::host().build_identity();
    let mut epoch = crate::history::epochs::current_daemon_epoch(&chrono::Utc::now().to_rfc3339(), Some(hash));
    epoch.pid = Some(daemon.0.id().into());
    epoch.version = Some("9.99.1".into());
    SqliteHistoryStore::open(&root).unwrap().record_epoch(&epoch).unwrap();
    let mut worker = cas_types::Agent::new_with_role(
        "release-worker-id".into(), "release-worker".into(), cas_types::AgentRole::Worker,
    );
    worker.factory_session = Some("release-session".into());
    worker.pid = Some(std::process::id());
    crate::mcp::daemon::stamp_pid_fingerprint(&mut worker, std::process::id());
    crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
    assert_ne!(worker.pid, Some(daemon.0.id()));
    let banner = crate::factory_binary_skew::supervisor_banner(&root, Some("release-session")).unwrap();
    assert!(banner.contains("release-worker") && banner.contains("9.99.1 [STALE"), "{banner}");
    let core = CasCore::with_daemon(root, None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = serde_json::from_value(serde_json::json!({"action":"worker_status","summary":true})).unwrap();
    let output = response_text(service.factory_worker_status(request).await.unwrap());
    assert!(output.contains("Factory MCP versions (installed 9.99.2)"), "{output}");
    assert!(output.contains("release-worker (Worker") && output.contains("9.99.1 [STALE"), "{output}");
}
