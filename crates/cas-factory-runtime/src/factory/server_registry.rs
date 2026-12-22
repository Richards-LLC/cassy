//! Durable registry for agent-launched long-running servers (cas-7c93, GH #87).
//!
//! Containment ([`super::cgroup`], [`super::process_groups`]) makes worker
//! teardown total: every descendant dies, including the ones that left the
//! process group via `setsid`. That is correct for the accidental `npm run dev
//! &` an agent forgot about — and wrong for the dev server a task is supposed
//! to leave running, or that several workers share.
//!
//! This registry is the sanctioned way to run the second kind. A server started
//! through [`start`] is recorded with its pid, port, cwd, owning task and
//! worker, so a supervisor can answer "what is listening and who started it"
//! without `ps`/`lsof` archaeology — and, when registered `shared`, is placed
//! outside the worker's containment scope so teardown does not take it down.
//!
//! Two containment tiers, mirroring [`super::cgroup`]'s:
//!
//! - **Process group.** Every server is spawned into its own session
//!   (`setsid`), so `server_stop` can signal wrappers and watchers as one
//!   unit without reaching the worker. A private server still dies with the
//!   worker because its cgroup remains nested under the worker scope.
//! - **cgroup v2.** A shared server is moved into its own leaf scope, so the
//!   `cgroup.kill` half — which by design has no escape hatch — does not reach
//!   it either. A private server keeps the worker's inherited scope.
//!
//! Registration is therefore not a flag on a record; it is what decides where
//! the process lives. An unregistered process cannot accidentally acquire
//! survival, and a registered-private one does not silently gain it.
//!
//! Nothing here resurrects anything. A record whose pid is gone is marked
//! [`ServerState::Dead`] and stays that way; the registry reports history, it
//! does not restart servers.

use cas_runtime::process_liveness;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;

pub mod docker;
use docker::DockerRun;

pub use crate::factory::sessions::server_registry::*;

const LOG_DIR: &str = "logs";

/// Grace before checking that the launched workload survived startup.
const STARTUP_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Grace between SIGTERM and SIGKILL on [`stop`].
const STOP_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);

/// What the caller asked [`start`] for.
#[derive(Debug, Clone)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub cwd: PathBuf,
    pub expected_port: Option<u16>,
    pub owner_task: Option<String>,
    pub owner_worker: Option<String>,
    pub factory_session: Option<String>,
    pub owner_agent_id: Option<String>,
    pub shared: bool,
}

/// Result of [`stop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    /// Signalled and observed to die.
    Stopped { pid: u32, ports: Vec<u16> },
    /// Already gone; the record was reconciled to `Dead`.
    AlreadyGone,
    /// Refused: the pid now belongs to another process (pid reuse), or its
    /// identity cannot be proven. Nothing was signalled.
    RefusedUnverified(ServerLiveness),
}

fn log_dir(cas_root: &Path) -> PathBuf {
    registry_dir(cas_root).join(LOG_DIR)
}

/// Registry ids are filenames: keep them to a charset that cannot escape the
/// registry directory or collide with the `.json` suffix.
fn sanitize_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    cleaned.trim_matches('-').to_string()
}

/// `srv-<name>-<pid>-<nanos>`: readable in a directory listing, and unique
/// without a counter shared across processes.
fn generate_id(name: &str, pid: u32) -> String {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let stem = sanitize_component(name);
    let stem = if stem.is_empty() { "server" } else { &stem };
    format!("srv-{stem}-{pid}-{unique:08x}")
}

/// Launch a server and register it.
///
/// The command runs under `sh -c` from a launcher shell that publishes the
/// server's pid and exits immediately, so the server is reparented to init
/// rather than becoming a child of the MCP process — it must outlive the tool
/// call that created it, and must not turn into a zombie nobody reaps.
///
/// stdout/stderr go to a log file, never to the caller's: the MCP server
/// speaks protocol over stdio, and a dev server's banner would corrupt it.
pub fn start(cas_root: &Path, spec: &ServerSpec) -> io::Result<RegisteredServer> {
    let scope_ops = super::cgroup::SystemScopeOps;
    start_with_scope_ops(cas_root, spec, &scope_ops)
}

/// Launch a server with an explicit containment implementation.
///
/// Production uses [`SystemScopeOps`]. Tests inject an in-memory implementation
/// so child-process assertions can remain focused on process-group behavior
/// without writing the test runner's cgroup or reaping unrelated processes.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn start_with_scope_ops(
    cas_root: &Path,
    spec: &ServerSpec,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<RegisteredServer> {
    start_inner(cas_root, spec, scope_ops)
}

#[cfg(not(any(test, feature = "test-support")))]
fn start_with_scope_ops(
    cas_root: &Path,
    spec: &ServerSpec,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<RegisteredServer> {
    start_inner(cas_root, spec, scope_ops)
}

fn start_inner(
    cas_root: &Path,
    spec: &ServerSpec,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<RegisteredServer> {
    if spec.command.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "server command is empty",
        ));
    }
    if !spec.cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("server cwd does not exist: {}", spec.cwd.display()),
        ));
    }

    fs::create_dir_all(log_dir(cas_root))?;
    let stamp = Utc::now().timestamp_millis();
    let log_path = log_dir(cas_root).join(format!("{}-{stamp}.log", {
        let stem = sanitize_component(&spec.name);
        if stem.is_empty() {
            "server".to_string()
        } else {
            stem
        }
    }));

    let (command, docker) = docker::prepare(&spec.command, &spec.cwd, &registry_dir(cas_root))?;

    // The pid handshake file lives in the registry's own directory rather than
    // the system temp dir: `/tmp` is tmpfs on many hosts, and the registry
    // directory is already guaranteed writable here.
    let pid_dir = registry_dir(cas_root).join(".pid");
    fs::create_dir_all(&pid_dir)?;
    let pid_file = pid_dir.join(format!("{stamp}-{}.pid", std::process::id()));
    let launcher_pid_file = pid_dir.join(format!("{stamp}-{}.launcher", std::process::id()));
    let launch_file = pid_dir.join(format!("{stamp}-{}.go", std::process::id()));
    let _pid_file_guard = ScopedFile(pid_file.clone());
    let _launcher_pid_file_guard = ScopedFile(launcher_pid_file.clone());
    let _launch_file_guard = ScopedFile(launch_file.clone());

    // The launcher first publishes its own pid and waits. That barrier is
    // load-bearing: Cassy moves the launcher into the server's dedicated cgroup
    // before it may fork the real command, so PTY wrappers that immediately
    // call setsid cannot escape containment in the gap between spawn and
    // add_pid. Once released, `$!` is the server itself; the launcher publishes
    // it and exits.
    let script = format!(
        "exec >>'{log}' 2>&1; printf '%s' \"$$\" > '{launcher_pid_file}'; \
         while [ ! -f '{launch_file}' ]; do sleep 0.01; done; \
         {command} & printf '%s' \"$!\" > '{pid_file}'",
        log = log_path.display(),
        command = command,
        pid_file = pid_file.display(),
        launcher_pid_file = launcher_pid_file.display(),
        launch_file = launch_file.display(),
    );

    let mut launcher = Command::new("sh");
    launcher
        .arg("-c")
        .arg(&script)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Every server gets its own session/process group. Private servers still
    // remain in the worker's cgroup, while shared servers are moved to a
    // sibling cgroup below; the group boundary is what lets server_stop reach
    // wrappers and nested watchers without signalling the worker.
    #[cfg(unix)]
    {
        // SAFETY: `setsid` between fork and exec. The freshly forked child has
        // a distinct pid and is not a process-group leader, so this is safe
        // and async-signal-safe on Linux and macOS.
        unsafe {
            launcher.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = launcher.spawn()?;
    let launcher_pid = match read_published_pid(&launcher_pid_file) {
        Ok(pid) => pid,
        Err(error) => {
            #[cfg(unix)]
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(error);
        }
    };
    // Every registered server gets a dedicated scope when cgroup v2 is
    // delegated. Private scopes stay below the worker so teardown still owns
    // them; shared scopes are true siblings so teardown cannot reach them.
    let cgroup = if spec.shared {
        scope_ops.join_shared_scope(
            spec.factory_session.as_deref().unwrap_or("no-session"),
            &spec.name,
            launcher_pid,
        )
    } else {
        let scope = scope_ops.create_private_server_scope(
            spec.factory_session.as_deref().unwrap_or("no-session"),
            &spec.name,
        );
        match scope {
            Some(dir) => match scope_ops.add_pid(&dir, launcher_pid) {
                Ok(()) => Some(dir),
                Err(error) => {
                    tracing::warn!(
                        server = %spec.name,
                        launcher_pid,
                        shared = spec.shared,
                        error = %error,
                        "cas-44d2: server launcher could not join its dedicated cgroup; \
                         falling back to process-tree containment"
                    );
                    scope_ops.remove_scope(&dir);
                    None
                }
            },
            None => None,
        }
    };

    if let Err(error) = fs::write(&launch_file, b"go\n") {
        // The launcher has not forked the workload yet. Kill this exact child
        // before returning so a failed registration cannot become an orphan.
        #[cfg(unix)]
        unsafe {
            libc::kill(launcher_pid as libc::pid_t, libc::SIGKILL);
        }
        if let Some(ref dir) = cgroup {
            let _ = scope_ops.kill_scope(dir);
            scope_ops.remove_scope(dir);
        }
        let _ = child.wait();
        return Err(error);
    }

    // The launcher exits as soon as it has published the pid; waiting here is
    // what keeps it from becoming a zombie.
    let status = child.wait()?;
    if !status.success() {
        if let Some(ref dir) = cgroup {
            let _ = scope_ops.kill_scope(dir);
            scope_ops.remove_scope(dir);
        }
        return Err(io::Error::other(format!(
            "server launcher exited with {status}; see {}",
            log_path.display()
        )));
    }

    let pid = match read_published_pid(&pid_file) {
        Ok(pid) => pid,
        Err(error) => {
            if let Some(ref dir) = cgroup {
                let _ = scope_ops.kill_scope(dir);
                scope_ops.remove_scope(dir);
            }
            return Err(error);
        }
    };

    let pgid = process_group_of(pid);
    let record = RegisteredServer {
        id: generate_id(&spec.name, pid),
        name: spec.name.clone(),
        command: spec.command.clone(),
        cwd: spec.cwd.clone(),
        pid,
        pgid,
        // The launcher called setsid, so its pid names the group it created.
        process_group_scope: cfg!(unix).then_some(launcher_pid),
        pid_starttime: process_liveness::read_pid_starttime(pid),
        expected_port: spec.expected_port,
        owner_task: spec.owner_task.clone(),
        owner_worker: spec.owner_worker.clone(),
        owner_agent_id: spec.owner_agent_id.clone(),
        factory_session: spec.factory_session.clone(),
        shared: spec.shared,
        cgroup,
        log_path: Some(log_path),
        docker,
        started_at: Utc::now(),
        state: ServerState::Running,
        ended_at: None,
        ended_detail: None,
    };
    write_record(cas_root, &record)?;
    // The launcher publishing $! proves only that a process was forked.
    // Wait briefly before promising that the workload is actually alive.
    std::thread::sleep(STARTUP_GRACE);
    let alive = match &record.docker {
        Some(docker) => docker.is_running(&record.cwd),
        None => Ok(liveness(&record) == ServerLiveness::Live),
    };
    if !matches!(alive, Ok(true)) {
        let cleanup = stop_with_scope_ops(cas_root, &record, scope_ops).err();
        let mut record = record;
        record.state = ServerState::Dead;
        record.ended_at = Some(Utc::now());
        record.ended_detail = Some("failed during startup grace".to_string());
        write_record(cas_root, &record)?;
        let log = record.log_path.as_ref().unwrap();
        let detail = log_tail(log).unwrap_or_else(|error| format!("could not read log: {error}"));
        return Err(io::Error::other(format!(
            "server '{}' failed during startup grace; see {}\n{}{}{}",
            record.name,
            log.display(),
            detail,
            alive
                .err()
                .map(|error| format!("\nworkload liveness could not be confirmed: {error}"))
                .unwrap_or_default(),
            cleanup
                .map(|error| format!("\ncleanup could not be confirmed: {error}"))
                .unwrap_or_default(),
        )));
    }
    Ok(record)
}

/// Bound diagnostics even if a failed server flooded its log.
fn log_tail(path: &Path) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(4096)))?;
    let mut bytes = Vec::new();
    file.take(4096).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .rev()
        .take(10)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Removes the pid handshake file when `start` returns, by any path.
struct ScopedFile(PathBuf);

impl Drop for ScopedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn read_published_pid(pid_file: &Path) -> io::Result<u32> {
    let deadline = std::time::Instant::now() + PID_PUBLISH_TIMEOUT;
    loop {
        if let Ok(contents) = fs::read_to_string(pid_file) {
            if let Ok(pid) = contents.trim().parse::<u32>() {
                return Ok(pid);
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "server launcher never published a pid",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Stop a registered server and mark the record.
///
/// Signalling is fingerprint-gated: an entry whose pid has been reused, or
/// whose identity cannot be proven, is refused rather than killed. That
/// discipline is why the registry can be trusted to hold pids for hours.
///
/// Every server launched by this registry owns a fresh session/process group.
/// Stop therefore signals that group first, allowing wrappers such as
/// `pnpm start:dev -> nest --watch -> node` to receive the same signal. The
/// original process tree is also fingerprinted and checked after escalation,
/// because a child can deliberately call `setsid` and leave the group.
pub fn stop(cas_root: &Path, record: &RegisteredServer) -> io::Result<StopOutcome> {
    let scope_ops = super::cgroup::SystemScopeOps;
    stop_with_scope_ops(cas_root, record, &scope_ops)
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn stop_with_scope_ops(
    cas_root: &Path,
    record: &RegisteredServer,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<StopOutcome> {
    stop_inner(cas_root, record, scope_ops)
}

#[cfg(not(any(test, feature = "test-support")))]
fn stop_with_scope_ops(
    cas_root: &Path,
    record: &RegisteredServer,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<StopOutcome> {
    stop_inner(cas_root, record, scope_ops)
}

fn stop_inner(
    cas_root: &Path,
    record: &RegisteredServer,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<StopOutcome> {
    let mut record = record.clone();
    // Containers are owned by the Docker daemon, even if their client exited
    // or its pid was reused. Target only the immutable ID written by this run.
    if let Some(ref docker) = record.docker {
        docker.stop(&record.cwd)?;
    }
    let outcome = match liveness(&record) {
        ServerLiveness::Live => {
            let ports = listening_ports(&record);
            terminate_server(&record, scope_ops)?;
            StopOutcome::Stopped {
                pid: record.pid,
                ports,
            }
        }
        ServerLiveness::Gone if record.cgroup.is_some() => {
            // The registered wrapper may exit before a detached descendant.
            // Its dedicated scope remains authoritative even after reparenting,
            // so drain it before claiming the workload was already gone.
            terminate_server(&record, scope_ops)?;
            StopOutcome::AlreadyGone
        }
        ServerLiveness::Gone if record.docker.is_some() => StopOutcome::Stopped {
            pid: record.pid,
            ports: Vec::new(),
        },
        // GH #1850: without a cgroup, the recorded setsid group is the scope.
        // An empty scope proves a finite workload exited; a live member is
        // reported, never signalled, because its group cannot be re-proven.
        ServerLiveness::Gone if record.process_group_scope.is_some() => {
            let survivors = scope_survivors(&record);
            if !survivors.is_empty() {
                return Err(io::Error::other(format!(
                    "registered pid {} for server '{}' exited, but its process group still                      holds {}; nothing was signalled",
                    record.pid,
                    record.name,
                    survivor_detail(&record, &survivors)
                )));
            }
            StopOutcome::AlreadyGone
        }
        ServerLiveness::Gone => {
            return Err(io::Error::other(format!(
                "registered pid {} for server '{}' is gone, but this legacy record has no \
                 containment scope; server_stop cannot prove that no detached descendants \
                 survived",
                record.pid, record.name
            )));
        }
        other => {
            // Do not touch the record's state on a refusal beyond marking it
            // dead: the server we started is provably no longer there, but
            // whatever holds the pid now is not ours to kill.
            record.state = ServerState::Dead;
            record.ended_at = Some(Utc::now());
            record.ended_detail = Some(format!(
                "refused to signal pid {}: {}",
                record.pid,
                match other {
                    ServerLiveness::Replaced => "pid reused by another process",
                    _ => "identity could not be verified",
                }
            ));
            write_record(cas_root, &record)?;
            return Ok(StopOutcome::RefusedUnverified(other));
        }
    };

    record.state = ServerState::Stopped;
    record.ended_at = Some(Utc::now());
    record.ended_detail = Some(match &outcome {
        StopOutcome::AlreadyGone => "process was already gone".to_string(),
        _ => "stopped by server_stop".to_string(),
    });
    write_record(cas_root, &record)?;
    Ok(outcome)
}

/// Terminate the registered workload and prove that the target and every
/// descendant observed before shutdown are gone.
///
/// A dedicated cgroup reaches descendants even after `setsid`. Workloads that
/// move into another scope still need the dedicated process group plus
/// fingerprinted descendant cleanup used on hosts without delegated cgroup v2.
fn terminate_server(
    record: &RegisteredServer,
    scope_ops: &dyn super::cgroup::ScopeOps,
) -> io::Result<()> {
    let initial = process_snapshot();
    if let Some(ref dir) = record.cgroup {
        scope_ops.kill_scope(dir)?;
        scope_ops.remove_scope(dir);
        // Scope teardown proves only its current members are gone. A process
        // moved by systemd-run can survive outside it; retain the same captured
        // identities for the ownership-checked fallback below.
        if scope_ops.cgroup_kill_is_authoritative()
            && remaining_processes(record, &initial, false).is_empty()
        {
            return Ok(());
        }
    }

    #[cfg(unix)]
    return terminate_unix_processes(record, &initial);

    #[cfg(not(unix))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "cannot prove termination of server '{}' descendants on this platform",
            record.name
        ),
    ))
}

fn initial_identities(
    record: &RegisteredServer,
    snapshot: &[ProcessDetails],
) -> Vec<ProcessIdentity> {
    let mut identities = Vec::new();
    if let Some(starttime) = record.pid_starttime {
        identities.push(ProcessIdentity {
            pid: record.pid,
            starttime,
        });
    }
    for process in descendants_from_snapshot(record.pid, snapshot) {
        if let Some(identity) = process.identity()
            && !identities.contains(&identity)
        {
            identities.push(identity);
        }
    }
    identities
}

fn remaining_processes(
    record: &RegisteredServer,
    initial: &[ProcessDetails],
    include_group: bool,
) -> Vec<ProcessDetails> {
    let snapshot = process_snapshot();
    let initial_identities = initial_identities(record, initial);
    let mut survivors = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |process: ProcessDetails| {
        if process.is_live() && seen.insert((process.pid, process.starttime)) {
            survivors.push(process);
        }
    };

    for identity in initial_identities {
        if let Some(current) = snapshot.iter().find(|current| {
            current.pid == identity.pid
                && current.starttime == Some(identity.starttime)
                && current.is_live()
        }) {
            add(current.clone());
        }
    }
    if include_group && let Some(pgid) = record.pgid {
        for process in process_group_members(pgid, &snapshot) {
            add(process);
        }
    }
    if process_liveness::read_pid_starttime(record.pid) == record.pid_starttime {
        for process in descendants_from_snapshot(record.pid, &snapshot) {
            add(process);
        }
    }
    survivors
}

fn survivor_detail(record: &RegisteredServer, survivors: &[ProcessDetails]) -> String {
    if survivors.is_empty() {
        return format!("server '{}'", record.name);
    }
    survivors
        .iter()
        .map(|process| format!("pid {} ({})", process.pid, process.command))
        .collect::<Vec<_>>()
        .join(", ")
}

fn verify_no_survivors(
    record: &RegisteredServer,
    initial: &[ProcessDetails],
    include_group: bool,
) -> io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let survivors = remaining_processes(record, initial, include_group);
        if survivors.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "server_stop could not terminate surviving process(es): {}",
                survivor_detail(record, &survivors)
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn process_identity_live(process: ProcessIdentity) -> bool {
    process_liveness::read_pid_starttime(process.pid) == Some(process.starttime)
        && !process_is_zombie(process.pid)
}

/// Kill an unregistered orphan and its captured descendants without signalling
/// a process group it may share with a live worker. Revalidate every identity.
pub fn kill_process_tree_fingerprinted(
    pid: u32,
    expected_starttime: Option<u64>,
) -> io::Result<bool> {
    #[cfg(unix)]
    {
        let root = ProcessIdentity {
            pid,
            starttime: expected_starttime.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing orphan cleanup without a start-time fingerprint",
                )
            })?,
        };
        if !process_identity_live(root) {
            return Ok(false);
        }
        let snapshot = process_snapshot();
        if !snapshot
            .iter()
            .any(|process| process.identity() == Some(root))
        {
            return Err(io::Error::other(
                "orphan ancestry unavailable; refusing cleanup",
            ));
        }
        let mut identities = vec![root];
        for child in descendants_from_snapshot(pid, &snapshot)
            .iter()
            .filter(|child| !child.zombie)
        {
            identities.push(child.identity().ok_or_else(|| {
                io::Error::other("descendant fingerprint unavailable; refusing orphan cleanup")
            })?);
        }
        // The parent must still be the scanned orphan after ancestry capture.
        if !process_identity_live(root) {
            return Ok(false);
        }
        for process in identities.iter().rev() {
            signal_fingerprinted(*process, libc::SIGKILL)?;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if !identities
                .iter()
                .any(|process| process_identity_live(*process))
            {
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Err(io::Error::other(format!(
                    "orphan {pid} has surviving descendants after cleanup"
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, expected_starttime);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "orphan ancestry unavailable on this platform",
        ))
    }
}

#[cfg(unix)]
fn signal_fingerprinted(process: ProcessIdentity, signal: libc::c_int) -> io::Result<()> {
    if !process_identity_live(process) {
        return Ok(());
    }
    // SAFETY: the pid's start-time fingerprint was revalidated immediately
    // above; ESRCH is an ordinary exit race.
    let rc = unsafe { libc::kill(process.pid as libc::pid_t, signal) };
    if rc == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(target_os = "linux")]
fn process_is_zombie(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| parse_linux_proc_stat(&stat).map(|(_, state, _, _, _)| state == 'Z'))
        .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_is_zombie(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn process_group_is_safe(record: &RegisteredServer) -> bool {
    let Some(pgid) = record.pgid else {
        return false;
    };
    if Some(pgid) == process_group_of(std::process::id()) {
        return false;
    }
    if liveness(record) == ServerLiveness::Live {
        return process_group_of(record.pid) == Some(pgid);
    }
    false
}

#[cfg(unix)]
fn signal_process_group(record: &RegisteredServer, signal: libc::c_int) -> io::Result<bool> {
    if !process_group_is_safe(record) {
        return Ok(false);
    }
    let pgid = record.pgid.expect("safe process group has a pgid");
    signal_process_group_id(pgid, signal)
}

#[cfg(unix)]
fn signal_process_group_id(pgid: u32, signal: libc::c_int) -> io::Result<bool> {
    // SAFETY: process_group_is_safe checked that this is the server's own
    // group, not the Cassy worker's group, immediately before the initial
    // signal. A later escalation reuses the same dedicated group id so a
    // wrapper that exits on SIGTERM cannot hide a still-running child.
    let rc = unsafe { libc::killpg(pgid as libc::pid_t, signal) };
    if rc == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(true)
    } else {
        Err(error)
    }
}

#[cfg(unix)]
fn terminate_unix_processes(
    record: &RegisteredServer,
    initial_snapshot: &[ProcessDetails],
) -> io::Result<()> {
    let identities = initial_identities(record, initial_snapshot);
    let grouped = signal_process_group(record, libc::SIGTERM)?;
    let grace_deadline = std::time::Instant::now() + STOP_GRACE;
    while std::time::Instant::now() < grace_deadline {
        if remaining_processes(record, initial_snapshot, grouped).is_empty() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    if grouped {
        let pgid = record
            .pgid
            .expect("grouped termination requires a recorded process group");
        let _ = signal_process_group_id(pgid, libc::SIGKILL)?;
    }
    // Group signalling catches the normal watcher tree. Fingerprinted pid
    // cleanup catches children that deliberately escaped with setsid, and is
    // also the safe fallback for legacy records that share the worker group.
    for process in identities.iter().rev() {
        signal_fingerprinted(*process, libc::SIGKILL)?;
    }
    verify_no_survivors(record, initial_snapshot, grouped)
}

/// Which process(es) [`stop`] may signal for this record.
///
/// New records always have a group created by `setsid`, so both private and
/// shared servers use the group target. Records from before GH #796 can still
/// point at the worker's group; those remain pid-only to protect the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support", not(target_os = "linux")))]
pub enum SignalTarget {
    Pid(u32),
    ProcessGroup(u32),
}

#[cfg(any(test, feature = "test-support", not(target_os = "linux")))]
pub fn signal_target(record: &RegisteredServer) -> SignalTarget {
    match record.pgid {
        Some(pgid) if Some(pgid) != process_group_of(std::process::id()) => {
            SignalTarget::ProcessGroup(pgid)
        }
        _ => SignalTarget::Pid(record.pid),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "server_registry_tests.rs"]
pub mod tests;
