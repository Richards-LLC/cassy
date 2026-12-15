//! Process liveness and PID reuse checks for agent registration and heartbeats.

#[cfg(target_os = "macos")]
pub use crate::server_signals::read_pid_taskallinfo;
pub use crate::server_signals::{
    PID_STARTTIME_KEY, pid_alive, pid_matches_fingerprint, read_pid_starttime,
    stamp_pid_fingerprint,
};
#[cfg(target_os = "linux")]
pub use crate::server_signals::{parse_starttime_from_stat, read_pid_stat};

/// Metadata key holding the start-time fingerprint of the harness that
/// spawned an eagerly registering `cas serve` (the row's `ppid`).
///
/// cas-2a49 (GH #1143): such a row records the MCP child as `pid`. The child
/// can exit and be restarted while the harness keeps running; Claude Code
/// restarts a server that rejected its pre-initialize probe. A fingerprinted
/// live parent is the harness itself, so liveness checks consult it before
/// they declare the worker dead.
pub const PPID_STARTTIME_KEY: &str = "ppid_starttime";

/// Record [`PPID_STARTTIME_KEY`] for `ppid`, but only when that parent is
/// recognisably a harness process. A reparenting target (init, launchd, a
/// subreaper) must never vouch for a worker. An existing fingerprint is
/// cleared first, so a rebound row cannot keep a previous parent's
/// fingerprint.
pub fn stamp_harness_parent_fingerprint(
    agent: &mut crate::types::Agent,
    ppid: u32,
    is_harness_process: impl FnOnce(u32) -> bool,
) {
    agent.metadata.remove(PPID_STARTTIME_KEY);
    if ppid <= 1 || !is_harness_process(ppid) {
        return;
    }
    if let Some(starttime) = read_pid_starttime(ppid) {
        agent
            .metadata
            .insert(PPID_STARTTIME_KEY.to_string(), starttime.to_string());
    }
}

/// Outcome of the daemon's agent-liveness evaluation (EPIC cas-9508 / cas-5b1c).
///
/// Extracted from the inline `if let` stack in `send_agent_heartbeat` so the
/// branch selection (fingerprint vs pid-only vs skip) can be unit-tested
/// without a live daemon, store, or tokio runtime. The caller is responsible
/// for the side effects (`tracing` + `store.mark_stale` + `self.agent_id`
/// clear) — the helper itself is pure data.
#[derive(Debug, PartialEq, Eq)]
pub enum LivenessOutcome {
    /// Agent record has no CC pid. Legacy pre-cas-2749 cohort.
    /// Caller emits `tracing::warn!` and continues heartbeating.
    NoPidRecorded,
    /// CC client is alive. `fingerprint_checked=true` means the strict
    /// (pid+starttime) check verified the process; `false` means the
    /// caller fell back to pid-only liveness because no fingerprint
    /// was stashed at registration (pre-cas-ea46 cohort). The caller
    /// uses `cc_pid` to emit a diagnostic warn! on the pid-only path so
    /// operators can see PID-reuse protection is inactive for that agent.
    Alive {
        cc_pid: u32,
        fingerprint_checked: bool,
    },
    /// CC client is gone or PID was recycled to a different process. Caller
    /// marks agent stale, clears `self.agent_id`, and stops heartbeating.
    /// `fingerprint_checked=true` means the verdict came from the
    /// pid+starttime check; `false` means pid-only.
    Dead {
        cc_pid: u32,
        fingerprint_checked: bool,
    },
}

/// Evaluate the liveness of a Claude Code client from an agent record
/// (EPIC cas-9508 / cas-5b1c).
///
/// Selection logic:
/// - `agent.pid == None` → `NoPidRecorded` (legacy cas-2749 cohort).
/// - `agent.pid == Some(pid)` + fingerprint resolvable (see below):
///   strict (pid, starttime) check via `fingerprint_matches_fn`.
/// - `agent.pid == Some(pid)` + no/malformed fingerprint: pid-only liveness
///   via `pid_alive_fn` → `Alive { fingerprint_checked: false }` or `Dead` with
///   `fingerprint_checked=false`.
///
/// Fingerprint resolution order (cas-b157 typed promotion):
/// 1. `agent.pid_starttime: Option<u64>` — the first-class typed field.
///    Preferred because non-numeric writers cannot stomp it and a future
///    migration-forgot-to-backfill bug would surface as `None` rather
///    than as a parse-failure that silently disables the gate.
/// 2. `agent.metadata[PID_STARTTIME_KEY]` — legacy fallback, kept for
///    one release so agents registered on an older binary and revived
///    mid-flight still benefit from the strong check.
///
/// Both probe functions are injected so tests can drive the outcome matrix
/// without real syscalls — in production the caller passes `pid_alive` and
/// `pid_matches_fingerprint`.
pub fn evaluate_liveness(
    agent: &crate::types::Agent,
    pid_alive_fn: impl Fn(u32) -> bool,
    fingerprint_matches_fn: impl Fn(u32, u64) -> bool,
) -> LivenessOutcome {
    let Some(cc_pid) = agent.pid else {
        return LivenessOutcome::NoPidRecorded;
    };
    let expected_starttime = agent.pid_starttime.or_else(|| {
        // cas-b157 fallback: legacy agents registered pre-migration
        // still have their fingerprint in metadata. Drop this branch
        // after one release when the fleet has churned through the
        // shadow-write window.
        agent
            .metadata
            .get(PID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok())
    });
    match expected_starttime {
        Some(expected) => {
            if fingerprint_matches_fn(cc_pid, expected) {
                LivenessOutcome::Alive {
                    cc_pid,
                    fingerprint_checked: true,
                }
            } else {
                LivenessOutcome::Dead {
                    cc_pid,
                    fingerprint_checked: true,
                }
            }
        }
        None => {
            if pid_alive_fn(cc_pid) {
                LivenessOutcome::Alive {
                    cc_pid,
                    fingerprint_checked: false,
                }
            } else {
                LivenessOutcome::Dead {
                    cc_pid,
                    fingerprint_checked: false,
                }
            }
        }
    }
}
