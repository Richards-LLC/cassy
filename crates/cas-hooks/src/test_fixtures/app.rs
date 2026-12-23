//! Fixtures several hook tests share, here and in `cas`.

use std::io;
use std::path::Path;

use cas_sessions::server_registry;
use chrono::Utc;

pub use crate::handlers::pre_tool_test_helpers::{pretool_blocked, pretool_warned};
use crate::test_env_guard::TestEnvGuard;

/// A `TestEnvGuard` with a private HOME and XDG directories. `CAS_ROOT`
/// stays unset, as under `TestEnvGuard::new()`, so project-root resolution
/// is the one these hook tests asserted in `cas-hooks`.
pub fn home_env() -> TestEnvGuard {
    let mut env = TestEnvGuard::temp_home();
    env.remove("CAS_ROOT");
    env
}

/// Register a running dev server owned by `session`.
pub fn register_orphan_server(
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
pub fn server_is_registered(root: &Path, id: &str) -> io::Result<bool> {
    server_registry::find(root, id).map(|record| record.is_some())
}
