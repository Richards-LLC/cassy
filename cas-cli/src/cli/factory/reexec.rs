//! Local factory daemon controls used by both the CLI and post-install update.
use crate::cli::Cli;
use crate::ui::factory::daemon::reexec::ReexecReceipt;
use crate::ui::factory::{
    ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, MAX_MESSAGE_SIZE, decode_length,
    encode_message,
};
use crate::ui::factory::{SessionInfo, SessionManager, gui_socket_path};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
#[error(
    "relaunch required: factory daemon did not answer the in-place update before the request deadline; it may be too old to support reexec"
)]
struct RelaunchRequired;

fn time_left(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| RelaunchRequired.into())
}

fn read_exact_before(
    stream: &mut UnixStream,
    mut data: &mut [u8],
    deadline: Instant,
) -> Result<()> {
    while !data.is_empty() {
        // After the swap the new image writes the receipt and closes. macOS
        // then refuses socket options with EINVAL while the receipt is still
        // buffered; a read of a closed socket cannot block, so read it anyway.
        match stream.set_read_timeout(Some(time_left(deadline)?)) {
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {}
            result => result?,
        }
        match stream.read(data) {
            Ok(0) => bail!("Daemon disconnected before completing its response"),
            Ok(n) => data = &mut data[n..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(RelaunchRequired.into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn read_frame(stream: &mut UnixStream, deadline: Instant) -> Result<DaemonMessage> {
    let mut header = [0; FRAME_HEADER_SIZE];
    read_exact_before(stream, &mut header, deadline)?;
    let length = decode_length(&header);
    ensure!(
        length <= MAX_MESSAGE_SIZE,
        "Daemon response exceeds the protocol limit"
    );
    let mut data = vec![0; length];
    read_exact_before(stream, &mut data, deadline)?;
    Ok(serde_json::from_slice(&data)?)
}

/// Bounds the Welcome handshake and the request write, and is the default
/// wait for the reexec answer.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn request(session: &str, binary: &Path) -> Result<ReexecReceipt> {
    request_with_timeout(session, binary, DEFAULT_TIMEOUT)
}

/// cas-d11c: `timeout` bounds only the wait for the daemon's answer to the
/// Reexec request, the one wait that tells an old daemon apart, and starts
/// once the request is written. Session listing, the Welcome read and the
/// request write count against the separate [`DEFAULT_TIMEOUT`] handshake
/// bound, so a loaded host cannot spend the answer budget before the request
/// is sent.
fn request_with_timeout(session: &str, binary: &Path, timeout: Duration) -> Result<ReexecReceipt> {
    let handshake = Instant::now() + DEFAULT_TIMEOUT;
    let session_info = SessionManager::new()
        .list_sessions_read_only()?
        .into_iter()
        .find(|item| item.name == session && item.is_running)
        .with_context(|| format!("No live factory session named {session}"))?;
    let pid = session_info.metadata.daemon_pid;
    let mut stream = UnixStream::connect(gui_socket_path(session)).with_context(|| {
        format!("Could not connect to factory {session}; an older daemon may require relaunch")
    })?;
    ensure!(
        matches!(
            read_frame(&mut stream, handshake)?,
            DaemonMessage::Welcome { .. }
        ),
        "Daemon did not send its welcome"
    );
    let nonce = uuid::Uuid::new_v4().to_string();
    let reload_run = format!("{session}-{}", chrono::Utc::now().timestamp_millis());
    crate::timings::mark(crate::timings::Kind::Reload, &reload_run, "requested");
    let frame = encode_message(&ClientMessage::Reexec {
        binary: binary.to_path_buf(),
        version: env!("CARGO_PKG_VERSION").into(),
        nonce: nonce.clone(),
    })?;
    let mut pending = frame.as_slice();
    while !pending.is_empty() {
        stream.set_write_timeout(Some(time_left(handshake)?))?;
        match stream.write(pending) {
            Ok(0) => bail!("Daemon disconnected before receiving the request"),
            Ok(n) => pending = &pending[n..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(RelaunchRequired.into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    let deadline = Instant::now() + timeout;
    loop {
        match read_frame(&mut stream, deadline)? {
            DaemonMessage::ReexecResult { receipt } if receipt.nonce == nonce => {
                ensure!(
                    receipt.pid == pid,
                    "Daemon changed PID during reexec: {pid} -> {}",
                    receipt.pid
                );
                let name = if receipt.fallback || receipt.error.is_some() { "reexec_rolled_back" } else { "daemon_reexec" };
                crate::timings::mark_as(crate::timings::Kind::Reload, &reload_run, name, &receipt.version);
                return Ok(receipt);
            }
            DaemonMessage::Error {
                message,
                client_ref,
            } if client_ref.as_deref() == Some(&nonce) => bail!("{message}"),
            _ => {}
        }
    }
}

pub(super) fn execute(session: Option<&str>, cli: &Cli) -> Result<()> {
    let manager = SessionManager::new();
    let session = manager
        .find_session(session)?
        .context("No running factory session")?;
    let binary = reexec_binary()?;
    let receipt = request(&session.name, &binary)?;
    if cli.json {
        println!("{}", serde_json::to_string(&receipt)?);
    } else {
        println!(
            "Factory {}: {} -> {}; PID {}; {} panes adopted{}{}",
            receipt.session,
            receipt.old_version,
            receipt.version,
            receipt.pid,
            receipt.panes_adopted,
            if receipt.fallback {
                "; previous build restored"
            } else {
                ""
            },
            cleared_stale_jobs_suffix(&receipt),
        );
    }
    ensure!(
        !receipt.fallback,
        "Candidate failed before adoption; previous daemon restored"
    );
    Ok(())
}

/// cas-c7bf: names the stale cleanup jobs the reexec cleared.
fn cleared_stale_jobs_suffix(receipt: &ReexecReceipt) -> String {
    if receipt.cleared_stale_jobs.is_empty() {
        return String::new();
    }
    format!(
        "; cleared {} stale cleanup job(s), retried at the next daemon start: {}",
        receipt.cleared_stale_jobs.len(),
        receipt.cleared_stale_jobs.join("; ")
    )
}

fn reexec_binary() -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    #[cfg(target_os = "macos")]
    return installed_reexec_binary(current, crate::duplicate_check::find_cas_binaries_on_path);
    #[cfg(not(target_os = "macos"))]
    Ok(current)
}

#[cfg(any(target_os = "macos", test))]
fn installed_reexec_binary(
    current: PathBuf,
    installed: impl FnOnce() -> Vec<PathBuf>,
) -> Result<PathBuf> {
    let is_provisioner = |binary: &Path| {
        binary.parent().and_then(Path::extension).is_some_and(|ext| ext == "provisioner")
    };
    if !is_provisioner(&current) {
        return Ok(current);
    }
    installed().into_iter()
        .filter_map(|candidate| candidate.canonicalize().ok())
        .find(|candidate| !is_provisioner(candidate))
        .context("No installed cas executable on PATH for factory reexec")
}

#[derive(Debug, Serialize)]
pub(crate) struct UpdateOutcome {
    pub session: String,
    pub status: &'static str,
    pub receipt: Option<ReexecReceipt>,
    pub error: Option<String>,
}

/// cas-e1e9: `cas update` re-execs each running factory session right after
/// its own project's store is refreshed, so one slow project never delays
/// another session. cas-bacf: [`before_project_discovery`] does so for every
/// session whose store migrates, ahead of host-wide discovery. Sessions not
/// handled that way re-exec in [`finish`].
///
/// [`before_project_discovery`]: LiveDaemonUpdate::before_project_discovery
/// [`finish`]: LiveDaemonUpdate::finish
pub(crate) struct LiveDaemonUpdate {
    timeout: Duration,
    handled: std::collections::BTreeSet<String>,
    outcomes: Vec<UpdateOutcome>,
}

fn session_store(session: &SessionInfo) -> Option<PathBuf> {
    session.metadata.cas_root.as_ref().map(PathBuf::from).or_else(|| {
        session.metadata.project_dir.as_ref().map(|dir| Path::new(dir).join(".cas"))
    })
}

impl LiveDaemonUpdate {
    pub(crate) fn new() -> Self {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    fn with_timeout(timeout: Duration) -> Self {
        Self { timeout, handled: Default::default(), outcomes: Vec::new() }
    }

    /// Ask `prepare` to bring each running session's store current, and
    /// re-exec the sessions for which it returns true, ahead of host-wide
    /// project discovery. A listing failure is reported by `finish`.
    pub(crate) fn before_project_discovery(&mut self, mut prepare: impl FnMut(&Path) -> bool) {
        let _ = self.run(|session| session_store(session).is_some_and(|store| prepare(&store)), true);
    }

    /// Re-exec the running sessions whose store is `cas_root`. Call only
    /// after that store refreshed; a listing failure is reported by `finish`.
    pub(crate) fn after_project(&mut self, cas_root: &Path) {
        let root = cas_root.canonicalize().unwrap_or_else(|_| cas_root.to_path_buf());
        let _ = self.run(|session| {
            session_store(session).is_some_and(|store| store.canonicalize().unwrap_or(store) == root)
        }, false);
    }

    /// Re-exec every remaining running session, including those whose project
    /// failed to refresh, and return one outcome per session.
    pub(crate) fn finish(mut self) -> Vec<UpdateOutcome> {
        if let Err(outcome) = self.run(|_| true, false) {
            self.outcomes.push(outcome);
        }
        self.outcomes
    }

    fn run(&mut self, mut select: impl FnMut(&SessionInfo) -> bool, early: bool) -> Result<(), UpdateOutcome> {
        let failed = |session: &str, error: String| UpdateOutcome {
            session: session.into(),
            status: "failed",
            receipt: None,
            error: Some(error),
        };
        let sessions = SessionManager::new()
            .list_sessions_read_only()
            .map_err(|error| failed("discovery", error.to_string()))?;
        let binary = reexec_binary().map_err(|error| failed("binary", error.to_string()))?;
        for session in sessions {
            if session.is_running && !self.handled.contains(&session.name) && select(&session) {
                let outcome = update_one(session, &binary, self.timeout, early);
                if !early || outcome.error.is_none() {
                    self.handled.insert(outcome.session.clone());
                    self.outcomes.push(outcome);
                }
            }
        }
        Ok(())
    }
}

fn update_one(session: SessionInfo, binary: &Path, timeout: Duration, after_install: bool) -> UpdateOutcome {
    let build = option_env!("CAS_GIT_HASH").unwrap_or("unknown");
    if !after_install && build != "unknown" && session.metadata.daemon_build_hash.as_deref() == Some(build) {
        return UpdateOutcome {
            session: session.name,
            status: "current",
            receipt: None,
            error: None,
        };
    }
    match request_with_timeout(&session.name, binary, timeout) {
        Ok(receipt) => UpdateOutcome {
            session: session.name,
            status: if receipt.fallback {
                "restored_previous"
            } else {
                "updated"
            },
            error: receipt.error.clone(),
            receipt: Some(receipt),
        },
        Err(error) => UpdateOutcome {
            session: session.name,
            status: if error.is::<RelaunchRequired>() {
                "relaunch_required"
            } else {
                "failed"
            },
            receipt: None,
            error: Some(format!("{error:#}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::factory::{SessionState, create_metadata, socket_path};
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    #[test]
    fn reexec_from_a_provisioner_pin_selects_the_installed_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let pin = tmp.path().join("worker.provisioner/cas");
        let installed = tmp.path().join("bin/cas");
        for (file, bytes) in [(&pin, "old"), (&installed, "installed")] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        let pin_alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&pin, &pin_alias).unwrap();
        let chosen = installed_reexec_binary(pin.clone(), || vec![pin, pin_alias, installed.clone()]).unwrap();
        assert_eq!(chosen, installed.canonicalize().unwrap());
        assert_eq!(std::fs::read(chosen).unwrap(), b"installed");
    }

    /// cas-e1e9: prowl's sessions waited ~5 min behind 31 project refreshes.
    /// cas-bacf: and again behind host-wide discovery. Every running session's
    /// store is prepared before any project sweep; a session whose early
    /// re-exec does not land is retried right after its own refresh, once.
    #[test]
    fn each_session_reexecs_right_after_its_own_project_refresh() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let short = tempfile::tempdir_in("/tmp").unwrap();
        let home = short.path().join("h");
        std::os::unix::fs::symlink(env.home(), &home).unwrap();
        env.set("HOME", &home);
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let mut roots = Vec::new();
        for name in ["fast", "slow"] {
            let project = env.home().join(name);
            std::fs::create_dir_all(&project).unwrap();
            let root = crate::store::init_cas_dir(&project).unwrap();
            let mut metadata = create_metadata(
                name, std::process::id(), "lead", &[], None, Some(project.to_str().unwrap()), None,
            );
            metadata.daemon_build_hash = Some("previous-build".into());
            manager.save_daemon_metadata(metadata, &root).unwrap();
            roots.push(root);
        }
        let sessions = |outcomes: &[UpdateOutcome]| {
            outcomes.iter().map(|outcome| outcome.session.clone()).collect::<Vec<_>>()
        };
        let mut live = LiveDaemonUpdate::with_timeout(Duration::from_millis(50));
        let mut prepared = Vec::new();
        live.before_project_discovery(|store| {
            prepared.push(store.to_path_buf());
            store.canonicalize().unwrap() == roots[0].canonicalize().unwrap()
        });
        assert_eq!(prepared.len(), 2);
        assert!(live.outcomes.is_empty());
        live.after_project(&roots[0]);
        assert_eq!(sessions(&live.outcomes), ["fast"]);
        live.after_project(&roots[1]);
        assert_eq!(sessions(&live.outcomes), ["fast", "slow"]);
        assert_eq!(sessions(&live.finish()), ["fast", "slow"]);
    }

    #[test]
    fn swapped_daemon_receipt_is_read_after_the_new_image_closes_cas_60a0() {
        let (mut client, mut daemon) = UnixStream::pair().unwrap();
        let receipt = ReexecReceipt {
            session: "s".into(),
            nonce: "n".into(),
            pid: 7,
            old_version: "9.99.0".into(),
            version: "9.99.1".into(),
            build: "b".into(),
            panes_adopted: 2,
            fallback: false,
            error: None,
            cleared_stale_jobs: Vec::new(),
            at: chrono::Utc::now(),
        };
        let frame = encode_message(&DaemonMessage::ReexecResult { receipt }).unwrap();
        daemon.write_all(&frame).unwrap();
        drop(daemon);
        let deadline = Instant::now() + Duration::from_secs(1);
        match read_frame(&mut client, deadline).unwrap() {
            DaemonMessage::ReexecResult { receipt } => {
                assert_eq!((receipt.pid, receipt.panes_adopted), (7, 2))
            }
            other => panic!("expected the receipt, got {other:?}"),
        }
    }

    #[test]
    fn update_returns_relaunch_required_for_a_chatty_old_daemon() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let short = tempfile::tempdir_in("/tmp").unwrap();
        let home = short.path().join("h");
        std::os::unix::fs::symlink(env.home(), &home).unwrap();
        env.set("HOME", &home);
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let manager = SessionManager::new();
        manager.ensure_dir().unwrap();
        let session = "chatty-old";
        let _main = UnixListener::bind(socket_path(session)).unwrap();
        let listener = UnixListener::bind(gui_socket_path(session)).unwrap();
        let mut metadata = create_metadata(
            session,
            std::process::id(),
            "lead",
            &[],
            None,
            Some(project.to_str().unwrap()),
            None,
        );
        metadata.daemon_build_hash = Some("old-daemon-without-reexec".into());
        manager.save_daemon_metadata(metadata, &root).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let welcome = DaemonMessage::Welcome {
                session_name: session.into(),
                state: SessionState {
                    focused_pane: None,
                    panes: vec![],
                    epic_id: None,
                    epic_title: None,
                    cols: 80,
                    rows: 24,
                },
                scrollback: None,
                protocol_version: 1,
                capabilities: vec![],
                pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            };
            let output = encode_message(&DaemonMessage::Output {
                pane_id: "chatty".into(),
                data: b"still working\r\n".to_vec(),
            })
            .unwrap();
            // One unrelated frame rides with the Welcome, so the client's
            // answer wait always reads output however this thread is scheduled.
            let mut greeting = encode_message(&welcome).unwrap();
            greeting.extend_from_slice(&output);
            stream.write_all(&greeting).unwrap();
            // A real old parser consumes the unknown request without replying.
            // cas-d11c: the request must arrive even when a loaded host spends
            // the whole answer budget on session listing and the Welcome.
            let mut header = [0; FRAME_HEADER_SIZE];
            stream.read_exact(&mut header).unwrap();
            let mut body = vec![0; decode_length(&header)];
            stream.read_exact(&mut body).unwrap();
            assert!(
                serde_json::from_slice::<serde_json::Value>(&body)
                    .unwrap()
                    .get("Reexec")
                    .is_some()
            );
            // Keep talking well past the answer budget; a client that let
            // unrelated output extend it would see the disconnect instead.
            let end = Instant::now() + Duration::from_millis(300);
            while Instant::now() < end && stream.write_all(&output).is_ok() {}
        });
        let outcomes = LiveDaemonUpdate::with_timeout(Duration::from_millis(50)).finish();
        server.join().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, "relaunch_required", "{:?}", outcomes[0]);
        let _ = outcomes[0]
                .error
                .as_deref()
                .unwrap();
    }
}
