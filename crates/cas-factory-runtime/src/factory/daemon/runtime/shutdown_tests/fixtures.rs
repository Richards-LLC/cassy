//! Idle worker panes, process liveness and store contention for the shutdown tests.
use super::super::super::imports::*;

pub(super) fn idle_worker_pane(name: &str, harness: cas_mux::SupervisorCli) -> cas_mux::Pane {
    let pty = cas_mux::Pty::spawn(
        name,
        cas_mux::PtyConfig {
            command: "sleep".to_string(),
            args: vec!["300".to_string()],
            cwd: Some(std::env::temp_dir()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        },
    )
    .expect("spawn an idle worker stand-in");
    cas_mux::Pane::with_pty(name, cas_mux::PaneKind::Worker, pty, 24, 80, harness).unwrap()
}

/// Alive means the process exists and is not a zombie awaiting reaping.
pub(super) fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 || !cas_runtime::process_liveness::pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
            })
            .is_some_and(|state| state != "Z" && state != "X")
    }
    #[cfg(not(target_os = "linux"))]
    {
        // macOS has no /proc. Signal 0 above probes existence; ps keeps the
        // same zombie exclusion as the Linux check and the daemon fixture.
        crate::bounded_process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .ok()
            .is_some_and(|output| {
                let state = String::from_utf8_lossy(&output.stdout);
                let state = state.trim();
                output.status.success() && !state.is_empty() && !state.starts_with(['Z', 'X'])
            })
    }
}

pub(super) fn register_idle_worker(cas_dir: &std::path::Path, name: &str) {
    let mut agent = cas_types::Agent::new(format!("agent-{name}"), name.to_string());
    agent.role = cas_types::AgentRole::Worker;
    agent.agent_type = cas_types::AgentType::Worker;
    open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
}

/// Hold a foreign SQLite write lock for `hold`, the contention a busy factory
/// has. Returns once the lock is held.
pub(super) fn hold_write_lock(cas_dir: &std::path::Path, hold: Duration) -> std::thread::JoinHandle<()> {
    let db = cas_dir.join("cas.db");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let blocker = rusqlite::Connection::open(db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(hold);
        blocker.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().unwrap();
    handle
}
