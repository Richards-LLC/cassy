//! Records of the servers agents registered, and what `/proc` says about them.

use cas_runtime::process_liveness;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use crate::bounded_process::Command;

pub mod docker;
use docker::DockerRun;

const SERVER_DIR: &str = "factory-servers";

/// How long to wait for the launcher shell to publish the server's pid.
pub const PID_PUBLISH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Lifecycle state of a registry entry.
///
/// `Running` is a claim about the last observation, not a live fact — always
/// resolve through [`liveness`] before acting on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    /// Started and believed alive.
    Running,
    /// Deliberately stopped through [`stop`].
    Stopped,
    /// Exited on its own (or was killed by something else). Terminal: a dead
    /// entry is never marked running again, whatever later occupies its pid.
    Dead,
}

impl ServerState {
    fn is_terminal(self) -> bool {
        matches!(self, ServerState::Stopped | ServerState::Dead)
    }
}

/// Live verdict on a record's pid, resolved against `/proc` right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerLiveness {
    /// The original process is still running.
    Live,
    /// The process is gone (or a zombie awaiting reaping).
    Gone,
    /// The pid exists but belongs to a *different* process — pid reuse. Never
    /// signal it: the fingerprint is the only thing standing between this
    /// registry and killing an innocent bystander.
    Replaced,
    /// No fingerprint was recorded, so identity cannot be proven.
    Unverifiable,
}

/// A registered server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredServer {
    /// Stable registry id (`srv-<hex>`); the handle `server_stop` takes.
    pub id: String,
    /// Operator-facing label, unique-ish but not authoritative.
    pub name: String,
    /// The shell command as the agent wrote it.
    pub command: String,
    pub cwd: PathBuf,
    /// Pid of the server itself — not of the launcher shell.
    pub pid: u32,
    /// Process group the server ended up in, read after launch. This is the
    /// launcher's fresh session in the normal case, of which the server is a
    /// member but usually *not* the leader (it is backgrounded from that
    /// shell). Signalling therefore targets this recorded pgid: `killpg(pid)`
    /// on a non-leader names a process group that does not exist and silently
    /// kills nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    /// The session and process group `setsid` created for this launch
    /// (GH #1850). It is the containment scope on hosts without a delegated
    /// cgroup, so a finite workload whose root exited can still be retired
    /// once the scope is empty. Legacy records lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_group_scope: Option<u32>,
    /// `/proc` start-time fingerprint, the guard against pid reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_starttime: Option<u64>,
    /// Port the caller said this server would listen on. Advisory: the
    /// authoritative answer comes from [`listening_ports`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_worker: Option<String>,
    /// Immutable registered caller identity; legacy entries use name + session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory_session: Option<String>,
    /// Whether this server was placed outside worker containment.
    pub shared: bool,
    /// Its own cgroup scope, when the host delegates a writable v2 tree.
    /// Private scopes are children of the worker scope; shared scopes are
    /// siblings of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<PathBuf>,
    /// Combined stdout/stderr capture — never inherited, because the MCP
    /// server talks protocol over stdio and a chatty dev server would corrupt
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<PathBuf>,
    /// Daemon-owned Docker workload, independent of the client process group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<DockerRun>,
    pub started_at: DateTime<Utc>,
    pub state: ServerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// Why the entry left `Running`, for the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_detail: Option<String>,
}

pub fn registry_dir(cas_root: &Path) -> PathBuf {
    cas_root.join(SERVER_DIR)
}

fn record_path(cas_root: &Path, id: &str) -> PathBuf {
    registry_dir(cas_root).join(format!("{id}.json"))
}

pub fn write_record(cas_root: &Path, record: &RegisteredServer) -> io::Result<()> {
    let dir = registry_dir(cas_root);
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(record)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    fs::write(record_path(cas_root, &record.id), json)
}

/// Every record, newest first. Unreadable/corrupt files are skipped rather
/// than failing the whole listing — one bad file must not blind a supervisor
/// to the rest.
pub fn list(cas_root: &Path) -> io::Result<Vec<RegisteredServer>> {
    let dir = registry_dir(cas_root);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        match serde_json::from_str::<RegisteredServer>(&contents) {
            Ok(record) => records.push(record),
            Err(error) => tracing::warn!(
                path = %path.display(),
                error = %error,
                "cas-7c93: skipping unreadable server registry record"
            ),
        }
    }
    records.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(records)
}

pub fn ensure_worktree_unused_by_shared_servers(
    cas_root: &Path,
    worktree: &Path,
) -> io::Result<()> {
    let canonical_worktree = worktree.canonicalize()?;
    for record in list(cas_root)? {
        if !record.shared
            || record.state == ServerState::Stopped
            || !(record.cwd.starts_with(worktree)
                || record
                    .cwd
                    .canonicalize()
                    .is_ok_and(|cwd| cwd.starts_with(&canonical_worktree)))
        {
            continue;
        }
        let liveness = liveness(&record);
        if matches!(liveness, ServerLiveness::Live | ServerLiveness::Unverifiable)
            || record
                .docker
                .as_ref()
                .is_some_and(|docker| docker.is_running(&record.cwd).unwrap_or(true))
            || (liveness == ServerLiveness::Gone
                && record.process_group_scope.is_some()
                && !scope_survivors(&record).is_empty())
        {
            return Err(io::Error::other(format!(
                "shared server '{}' uses this worktree; stop it with `server_stop id={}` before removal",
                record.name, record.id,
            )));
        }
    }
    Ok(())
}

/// Reconcile every record against reality and persist the result.
///
/// This is the only thing that moves an entry out of `Running`, and it moves
/// it one way only: a pid that is gone (or reused by another process) becomes
/// `Dead`. A record that already reached a terminal state is never revisited,
/// so a recycled pid can never resurrect it.
pub fn refresh(cas_root: &Path) -> io::Result<Vec<RegisteredServer>> {
    let mut records = list(cas_root)?;
    for record in &mut records {
        if record.state.is_terminal() {
            continue;
        }
        let detail = match liveness(record) {
            ServerLiveness::Live | ServerLiveness::Unverifiable => continue,
            ServerLiveness::Gone => "process exited".to_string(),
            ServerLiveness::Replaced => {
                format!("pid {} was reused by another process", record.pid)
            }
        };
        record.state = ServerState::Dead;
        record.ended_at = Some(Utc::now());
        record.ended_detail = Some(detail);
        write_record(cas_root, record)?;
    }
    Ok(records)
}

/// Resolve a registry id, or an exact name, to a record. Ids win over names.
pub fn find(cas_root: &Path, handle: &str) -> io::Result<Option<RegisteredServer>> {
    let records = list(cas_root)?;
    Ok(records
        .iter()
        .find(|record| record.id == handle)
        .or_else(|| records.iter().find(|record| record.name == handle))
        .cloned())
}

/// Is the recorded process still the process we started?
pub fn liveness(record: &RegisteredServer) -> ServerLiveness {
    let Some(expected) = record.pid_starttime else {
        return if process_liveness::pid_alive(record.pid) {
            ServerLiveness::Unverifiable
        } else {
            ServerLiveness::Gone
        };
    };
    match process_liveness::read_pid_starttime(record.pid) {
        // A zombie still has a `/proc` entry and the original start time, but
        // it is not a running server — the launcher shell is gone, so nothing
        // will reap it promptly.
        Some(actual) if actual == expected => {
            if is_zombie(record.pid) {
                ServerLiveness::Gone
            } else {
                ServerLiveness::Live
            }
        }
        Some(_) => ServerLiveness::Replaced,
        None => ServerLiveness::Gone,
    }
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    parse_zombie_state(&stat)
}

/// State field of `/proc/<pid>/stat` == `Z`.
///
/// The `comm` field is parenthesized and may itself contain spaces and
/// parens, so the state is read as the first token after the *last* `)` —
/// splitting on whitespace from the left mis-parses `(my (weird) server)`.
#[cfg(target_os = "linux")]
fn parse_zombie_state(stat: &str) -> bool {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| state == "Z")
}

#[cfg(not(target_os = "linux"))]
fn is_zombie(_pid: u32) -> bool {
    false
}

/// TCP ports this server is listening on right now, as observed through
/// `/proc`. Empty when nothing is bound, the process is gone, or the host
/// does not expose the information.
pub fn listening_ports(record: &RegisteredServer) -> Vec<u16> {
    super::cgroup::listening_ports_for_pid_public(record.pid)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessDetails {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: Option<u32>,
    pub starttime: Option<u64>,
    pub command: String,
    pub zombie: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub starttime: u64,
}

impl ProcessDetails {
    pub fn identity(&self) -> Option<ProcessIdentity> {
        self.starttime.map(|starttime| ProcessIdentity {
            pid: self.pid,
            starttime,
        })
    }

    pub fn is_live(&self) -> bool {
        !self.zombie && self.starttime.is_some()
    }
}

/// Return the currently live descendants of a registered server. The count is
/// deliberately ancestry-based rather than just a process-group count: a
/// watcher that calls `setsid` is still a descendant and must be visible.
pub fn live_descendant_count(record: &RegisteredServer) -> usize {
    descendants_from_snapshot(record.pid, &process_snapshot())
        .into_iter()
        .filter(ProcessDetails::is_live)
        .count()
}

#[cfg(target_os = "linux")]
pub fn process_snapshot() -> Vec<ProcessDetails> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let (comm, state, ppid, pgid, starttime) = parse_linux_proc_stat(&stat)?;
            let command = fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .map(|raw| {
                    raw.split(|byte| *byte == 0)
                        .filter(|part| !part.is_empty())
                        .map(|part| String::from_utf8_lossy(part).into_owned())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|command| !command.is_empty())
                .unwrap_or(comm);
            Some(ProcessDetails {
                pid,
                ppid,
                pgid: Some(pgid),
                starttime: Some(starttime),
                command,
                zombie: state == 'Z',
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub fn parse_linux_proc_stat(stat: &str) -> Option<(String, char, u32, u32, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    let mut fields = stat.get(close + 1..)?.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let ppid = fields.next()?.parse().ok()?;
    let pgid = fields.next()?.parse().ok()?;
    let starttime = fields.nth(16)?.parse().ok()?;
    Some((comm, state, ppid, pgid, starttime))
}

#[cfg(target_os = "macos")]
pub fn process_snapshot() -> Vec<ProcessDetails> {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,command="])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let ppid = fields.next()?.parse::<u32>().ok()?;
            let pgid = fields.next()?.parse::<u32>().ok()?;
            let command = fields.collect::<Vec<_>>().join(" ");
            Some(ProcessDetails {
                pid,
                ppid,
                pgid: Some(pgid),
                starttime: process_liveness::read_pid_starttime(pid),
                command,
                zombie: false,
            })
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_snapshot() -> Vec<ProcessDetails> {
    Vec::new()
}

pub fn descendants_from_snapshot(pid: u32, snapshot: &[ProcessDetails]) -> Vec<ProcessDetails> {
    let mut descendants = Vec::new();
    let mut parents = vec![pid];
    let mut seen = std::collections::HashSet::new();
    while let Some(parent) = parents.pop() {
        for process in snapshot.iter().filter(|process| process.ppid == parent) {
            if !seen.insert(process.pid) {
                continue;
            }
            descendants.push(process.clone());
            parents.push(process.pid);
        }
    }
    descendants
}

pub fn process_group_members(pgid: u32, snapshot: &[ProcessDetails]) -> Vec<ProcessDetails> {
    snapshot
        .iter()
        .filter(|process| process.pgid == Some(pgid) && process.is_live())
        .cloned()
        .collect()
}

/// Live members of the groups this launch created or the server joined,
/// excluding the caller's own group.
pub fn scope_survivors(record: &RegisteredServer) -> Vec<ProcessDetails> {
    let own = process_group_of(std::process::id());
    let snapshot = process_snapshot();
    let mut groups: Vec<u32> = record.process_group_scope.into_iter().chain(record.pgid)
        .filter(|group| Some(*group) != own).collect();
    groups.dedup();
    groups.into_iter().flat_map(|group| process_group_members(group, &snapshot)).collect()
}

/// The process group `pid` belongs to, when the platform can tell us.
#[cfg(unix)]
pub fn process_group_of(pid: u32) -> Option<u32> {
    // SAFETY: read-only process-table query; -1 on failure.
    let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
    (pgid > 0).then_some(pgid as u32)
}

#[cfg(not(unix))]
pub fn process_group_of(_pid: u32) -> Option<u32> {
    None
}

/// How long a stopped/dead entry stays visible as history before it is pruned.
///
/// Long enough to answer "what did that task leave running, and what happened
/// to it?" the next morning; short enough that the registry does not become an
/// unbounded log.
const HISTORY_RETENTION_HOURS: i64 = 24;

/// Drop terminal records older than [`HISTORY_RETENTION_HOURS`].
///
/// Only ever terminal ones: an entry still claiming `Running` is never pruned,
/// however old, because forgetting a live server is exactly the ambient-orphan
/// state this registry exists to end.
pub fn prune_history(cas_root: &Path, records: &[RegisteredServer]) -> io::Result<usize> {
    let cutoff = Utc::now() - chrono::Duration::hours(HISTORY_RETENTION_HOURS);
    let mut pruned = 0;
    for record in records {
        if !record.state.is_terminal() {
            continue;
        }
        let ended = record.ended_at.unwrap_or(record.started_at);
        if ended < cutoff {
            forget(cas_root, &record.id)?;
            pruned += 1;
        }
    }
    Ok(pruned)
}

/// Drop a terminal record from the registry (history pruning).
pub fn forget(cas_root: &Path, id: &str) -> io::Result<()> {
    match fs::remove_file(record_path(cas_root, id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn zombie_state_is_parsed_from_the_last_paren_not_the_first() {
        // comm can contain spaces and parens; a naive split mis-reads the state.
        assert!(parse_zombie_state("123 (my (weird) server) Z 1 1 1"));
        assert!(!parse_zombie_state("123 (my (weird) server) S 1 1 1"));
        assert!(parse_zombie_state("456 (node) Z 0 0"));
    }
}
