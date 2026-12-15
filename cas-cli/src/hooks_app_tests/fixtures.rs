//! Application fixtures for hook tests that need the `cas` services.

use std::io;
use std::path::Path;

use chrono::Utc;

use crate::cli;
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory::{self, server_registry};

/// A `TestEnvGuard` with a private HOME and XDG directories. `CAS_ROOT`
/// stays unset, as under `TestEnvGuard::new()`, so project-root resolution
/// is the one these hook tests asserted in `cas-hooks`.
pub(crate) fn home_env() -> TestEnvGuard {
    let mut env = TestEnvGuard::temp_home();
    env.remove("CAS_ROOT");
    env
}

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

/// Register a running dev server owned by `session`.
pub(crate) fn register_orphan_server(
    root: &Path,
    id: &str,
    name: &str,
    pid: u32,
    port: u16,
    session: &str,
) -> io::Result<()> {
    let record = server_registry::RegisteredServer {
        id: id.to_string(),
        name: name.to_string(),
        command: "npm run dev".to_string(),
        cwd: root.to_path_buf(),
        pid,
        pgid: None,
        process_group_scope: None,
        pid_starttime: cas_runtime::process_liveness::read_pid_starttime(pid),
        expected_port: Some(port),
        owner_task: None,
        owner_worker: None,
        owner_agent_id: None,
        factory_session: Some(session.to_string()),
        shared: false,
        cgroup: None,
        log_path: None,
        docker: None,
        started_at: Utc::now(),
        state: server_registry::ServerState::Running,
        ended_at: None,
        ended_detail: None,
    };
    server_registry::write_record(root, &record)
}

/// Whether the server registry still holds `id`.
pub(crate) fn server_is_registered(root: &Path, id: &str) -> io::Result<bool> {
    server_registry::find(root, id).map(|record| record.is_some())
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
