//! Authoritative factory agent liveness (cas-e98e).
//!
//! Supervisors previously saw **four disagreeing answers** to "who is alive?":
//! `worker_status`, `agent_list`, the FACTORY pane, and the OS process table.
//! cas-3e56 fixed the high-severity Grok false-stale path on `worker_status`.
//! This module is the **single source of truth** those surfaces should share:
//!
//! **Authoritative formula:** an agent is *supervision-live* if either
//! (a) heartbeat is fresher than [`WORKER_STALE_SECS`] while Active/Idle, or
//! (b) the OS still has a live harness process for that agent
//!     (even when heartbeat lagged or the registry row is Stale).
//!
//! Shutdown decisions must use this dual signal — never `worker_status`
//! "None active" alone (see cas-supervisor skill note).

use cas_types::{Agent, AgentRole, AgentStatus};

use crate::process_liveness::{
    PID_STARTTIME_KEY, PPID_STARTTIME_KEY, pid_alive, pid_matches_fingerprint,
};

/// Heartbeat age at which a worker is considered **stale** for supervision
/// prune / dual-signal (derived from `cas_types::DEFAULT_HEARTBEAT_INTERVAL_SECS`).
pub const WORKER_STALE_SECS: i64 = cas_types::DEFAULT_HEARTBEAT_INTERVAL_SECS as i64;

/// Heartbeat age at which an agent with no live process is shown as **dead**
/// and its transcript offered for salvage. Two missed heartbeats past the
/// prune window, so scheduler jitter cannot produce a false label (cas-8240).
pub const WORKER_DEAD_SECS: i64 = 75;

/// Heartbeat age after which an agent with no live process loses its claim:
/// its task may be taken over and it is no longer a target for new work.
pub const RECLAIM_STALE_SECS: i64 = cas_types::DEFAULT_HEARTBEAT_TIMEOUT_SECS;

/// Heartbeat age within which a second registry row for the same worker name
/// counts as the live successor of a superseded row (GH #924).
pub const LIVE_SUCCESSOR_STALE_SECS: i64 = 600;

/// Effective liveness for supervisor tooling (cas-e98e).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisionLiveness {
    /// Registry Active/Idle and heartbeat within [`WORKER_STALE_SECS`].
    Live,
    /// Process proves mid-turn despite lagged heartbeat or Stale registry.
    AliveHeartbeatStale,
    /// Not live for supervision (no fresh heartbeat, no process).
    NotLive,
}

impl SupervisionLiveness {
    pub fn is_live(self) -> bool {
        !matches!(self, Self::NotLive)
    }
}

/// Seconds since last heartbeat.
pub fn agent_heartbeat_age_secs(agent: &Agent) -> i64 {
    (chrono::Utc::now() - agent.last_heartbeat)
        .num_seconds()
        .max(0)
}

/// cas-3e56/cas-e98e: whether this agent still has a live harness process.
pub fn agent_process_is_alive(agent: &Agent) -> bool {
    agent_process_is_alive_with_table(agent, &RealProcessTable)
}

/// A registered verifier keeps its dispatch until it exits. Native children
/// without a recorded PID retain status-based protection; a recorded process
/// must still exist with its original fingerprint, independent of heartbeats.
/// An automatic verifier whose reviewer process has ended is not running.
pub fn verifier_is_running(agent: &Agent) -> bool {
    agent_registration_is_live(agent) && verifier_harness(agent).is_none_or(|harness| harness.running)
}

/// The reviewer process an automatic verifier is waiting on, as
/// `pid:starttime:output path`. The registration's own pid is the server that
/// waits, and a server that re-executes itself keeps its pid and start time
/// while losing the wait, so that pair cannot show the review ended.
pub const VERIFIER_HARNESS_KEY: &str = "automatic_verifier_harness";

pub struct VerifierHarness {
    pub pid: u32,
    pub running: bool,
    /// Where the reviewer writes its output.
    pub output: std::path::PathBuf,
}

pub fn verifier_harness(agent: &Agent) -> Option<VerifierHarness> {
    let mut fields = agent.metadata.get(VERIFIER_HARNESS_KEY)?.splitn(3, ':');
    let pid = fields.next()?.parse().ok()?;
    let starttime = fields.next()?.parse().ok()?;
    let output = fields.next()?.into();
    Some(VerifierHarness { pid, running: pid_matches_fingerprint(pid, starttime), output })
}

/// A registered row proves its agent alive only while its recorded process
/// still exists: a dead session re-registered as `active` is not live (GH #2074).
/// Rows without a recorded pid keep status-based protection.
pub fn agent_registration_is_live(agent: &Agent) -> bool {
    agent.is_alive()
        && (agent.pid.is_none()
            || agent_process_is_alive_with(agent, pid_alive, pid_matches_fingerprint))
}

/// Keep the OS process discovery boundary injectable across host platforms.
pub fn agent_process_is_alive_with_table(agent: &Agent, table: &dyn ProcessTable) -> bool {
    if agent_process_is_alive_with(agent, pid_alive, pid_matches_fingerprint) {
        return true;
    }
    // Retirement ends this registration's authority over its display name.
    // Only its own registered process/fingerprinted parent can still prove
    // it alive; a same-name process can belong to the next harness session.
    if agent.status == AgentStatus::Shutdown {
        return false;
    }
    find_worker_pid(table, &agent.name).is_some()
}

/// Injected-probe registered-pid check (unit tests).
///
/// The registered `pid` is checked first. cas-2a49 (GH #1143): an eagerly
/// registered row records the `cas serve` MCP child as `pid` and the harness
/// as `ppid`. When the child is dead, a live `ppid` whose start time matches
/// [`PPID_STARTTIME_KEY`] still proves the harness is
/// running; the client is restarting its MCP server, not exiting. Without
/// that fingerprint the `ppid` is never consulted, because a bare parent pid
/// can be recycled or belong to a reparenting process.
pub fn agent_process_is_alive_with(
    agent: &Agent,
    pid_alive_fn: impl Fn(u32) -> bool,
    fingerprint_matches_fn: impl Fn(u32, u64) -> bool,
) -> bool {
    let Some(pid) = agent.pid else {
        return false;
    };
    let expected_starttime = agent.pid_starttime.or_else(|| {
        agent
            .metadata
            .get(PID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok())
    });
    let registered_alive = match expected_starttime {
        Some(st) => fingerprint_matches_fn(pid, st),
        None => pid_alive_fn(pid),
    };
    registered_alive || harness_parent_is_alive(agent, fingerprint_matches_fn)
}

/// cas-2a49: whether the fingerprinted harness parent of an MCP-registered
/// row is still the same live process.
fn harness_parent_is_alive(
    agent: &Agent,
    fingerprint_matches_fn: impl Fn(u32, u64) -> bool,
) -> bool {
    let Some(ppid) = agent.ppid.filter(|&ppid| ppid > 1) else {
        return false;
    };
    agent
        .metadata
        .get(PPID_STARTTIME_KEY)
        .and_then(|s| s.parse::<u64>().ok())
        .is_some_and(|starttime| fingerprint_matches_fn(ppid, starttime))
}

/// Evaluate authoritative supervision liveness (`process_alive` injected).
pub fn evaluate_supervision_liveness_with(
    agent: &Agent,
    process_alive: bool,
    stale_secs: i64,
) -> SupervisionLiveness {
    match agent.status {
        AgentStatus::Shutdown => {
            if process_alive {
                SupervisionLiveness::AliveHeartbeatStale
            } else {
                SupervisionLiveness::NotLive
            }
        }
        AgentStatus::Stale => {
            if process_alive {
                SupervisionLiveness::AliveHeartbeatStale
            } else {
                SupervisionLiveness::NotLive
            }
        }
        AgentStatus::Active | AgentStatus::Idle => {
            let age = agent_heartbeat_age_secs(agent);
            if age < stale_secs {
                SupervisionLiveness::Live
            } else if process_alive {
                SupervisionLiveness::AliveHeartbeatStale
            } else {
                SupervisionLiveness::NotLive
            }
        }
    }
}

/// The Commander card's supervisor test: an Active or Idle registry row that
/// heartbeat within [`WORKER_STALE_SECS`], whatever its process. Anything that
/// acts on a card's offer, such as Bestow, asks the same question (cas-25ad).
pub fn supervisor_card_live(agent: &Agent) -> bool {
    evaluate_supervision_liveness_with(agent, false, WORKER_STALE_SECS).is_live()
}

/// Production path.
pub fn evaluate_supervision_liveness(agent: &Agent) -> SupervisionLiveness {
    evaluate_supervision_liveness_with(agent, agent_process_is_alive(agent), WORKER_STALE_SECS)
}

/// Whether `agent` still holds its work: a heartbeat within
/// [`RECLAIM_STALE_SECS`], or a live process however old the heartbeat is.
pub fn holds_its_work(agent: &Agent) -> bool {
    evaluate_supervision_liveness_with(agent, agent_process_is_alive(agent), RECLAIM_STALE_SECS)
        .is_live()
}

/// Whether any registry row for a visible worker name is supervision-live.
///
/// Task assignees persist the worker's display name, while `AgentStore::get`
/// is keyed by the opaque agent ID.  Keep this name-based resolution beside
/// the authoritative liveness formula so task-ownership paths cannot confuse
/// the two identities (cas-2327).
pub fn has_live_agent_named<'a>(agents: impl IntoIterator<Item = &'a Agent>, name: &str) -> bool {
    agents
        .into_iter()
        .any(|agent| agent.name == name && evaluate_supervision_liveness(agent).is_live())
}

/// Every registration of the worker `assignee` means.
///
/// A stored id means that agent and any row with its name in the same factory
/// session, so a respawn that kept the name counts and a same-name worker in
/// another session does not. A stored name can only mean every row with it.
pub fn assignee_registrations<'a>(agents: &'a [Agent], assignee: &'a str) -> impl Iterator<Item = &'a Agent> {
    let holder = agents
        .iter()
        .find(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, ""));
    agents.iter().filter(move |agent| match holder {
        Some(holder) => agent.name == holder.name && agent.factory_session == holder.factory_session,
        None => cas_types::task_assignee_matches(Some(assignee), "", &agent.name),
    })
}

/// Whether a live worker holds a task assigned to `assignee`, stored as an id or a name.
pub fn has_live_assignee(agents: &[Agent], assignee: &str) -> bool {
    assignee_registrations(agents, assignee).any(|agent| evaluate_supervision_liveness(agent).is_live())
}

/// Live factory worker for roster agreement (`worker_status` ↔ `agent_list`).
pub fn is_live_factory_worker(agent: &Agent) -> bool {
    agent.role == AgentRole::Worker && evaluate_supervision_liveness(agent).is_live()
}

/// Whether a worker pane named `name` should remain given registry agents.
///
/// cas-e98e AC3 phantom-pane rule: keep when still registering (no rows) or
/// any matching row is supervision-live; drop when every matching row is
/// non-live (dead process + stale/shutdown registry).
#[cfg(any(test, feature = "test-support"))]
pub fn should_keep_worker_pane<'a>(
    name: &str,
    agents: impl IntoIterator<Item = &'a Agent>,
) -> bool {
    should_keep_worker_pane_with_table(name, agents, &RealProcessTable)
}

/// Check pane liveness using the supplied process table.
pub fn should_keep_worker_pane_with_table<'a>(
    name: &str,
    agents: impl IntoIterator<Item = &'a Agent>,
    table: &dyn ProcessTable,
) -> bool {
    let matching: Vec<&Agent> = agents.into_iter().filter(|a| a.name == name).collect();
    if matching.is_empty() {
        return true;
    }
    matching.iter().any(|agent| {
        evaluate_supervision_liveness_with(
            agent,
            agent_process_is_alive_with_table(agent, table),
            WORKER_STALE_SECS,
        )
        .is_live()
    })
}

/// `agent_list` status token using authoritative liveness.
pub fn agent_list_status_label(agent: &Agent) -> String {
    match evaluate_supervision_liveness(agent) {
        SupervisionLiveness::Live => match agent.status {
            AgentStatus::Idle => "idle".to_string(),
            _ => "active".to_string(),
        },
        SupervisionLiveness::AliveHeartbeatStale => "active,alive-heartbeat-stale".to_string(),
        SupervisionLiveness::NotLive => format!("{}", agent.status).to_lowercase(),
    }
}

/// Minimal abstraction over the OS process table, injected so tests can
/// simulate `/proc` contents without spawning real processes. Real usage is
/// [`RealProcessTable`]; tests provide an in-memory fake. cas-f781.
pub trait ProcessTable {
    /// All PIDs currently visible in the table.
    fn pids(&self) -> Vec<u32>;
    /// Raw `/proc/<pid>/cmdline` bytes (NUL-separated argv), if readable.
    fn cmdline(&self, pid: u32) -> Option<Vec<u8>>;
    /// Raw `/proc/<pid>/environ` bytes (NUL-separated `KEY=VALUE`), if
    /// readable. Codex workers carry their identity here rather than in
    /// argv (cas-f781 investigation: the `codex` CLI has no `--agent-name`
    /// equivalent, only the `CAS_AGENT_NAME` env var).
    fn environ(&self, pid: u32) -> Option<Vec<u8>>;
}

/// Live `/proc` implementation. Linux-only, matching the existing
/// `read_pid_starttime` / fingerprint-guard gating in `daemon.rs` — other
/// platforms get an empty table. Their missing matches are unknown while a
/// tracked PID still exists; macOS kill validates that PID with libproc.
pub struct RealProcessTable;

impl ProcessTable for RealProcessTable {
    #[cfg(target_os = "linux")]
    fn pids(&self) -> Vec<u32> {
        cas_store::lane_guard::note_blocking_call(
            cas_store::lane_guard::BlockingKind::Proc,
            "/proc scan",
        );
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()))
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    fn pids(&self) -> Vec<u32> {
        Vec::new()
    }

    #[cfg(target_os = "linux")]
    fn cmdline(&self, pid: u32) -> Option<Vec<u8>> {
        std::fs::read(format!("/proc/{pid}/cmdline")).ok()
    }
    #[cfg(not(target_os = "linux"))]
    fn cmdline(&self, _pid: u32) -> Option<Vec<u8>> {
        None
    }

    #[cfg(target_os = "linux")]
    fn environ(&self, pid: u32) -> Option<Vec<u8>> {
        std::fs::read(format!("/proc/{pid}/environ")).ok()
    }
    #[cfg(not(target_os = "linux"))]
    fn environ(&self, _pid: u32) -> Option<Vec<u8>> {
        None
    }
}

/// Extract the value of a `--agent-name <value>` argument from raw
/// NUL-separated `/proc/<pid>/cmdline` bytes. Scans tokens rather than
/// assuming a fixed position so a `nice -n <N> claude ...` wrapper
/// (`maybe_wrap_with_nice`, cas-pty) doesn't shift the match.
pub fn agent_name_from_cmdline(cmdline: &[u8]) -> Option<String> {
    let tokens: Vec<&str> = cmdline
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok())
        .collect();
    tokens
        .iter()
        .position(|t| *t == "--agent-name")
        .and_then(|i| tokens.get(i + 1))
        .map(|s| s.to_string())
}

/// Extract `CAS_AGENT_NAME=<value>` from raw NUL-separated
/// `/proc/<pid>/environ` bytes — the Codex worker identity signal, since
/// Codex's argv carries no `--agent-name` flag (cas-f781 investigation).
pub fn agent_name_from_environ(environ: &[u8]) -> Option<String> {
    environ
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .find_map(|entry| {
            std::str::from_utf8(entry)
                .ok()
                .and_then(|s| s.strip_prefix("CAS_AGENT_NAME="))
                .map(|v| v.to_string())
        })
}

/// Scan the live process table for the pid whose cmdline or environ
/// identifies it as `worker_name`. This is the authoritative resolution
/// `execute_kill` / `execute_is_wedged` trust over the agent store's
/// `pid` column — that column can be overwritten by an unrelated process's
/// self-registration (cas-f781 discovery: an MCP-server child process
/// re-registers over the real `claude --agent-name <worker>` pid using its
/// own `std::process::id()`). Matching against a live process's own
/// argv/environ is a direct identity proof, unlike a stored pid that might
/// describe the wrong process entirely.
pub fn find_worker_pid<T: ProcessTable + ?Sized>(table: &T, worker_name: &str) -> Option<u32> {
    let pids = table.pids();
    // cas-a91b: argv (`--agent-name`) is only ever present on the actual
    // `claude`/leader process's OWN command line — unlike an env var, argv
    // is never copied to child processes. `CAS_AGENT_NAME`, by contrast, is
    // *inherited* by every descendant the worker spawns (its `cas serve`
    // child, git, cargo, ...), so an environ-only match is ambiguous — it
    // could be the leader or any of its children, and `ProcessTable::pids()`
    // order is unspecified. Search cmdline across ALL pids first (a global
    // pass, not interleaved per-pid); only fall back to the environ signal
    // (needed for Codex, whose argv carries no identifying flag at all) when
    // no process's own argv identifies it as this worker.
    if let Some(pid) = pids.iter().copied().find(|&pid| {
        table
            .cmdline(pid)
            .and_then(|c| agent_name_from_cmdline(&c))
            .as_deref()
            == Some(worker_name)
    }) {
        return Some(pid);
    }
    // cas-c655: among environ matches, prefer the real harness binary
    // (codex/claude/grok) over inherited descendants like `cas serve`.
    // Score all candidates and pick the highest; ties break on lowest pid
    // for determinism under unspecified `pids()` order.
    let mut best: Option<(u32, i32)> = None;
    for pid in pids {
        let Some(environ) = table.environ(pid) else {
            continue;
        };
        if agent_name_from_environ(&environ).as_deref() != Some(worker_name) {
            continue;
        }
        let score = environ_candidate_score(table.cmdline(pid).as_deref());
        match best {
            Some((_, best_score)) if score < best_score => {}
            Some((best_pid, best_score)) if score == best_score && pid >= best_pid => {}
            _ => best = Some((pid, score)),
        }
    }
    best.map(|(pid, _)| pid)
}

/// Rank an environ-matched process by how likely it is to be the actual
/// worker harness rather than a descendant that inherited `CAS_AGENT_NAME`.
/// Higher is better. Pure function of cmdline bytes so tests drive it
/// without `/proc`.
pub fn environ_candidate_score(cmdline: Option<&[u8]>) -> i32 {
    let Some(raw) = cmdline else {
        return 40;
    };
    let tokens: Vec<&str> = raw
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok())
        .collect();
    if tokens.is_empty() {
        return 40;
    }
    let joined = tokens.join(" ").to_ascii_lowercase();
    // MCP self-registration child — the cas-f781 / cas-c655 false-pid
    // source. Hard deprioritize so is-wedged doesn't report cas-serve as
    // the worker.
    if tokens.iter().any(|t| {
        let base = std::path::Path::new(t)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(t)
            .to_ascii_lowercase();
        base == "cas" || base.starts_with("cas-")
    }) && joined.contains("serve")
    {
        return 0;
    }
    // Prefer harness binaries (argv0 basename or path component).
    for t in &tokens {
        let base = std::path::Path::new(t)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(t)
            .to_ascii_lowercase();
        if base == "codex" || base.starts_with("codex-") {
            return 100;
        }
        if base == "claude" || base.starts_with("claude") {
            return 100;
        }
        if base == "grok" || base.starts_with("grok") {
            return 100;
        }
        if base == "opencode" || base.starts_with("opencode-") {
            return 100;
        }
        if base == "agy" {
            return 100;
        }
    }
    // Common tool descendants of a worker — keep above cas-serve but well
    // below the harness so a busy cargo child doesn't win when codex is
    // also visible.
    if joined.contains("cargo")
        || joined.contains("rustc")
        || joined.contains("git")
        || joined.contains("node")
        || joined.contains("python")
    {
        return 10;
    }
    50
}
