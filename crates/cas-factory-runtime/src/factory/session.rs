//! Factory session management
//!
//! Handles daemon discovery for factory sessions. This module provides
//! functionality to find running factory daemons by checking PIDs and sockets.
//!
//! For unified session metadata (worker count, epic ID, etc.), use
//! `cas_factory::SessionSummary`.

use crate::factory::protocol::{AgentInfo, SessionMetadata};
use cas_delivery::factory_wire::session::same_session_birth;
pub use cas_delivery::factory_wire::session::{
    EndedSession, daemon_identity_is_live, supervisor_end_is_current,
};
pub use cas_delivery::factory_wire::session::{SessionEndOutcome, SessionInfo};
use cas_runtime::process_liveness;
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub mod socket_cleanup;

pub use crate::factory::sessions::session::*;

/// Log file path for daemon tracing
pub fn daemon_trace_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("daemon-trace.log")
}

/// Append one `daemon_lifecycle` record to the session's daemon.log and
/// daemon-trace.log (GH #1363).
///
/// The daemon's tracing goes to the project runtime log, so before this
/// record a session that spawned no worker left both files empty and read
/// as a launch that died. Every start, exit and forced exit writes one line
/// here, synchronously, so it survives an immediate process exit. The write
/// is best effort.
pub fn record_daemon_lifecycle(session_name: &str, stage: &str, detail: &str) {
    let record = serde_json::json!({
        "timestamp": Utc::now().to_rfc3339(),
        "event": "daemon_lifecycle",
        "factory_session": session_name,
        "pid": std::process::id(),
        "stage": stage,
        "detail": detail,
    });
    let line = format!("{record}\n");
    for path in [
        daemon_log_path(session_name),
        daemon_trace_log_path(session_name),
    ] {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = std::io::Write::write_all(&mut file, line.as_bytes());
        }
    }
}

/// Log file path for server stderr
pub fn server_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("server.log")
}

/// Log file path for server tracing
pub fn server_trace_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("server-trace.log")
}

/// Log file path for TUI tracing
pub fn tui_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("tui.log")
}

/// Log file path for panic backtraces
pub fn panic_log_path(session_name: &str) -> PathBuf {
    session_log_dir(session_name).join("panic.log")
}

/// Native pathname address capacity, including the terminating NUL.
/// Linux supplies 108 bytes and macOS 104; derive it from the target ABI.
fn unix_socket_capacity() -> usize {
    std::mem::size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path)
}

fn validate_socket_path(path: &Path, capacity: usize, label: &str) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= capacity || bytes.contains(&0) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!(
            "Factory startup refused: {label} Unix socket path is invalid.\nUse a shorter HOME or session name, then retry.\nPath: {} bytes; maximum: {} bytes (address capacity {capacity}).",
            bytes.len(), capacity.saturating_sub(1),
        )));
    }
    Ok(())
}

/// An inherited override must belong to the declared launch project. Git and
/// Cassy worktree aliases still resolve to their shared main-project store.
pub fn validate_factory_project(cwd: &Path) -> anyhow::Result<()> {
    let Some(selected) = cas_core::env_overlay::var("CAS_ROOT")
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
    else {
        return Ok(());
    };
    let own = crate::store::find_cas_root_ignoring_env(cwd)
        .ok()
        .and_then(|path| path.canonicalize().ok());
    if !selected.canonicalize().ok().is_some_and(|root| Some(root) == own) {
        anyhow::bail!("Factory startup refused: CAS_ROOT selects another project.\nRetry after running: unset CAS_ROOT\nThe --cwd project must own its store before agents can start.");
    }
    Ok(())
}

/// Read-only admission shared by CLI, fork-first and legacy startup paths.
/// Run before logging, directory creation, process spawn or registration.
pub fn validate_daemon_start(session: &str, cwd: &Path) -> anyhow::Result<()> {
    let capacity = unix_socket_capacity();
    validate_socket_path(&gui_socket_path(session), capacity, "GUI")?;
    validate_socket_path(&socket_path(session), capacity, "TUI")?;
    validate_factory_project(cwd)
}

/// Get the socket path for a session
pub fn socket_path(session_name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join(format!("factory-{session_name}.sock"))
}

/// Get the GUI socket path for a session (used by desktop GUI clients)
pub fn gui_socket_path(session_name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cas")
        .join(format!("factory-{session_name}.gui.sock"))
}

#[cfg(unix)]
pub(super) fn bind_factory_socket(
    path: &Path,
) -> std::io::Result<std::os::unix::net::UnixListener> {
    validate_socket_path(path, unix_socket_capacity(), "Factory")?;
    let base = sessions_dir();
    if path.parent() != base.parent()
        || !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("factory-") && name.ends_with(".sock"))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid factory socket path",
        ));
    }
    socket_cleanup::bind(path, &base)
}

/// Create initial session metadata
pub fn create_metadata(
    session_name: &str,
    daemon_pid: u32,
    supervisor_name: &str,
    worker_names: &[String],
    epic_id: Option<&str>,
    project_dir: Option<&str>,
    ws_port: Option<u16>,
) -> SessionMetadata {
    use chrono::Local;

    let log_dir = session_log_dir(session_name);
    let _ = fs::create_dir_all(&log_dir);
    // cas-60dd: an in-place daemon restart keeps deliberate worker holds for
    // the same factory session. Intersect with the workers being restored so
    // a stale name can never leak into a different worker roster. Clean
    // shutdown removes the metadata file, which clears the entire set.
    let known_workers: std::collections::HashSet<&str> =
        worker_names.iter().map(String::as_str).collect();
    let previous_metadata = fs::read_to_string(metadata_path(session_name))
        .ok()
        .and_then(|json| serde_json::from_str::<SessionMetadata>(&json).ok());
    let mut held_workers = previous_metadata
        .as_ref()
        .map(|metadata| {
            metadata
                .held_workers
                .clone()
                .into_iter()
                .filter(|name| known_workers.contains(name.as_str()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let delivery_mode = previous_metadata
        .as_ref()
        .map(|metadata| metadata.delivery_mode)
        .unwrap_or_default();
    let last_supervisor_mcp_call_at = previous_metadata
        .as_ref()
        .and_then(|metadata| metadata.last_supervisor_mcp_call_at);
    let supervisor_stall = previous_metadata
        .as_ref()
        .map(|metadata| metadata.supervisor_stall.clone())
        .unwrap_or_default();
    held_workers.sort();
    held_workers.dedup();

    SessionMetadata {
        worker_host: previous_metadata.as_ref().and_then(|metadata| metadata.worker_host.clone()),
        name: session_name.to_string(),
        created_at: Local::now().to_rfc3339(),
        daemon_pid,
        daemon_build_hash: Some(build_hash().to_string()),
        supervisor_launch: Some(crate::factory_binary_skew::BuildIdentity::compiled()),
        daemon_pid_starttime: process_liveness::read_pid_starttime(daemon_pid),
        socket_path: socket_path(session_name).to_string_lossy().to_string(),
        ws_port,
        log_dir: Some(log_dir.to_string_lossy().to_string()),
        daemon_log_path: Some(daemon_log_path(session_name).to_string_lossy().to_string()),
        daemon_trace_log_path: Some(
            daemon_trace_log_path(session_name)
                .to_string_lossy()
                .to_string(),
        ),
        server_log_path: Some(server_log_path(session_name).to_string_lossy().to_string()),
        server_trace_log_path: Some(
            server_trace_log_path(session_name)
                .to_string_lossy()
                .to_string(),
        ),
        tui_log_path: Some(tui_log_path(session_name).to_string_lossy().to_string()),
        panic_log_path: Some(panic_log_path(session_name).to_string_lossy().to_string()),
        supervisor: AgentInfo {
            name: supervisor_name.to_string(),
            pid: None,
            worktree_path: None,
        },
        workers: worker_names
            .iter()
            .map(|name| AgentInfo {
                name: name.clone(),
                pid: None,
                worktree_path: None,
            })
            .collect(),
        epic_id: epic_id.map(|s| s.to_string()),
        pinned_epic_id: None,
        delivery_mode,
        held_workers,
        last_supervisor_mcp_call_at,
        supervisor_stall,
        project_dir: project_dir.map(|s| s.to_string()),
        cas_root: None,
        team_name: None,
    }
}

#[cfg(all(any(test, feature = "test-support"), any(target_os = "linux", target_os = "macos")))]
pub mod session_fixtures {
    use super::*;

    pub fn stale_socket(path: &Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    }

    #[cfg(target_os = "linux")]
    pub fn recorded_session(name: &str, pid: u32) -> SessionManager {
        let manager = SessionManager::new();
        manager
            .save_metadata(&create_metadata(
                name,
                pid,
                "supervisor",
                &[],
                None,
                None,
                None,
            ))
            .unwrap();
        manager
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::session_fixtures::*;
    use crate::factory::session::*;

    // app-test #[test]
    pub fn stale_removal_retains_end_evidence() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        let old = create_metadata("crashed", i32::MAX as u32, "supervisor", &[], None, None, None);
        manager.save_metadata(&old).unwrap();
        assert_eq!(manager.cleanup_stale().unwrap(), 1);
        let ended = manager.ended_sessions().unwrap();
        assert_eq!(ended.len(), 1, "metadata cleanup must not erase positive stop evidence");
        assert_eq!(ended[0].metadata.created_at, old.created_at);
        assert!(!ended[0].ended.at.is_empty());

        let mut replacement = old.clone();
        replacement.daemon_pid = std::process::id();
        replacement.created_at = Utc::now().to_rfc3339();
        manager.save_metadata(&replacement).unwrap();
        assert!(!manager.remove_metadata_if_current(&old).unwrap());
        assert_eq!(manager.find_session(Some("crashed")).unwrap().unwrap().metadata.daemon_pid, replacement.daemon_pid);
        assert_eq!(manager.ended_sessions().unwrap()[0].metadata.daemon_pid, old.daemon_pid);
        let rich = SessionEndOutcome {
            at: Utc::now().to_rfc3339(), reason: "prompt_input_exit".into(),
            workers_stopped: vec!["worker".into()], orphans: Vec::new(), unverified: Vec::new(),
            worker_states: Vec::new(),
        };
        manager.record_ended(&replacement.name, rich.clone()).unwrap();
        assert!(manager.remove_metadata_if_current(&replacement).unwrap());
        assert_eq!(manager.ended_sessions().unwrap()[0].ended, rich);

    }

    // app-test #[test]
    pub fn session_names_reread_only_on_change_and_retry_a_torn_record() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        let mut seen = None;
        let names = |seen: &mut _| manager.names_if_changed(seen).unwrap().map(|mut names| { names.sort(); names });
        // Only a directory older than the filesystem clock's tick is trusted.
        let settle = || fs::File::open(&manager.sessions_dir).unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(10)).unwrap();
        manager.save_metadata(&create_metadata("alpha", 1, "supervisor", &[], None, None, None)).unwrap();
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned()]));
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned()]), "a just-changed directory is reread");
        settle();
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned()]));
        assert_eq!(names(&mut seen), None, "a settled, unchanged directory is not reread");
        let torn = manager.sessions_dir.join("beta.json");
        fs::write(&torn, "{").unwrap();
        settle();
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned()]));
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned()]), "a torn record is read again");
        let beta = create_metadata("beta", 1, "supervisor", &[], None, None, None);
        fs::write(&torn, serde_json::to_string(&beta).unwrap()).unwrap();
        assert_eq!(names(&mut seen), Some(vec!["alpha".to_owned(), "beta".to_owned()]));
        assert_eq!(names(&mut seen), None);
    }

    // app-test #[test]
    pub fn end_receipts_reread_only_when_the_ended_directory_changes() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        let ended = manager.sessions_dir.join("ended");
        let settle = || fs::File::open(&ended).unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(10)).unwrap();
        let outcome = |reason: &str| SessionEndOutcome {
            at: "2026-12-01T12:00:00Z".into(), reason: reason.into(), workers_stopped: vec![],
            worker_states: vec![], orphans: vec![], unverified: vec![],
        };
        let reasons = || manager.ended_sessions().unwrap().into_iter().map(|receipt| receipt.ended.reason).collect::<Vec<_>>();
        manager.save_metadata(&create_metadata("alpha", 1, "supervisor", &[], None, None, None)).unwrap();
        manager.record_ended("alpha", outcome("first")).unwrap();
        settle();
        assert_eq!(reasons(), ["first"]);
        let receipt = ended.join("alpha.json");
        let edited = fs::read_to_string(&receipt).unwrap().replace("\"first\"", "\"edited\"");
        fs::write(&receipt, &edited).unwrap();
        assert_eq!(reasons(), ["first"], "an unchanged directory is not reread");
        fs::write(ended.join("torn.json"), "{").unwrap();
        settle();
        assert_eq!(reasons(), ["edited"]);
        fs::write(&receipt, edited.replace("\"edited\"", "\"again\"")).unwrap();
        assert_eq!(reasons(), ["again"], "a torn receipt leaves nothing cached");
    }

    // app-test #[test]
    pub fn failed_end_receipt_keeps_stale_metadata_for_retry() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        manager.save_metadata(&create_metadata("crashed", i32::MAX as u32, "supervisor", &[], None, None, None)).unwrap();
        let blocked = manager.sessions_dir.join("ended");
        fs::write(&blocked, "not a directory").unwrap();
        assert_eq!(manager.cleanup_stale().unwrap(), 0);
        assert!(manager.find_session(Some("crashed")).unwrap().is_some());
        fs::remove_file(blocked).unwrap();
        assert_eq!(manager.cleanup_stale().unwrap(), 1);
        assert_eq!(manager.ended_sessions().unwrap().len(), 1);
    }

    /// cas-fcb0: `cas kill` reaps a SIGKILLed daemon's workers from the store
    /// it recorded. FactoryDaemon::new, the path hub, bridge and Commander
    /// launches take, saved metadata without one, so a CAS_ROOT daemon's
    /// workers were never found. Daemon start paths save through
    /// `save_daemon_metadata`, which always records the store.
    // app-test #[test]
    pub fn daemon_metadata_names_the_daemons_store() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let store = tempfile::tempdir().unwrap();
        let manager = SessionManager::new();
        manager
            .save_daemon_metadata(
                create_metadata("rooted", std::process::id(), "supervisor", &[], None, Some("/project"), None),
                store.path(),
            )
            .unwrap();
        let saved = manager.find_session(Some("rooted")).unwrap().unwrap().metadata;
        assert_eq!(saved.cas_root.as_deref(), store.path().to_str());
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn dead_cleanup_removes_both_sockets_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = recorded_session("dead", i32::MAX as u32);
        stale_socket(&socket_path("dead"));
        stale_socket(&gui_socket_path("dead"));
        assert_eq!(manager.cleanup_stale().unwrap(), 1);
        assert!(!metadata_path("dead").exists());
        assert!(!socket_path("dead").exists());
        assert!(!gui_socket_path("dead").exists());
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn orphan_cleanup_preserves_live_listener_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let live =
            std::os::unix::net::UnixListener::bind(socket_path("unregistered-live")).unwrap();
        stale_socket(&socket_path("unregistered-dead"));
        stale_socket(&gui_socket_path("unregistered-dead"));
        manager.cleanup_stale().unwrap();
        assert!(socket_path("unregistered-live").exists());
        assert!(!socket_path("unregistered-dead").exists());
        assert!(!gui_socket_path("unregistered-dead").exists());
        drop(live);
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn dead_record_cannot_unlink_live_listener_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = recorded_session("replaced", i32::MAX as u32);
        let main = std::os::unix::net::UnixListener::bind(socket_path("replaced")).unwrap();
        let gui = std::os::unix::net::UnixListener::bind(gui_socket_path("replaced")).unwrap();
        manager.cleanup_stale().unwrap();
        assert!(socket_path("replaced").exists());
        assert!(gui_socket_path("replaced").exists());
        drop((main, gui));
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn live_pid_preserves_even_unheld_sockets_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = recorded_session("alive", std::process::id());
        stale_socket(&socket_path("alive"));
        stale_socket(&gui_socket_path("alive"));
        assert_eq!(manager.cleanup_stale().unwrap(), 0);
        assert!(metadata_path("alive").exists());
        assert!(socket_path("alive").exists());
        assert!(gui_socket_path("alive").exists());
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn cleanup_refuses_symlinks_regular_files_and_bad_receipts_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("socket");
        stale_socket(&target);
        std::os::unix::fs::symlink(&target, socket_path("symlink")).unwrap();
        fs::write(socket_path("regular"), "operator file").unwrap();
        stale_socket(&socket_path("uncertain"));
        fs::write(metadata_path("uncertain"), "incomplete receipt").unwrap();
        manager.cleanup_stale().unwrap();
        assert!(target.exists());
        assert!(socket_path("symlink").is_symlink());
        assert_eq!(
            fs::read_to_string(socket_path("regular")).unwrap(),
            "operator file"
        );
        assert!(socket_path("uncertain").exists());
        assert!(manager.remove_metadata("../escape").is_err());
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn readonly_discovery_retains_stale_sockets_cas_c636() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = recorded_session("inspect", i32::MAX as u32);
        stale_socket(&socket_path("inspect"));
        assert!(!manager.list_sessions_read_only().unwrap()[0].is_running);
        assert!(socket_path("inspect").exists());
        assert!(metadata_path("inspect").exists());
        manager.list_sessions().unwrap();
        assert!(!socket_path("inspect").exists());
        assert!(metadata_path("inspect").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    // app-test #[test]
    pub fn bind_and_cleanup_preserve_held_sockets_with_spaces_cas_c636() {
        #[cfg(target_os = "macos")]
        use socket_cleanup::macos::tests::with_empty_inventory;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::ffi::OsStrExt;

        // Darwin's sockaddr_un path is only 104 bytes; keep the disposable
        // HOME short while still exercising spaces in the bound pathname.
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let spaced_home = home.path().join("home with spaces");
        fs::create_dir(&spaced_home).unwrap();
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "HOME",
            spaced_home.to_str().unwrap(),
        )]);
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let path = socket_path("lease");
        stale_socket(&path);
        // Unrelated Darwin socket churn can invalidate every pair of reads.
        // A conflicting pair must retain even this known-closed fixture.
        #[cfg(target_os = "macos")]
        assert_eq!(
            with_empty_inventory(1, 2, || bind_factory_socket(&path))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AddrInUse
        );
        let inventory = cas_factory_ops::host::host().capture_runtime_inventory(false);
        #[cfg(target_os = "macos")]
        let live = with_empty_inventory(2, 2, || bind_factory_socket(&path)).unwrap();
        #[cfg(target_os = "linux")]
        let live = bind_factory_socket(&path).unwrap();
        assert!(
            inventory.validate().is_err(),
            "socket binding invalidates inventory"
        );
        assert_eq!(
            bind_factory_socket(&path).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        let datagram = std::os::unix::net::UnixDatagram::bind(gui_socket_path("lease")).unwrap();
        let nonlistener_path = socket_path("bound");
        // A bound stream socket need not listen. A refused connect must never
        // be mistaken for proof that its filesystem entry has no holder.
        // SAFETY: AF_UNIX and SOCK_STREAM are valid socket arguments; the
        // return value is checked before it is used as a file descriptor.
        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        assert!(raw >= 0, "{}", std::io::Error::last_os_error());
        // SAFETY: socket returned a fresh descriptor that is owned only here;
        // this transfers it exactly once into OwnedFd.
        let nonlistener = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: an all-zero sockaddr_un is a valid base for assigning its
        // family, optional Darwin length, and NUL-terminated pathname below.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as _;
        let bytes = nonlistener_path.as_os_str().as_bytes();
        assert!(bytes.len() < address.sun_path.len());
        for (to, from) in address.sun_path.iter_mut().zip(bytes) {
            *to = *from as _;
        }
        let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        #[cfg(target_os = "macos")]
        {
            address.sun_len = length as _;
        }
        assert_eq!(
            // SAFETY: nonlistener owns a live descriptor; address is initialized
            // and length stays within sockaddr_un because bytes fit sun_path.
            unsafe {
                libc::bind(
                    nonlistener.as_raw_fd(),
                    (&address as *const libc::sockaddr_un).cast(),
                    length as _,
                )
            },
            0,
            "{}",
            std::io::Error::last_os_error()
        );
        assert!(std::os::unix::net::UnixStream::connect(&nonlistener_path).is_err());
        manager.cleanup_stale().unwrap();
        assert!(path.exists());
        assert!(gui_socket_path("lease").exists());
        assert!(nonlistener_path.exists());
        drop((live, datagram, nonlistener));
        #[cfg(target_os = "macos")]
        with_empty_inventory(3, 3, || manager.cleanup_stale()).unwrap();
        #[cfg(target_os = "linux")]
        manager.cleanup_stale().unwrap();
        assert!(!path.exists());
        assert!(!gui_socket_path("lease").exists());
        assert!(!nonlistener_path.exists());
    }

    // app-test #[test]
    pub fn create_metadata_preserves_only_same_session_roster_holds_cas_60dd() {
        let home = tempfile::tempdir().unwrap();
        let _guard = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "HOME",
            home.path().to_str().unwrap(),
        )]);
        let session = "restartable-factory";
        let held = "lively-crow";
        let first = create_metadata(
            session,
            1,
            "supervisor",
            &[held.to_string()],
            None,
            None,
            None,
        );
        let mut first = first;
        first.held_workers.push(held.to_string());
        let path = metadata_path(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&first).unwrap()).unwrap();

        let restarted = create_metadata(
            session,
            2,
            "supervisor",
            &[held.to_string()],
            None,
            None,
            None,
        );
        assert_eq!(restarted.held_workers, vec![held.to_string()]);

        let different_roster = create_metadata(
            session,
            3,
            "supervisor",
            &["new-crow".to_string()],
            None,
            None,
            None,
        );
        assert!(
            different_roster.held_workers.is_empty(),
            "a stale friendly name must not leak into a different worker roster"
        );

        SessionManager::new().remove_metadata(session).unwrap();
        assert!(
            !path.exists(),
            "clean session shutdown removes the metadata file and every persisted hold"
        );
    }

    // app-test #[test]
    pub fn test_session_paths() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let name = "test-session";
        let sock = socket_path(name);
        let meta = metadata_path(name);

        assert!(sock.to_string_lossy().contains("factory-test-session.sock"));
        assert!(meta.to_string_lossy().contains("test-session.json"));
    }

    // app-test #[test]
    pub fn test_create_metadata() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let meta = create_metadata(
            "test-session",
            12345,
            "supervisor",
            &["worker-1".to_string(), "worker-2".to_string()],
            Some("epic-123"),
            Some("/home/user/my-project"),
            Some(8080),
        );

        assert_eq!(meta.name, "test-session");
        assert_eq!(meta.daemon_pid, 12345);
        assert_eq!(meta.supervisor.name, "supervisor");
        assert_eq!(meta.workers.len(), 2);
        assert_eq!(meta.epic_id, Some("epic-123".to_string()));
        assert_eq!(meta.pinned_epic_id, None);
        assert_eq!(meta.project_dir, Some("/home/user/my-project".to_string()));
        assert_eq!(meta.ws_port, Some(8080));
    }

    // app-test #[test]
    pub fn worker_count_uses_live_factory_registry_workers() {
        use crate::store::{AgentStore, SqliteAgentStore, init_cas_dir};
        use cas_types::{AgentRole, AgentStatus, AgentType};

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let cas_root = init_cas_dir(project.path()).unwrap();
        // `worker_names` resolves with RootOverride::Honor, so CAS_ROOT decides
        // which registry it reads. The guard now pins that at a hermetic empty
        // root (cas-4ccc); point it at the project this test just created,
        // which is what the assertion has always meant.
        env.set("CAS_ROOT", &cas_root);
        let session_name = "factory-registry-count";
        let metadata = create_metadata(
            session_name,
            std::process::id(),
            "supervisor",
            &[],
            None,
            Some(project.path().to_str().unwrap()),
            None,
        );
        let session = SessionInfo {
            name: session_name.to_string(),
            metadata,
            is_running: true,
            socket_exists: false,
        };
        let agents = SqliteAgentStore::open(&cas_root).unwrap();
        agents.init().unwrap();

        for index in 0..5 {
            let mut worker = cas_types::Agent::new(
                format!("registry-worker-{index}"),
                format!("worker-{index}"),
            );
            worker.agent_type = AgentType::Worker;
            worker.role = AgentRole::Worker;
            worker.factory_session = Some(session_name.to_string());
            agents.register(&worker).unwrap();
        }

        assert_eq!(
            session.worker_count(),
            5,
            "live registry workers must replace an empty metadata roster"
        );
        assert_eq!(session.to_session_summary().worker_count, 5);

        let mut shutdown = agents.get("registry-worker-0").unwrap();
        shutdown.status = AgentStatus::Shutdown;
        agents.update(&shutdown).unwrap();
        assert_eq!(session.worker_count(), 4, "shutdown workers are not live");

        let mut stale = agents.get("registry-worker-1").unwrap();
        stale.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(31);
        agents.update(&stale).unwrap();
        assert_eq!(
            session.worker_count(),
            3,
            "workers with stale heartbeats are not live"
        );

        // A quiet but live harness must not disappear and return on catalog
        // polls as its MCP heartbeat crosses the thirty-second boundary.
        stale.pid = Some(std::process::id());
        for seconds in (31..=91).step_by(5) {
            stale.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(seconds);
            agents.update(&stale).unwrap();
            assert_eq!(session.worker_count(), 4, "live harness vanished at {seconds}s");
            assert!(session.project_worker_names().contains(&stale.name));
        }

        let fallback_metadata = create_metadata(
            "factory-registry-unavailable",
            std::process::id(),
            "supervisor",
            &[
                "metadata-worker-a".to_string(),
                "metadata-worker-b".to_string(),
            ],
            None,
            None,
            None,
        );
        let fallback = SessionInfo {
            name: "factory-registry-unavailable".to_string(),
            metadata: fallback_metadata,
            is_running: true,
            socket_exists: false,
        };
        assert_eq!(
            fallback.worker_count(),
            2,
            "metadata is retained when the registry cannot be reached"
        );

        drop(env);
    }

    /// cas-cef2: a session's pinned provisioner is removed with its metadata.
    // app-test #[test]
    pub fn removing_session_metadata_removes_its_pinned_provisioner_cas_cef2() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let session = "pinned-session-cef2";
        let pin = provisioner_pin_path(session);
        std::fs::create_dir_all(pin.parent().unwrap()).unwrap();
        std::fs::write(&pin, "daemon build").unwrap();
        manager.save_metadata(&create_metadata(session, i32::MAX as u32, "supervisor", &[], None, None, None)).unwrap();
        manager.remove_metadata(session).unwrap();
        assert!(!pin.parent().unwrap().exists());
        assert!(!metadata_path(session).exists());
        // A session that never pinned is removed without error.
        manager.remove_metadata("unpinned-session-cef2").unwrap();
    }
}
