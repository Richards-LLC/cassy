//! Application fixtures for hook tests that need the `cas` services.

use std::path::Path;

use crate::cli;
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory;
pub(crate) use cas_hooks::test_fixtures::app::home_env;

/// [`home_env`] with each variable set (`Some`) or removed (`None`).
pub(crate) fn home_env_with(vars: &[(&str, Option<&str>)]) -> TestEnvGuard {
    let mut env = home_env();
    for (key, value) in vars {
        match value {
            Some(value) => env.set(*key, *value),
            None => env.remove(*key),
        }
    }
    env
}

/// Run one `cas` command line in-process.
pub(crate) fn run_cli(args: &[&str]) -> anyhow::Result<()> {
    use clap::Parser;
    cli::run(cli::Cli::parse_from(args))
}

/// Set a project's write roots through the operator command.
pub(crate) fn set_project_write_roots(value: &str, root: &Path, cgroup: &str) -> anyhow::Result<()> {
    cli::config::operator_ops::set_project_write_roots(value, root, cgroup).map(|_| ())
}

/// Write a supervisor session's metadata file.
pub(crate) fn write_session_metadata(
    session: &str,
    pid: u32,
    epic: Option<&str>,
    project: Option<&str>,
) -> anyhow::Result<()> {
    let path = factory::metadata_path(session);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let metadata = factory::create_metadata(session, pid, "supervisor", &[], epic, project, None);
    std::fs::write(path, serde_json::to_vec(&metadata)?)?;
    Ok(())
}

/// Whether a session's metadata records a supervisor MCP call.
pub(crate) fn session_has_supervisor_mcp_call(session: &str) -> anyhow::Result<bool> {
    let data = std::fs::read_to_string(factory::metadata_path(session))?;
    let metadata: factory::SessionMetadata = serde_json::from_str(&data)?;
    Ok(metadata.last_supervisor_mcp_call_at.is_some())
}

/// Write a ready proxy snapshot for `config` with `catalog`.
#[cfg(feature = "mcp-proxy")]
pub(crate) fn write_proxy_snapshot_fixture(
    root: &Path,
    config: &cmcp_core::config::Config,
    catalog: std::collections::BTreeMap<String, Vec<String>>,
) -> anyhow::Result<()> {
    use crate::mcp;
    let generated_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as u64;
    let snapshot = mcp::ProxySnapshotCache {
        schema_version: 1,
        generation: "snapshot-test-1".to_string(),
        generated_at_ms,
        config_fingerprint: Some(mcp::proxy_config_fingerprint(config)),
        state: if config.servers.is_empty() {
            mcp::ProxySnapshotState::Empty
        } else {
            mcp::ProxySnapshotState::Ready
        },
        failure: None,
        catalog,
        health: cmcp_core::ProxyHealthSnapshot {
            session_id: "proxy-1".to_string(),
            generated_at_ms,
            healthy: 0,
            degraded: 0,
            servers: Vec::new(),
        },
    };
    std::fs::write(
        root.join("proxy_snapshot.json"),
        serde_json::to_vec(&snapshot)?,
    )?;
    Ok(())
}
