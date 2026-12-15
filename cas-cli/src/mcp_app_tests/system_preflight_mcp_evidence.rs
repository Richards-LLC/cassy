//! MCP tests from `crates/cas-mcp-server/src/tools/service/mod.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::tools::service::{CasService, SystemRequest};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;

#[tokio::test(flavor = "current_thread")]
async fn active_system_preflight_is_live_mcp_evidence_without_project_registration() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    crate::bounded_process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    crate::bounded_process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "git@example.invalid:org/preflight.git",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    std::fs::create_dir(dir.path().join(".cas")).unwrap();
    std::fs::write(
        dir.path().join(".cas/config.toml"),
        "[project]\ncanonical_id = \"mcp-preflight-test\"\n",
    )
    .unwrap();
    assert!(!dir.path().join(".mcp.json").exists());

    let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
    #[cfg(feature = "mcp-proxy")]
    let svc = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let svc = CasService::new(core);
    let req: SystemRequest = serde_json::from_value(serde_json::json!({
        "action": "preflight"
    }))
    .unwrap();
    let started = std::time::Instant::now();
    let result = svc.system(Parameters(req)).await.unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(7),
        "MCP preflight exceeded its advertised runtime bound: {:?}",
        started.elapsed()
    );
    let text = result
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let report: crate::factory_preflight::FactoryPreflightReport =
        serde_json::from_str(&text).unwrap();

    assert_eq!(report.schema_version, 2);
    assert!(report.runtime_elapsed_ms < report.runtime_bound_ms);
    assert!(report.cas_mcp.observed_via_mcp);
    assert!(!report.cas_mcp.configured);
    assert_eq!(
        report.cas_mcp.state,
        crate::factory_preflight::ComponentState::Ready
    );
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.code != "cas_mcp.registration_missing")
    );
    for forbidden in [
        dir.path().to_string_lossy().as_ref(),
        "git -C",
        "Bearer ",
        "token=",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} leaked: {text}");
    }
}
