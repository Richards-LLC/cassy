//! Factory daemon loop health, visible outside the daemon (cas-73b5, GH #970).
//!
//! # Why a file written by a separate thread
//!
//! The factory daemon runs every duty in one sequential loop: client input,
//! PTY output, the prompt queue, the spawn queue, merge sweeps, refreshes. Its
//! own stall scan runs inside that loop. When a pass blocked, spawn and
//! shutdown requests sat unprocessed for 30+ minutes and nothing reported it,
//! because the reporter was stuck too.
//!
//! So the loop only records progress in memory, and a plain OS thread (not a
//! task on the loop's runtime) writes that progress to
//! `.cas/factory-daemon/<session>.loop.json` every few seconds. `worker_status`
//! runs in `cas serve`, a different process, and reads the file next to the
//! oldest pending `spawn_queue` row. A wedged loop is then visible even while
//! the daemon can do nothing about it.
//!
//! Recovery goes through the same directory. `restart_spawn_queue` drops a
//! reset request. The loop applies it on its next pass. If the pass itself is
//! blocked, the watchdog thread kills hung git/gh/ssh helper processes the
//! daemon started, so the pass can finish. The supervisor's pane is never
//! touched.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A loop pass older than this is reported as wedged.
pub const LOOP_WEDGED_SECS: i64 = 60;
/// A spawn/shutdown request pending longer than this is reported as stalled.
pub const SPAWN_REQUEST_STALL_SECS: i64 = 60;
/// An in-flight spawn provisioning longer than this is called out.
pub const IN_FLIGHT_SPAWN_SLOW_SECS: i64 = 120;
/// How often the watchdog rewrites the status file.
pub const WATCHDOG_INTERVAL_SECS: u64 = 5;
/// A status file not rewritten for this long means the daemon itself is gone.
pub const STATUS_STALE_SECS: i64 = 30;
/// Unchanged health refreshes stay below the loop's 30s and mailbox's 90s stale bounds.
pub const HEALTH_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

pub struct HealthWriteCadence<K> {
    last_written: Option<(K, Instant)>,
}

impl<K> Default for HealthWriteCadence<K> {
    fn default() -> Self {
        Self { last_written: None }
    }
}

impl<K: PartialEq> HealthWriteCadence<K> {
    pub fn due(&self, key: &K, now: Instant) -> bool {
        self.last_written.as_ref().is_none_or(|(previous, at)| {
            previous != key || now.saturating_duration_since(*at) >= HEALTH_REFRESH_INTERVAL
        })
    }

    pub fn write_if_due(
        &mut self,
        key: K,
        now: Instant,
        write: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if !self.due(&key, now) {
            return Ok(());
        }
        write()?;
        self.last_written = Some((key, now));
        Ok(())
    }
}
/// How often the watchdog checks each lane's heartbeat (factory loop v2 §6.4).
pub const LANE_HEARTBEAT_MS: u64 = 250;
/// A lane that has not finished an iteration for this long is wedged, and a
/// job pending this long past its budget wedges the jobs lane. This drives
/// the TUI and `loop.json`; `worker_status` still warns at
/// [`LOOP_WEDGED_SECS`].
pub const LANE_WEDGE_MS: u64 = 1_000;
/// Over-budget step events `loop.json` keeps.
pub const SLOW_RING_CAP: usize = 32;
/// How long the TUI shows the newest over-budget step.
pub const SLOW_STATUS_SECS: u64 = 10;

/// One snapshot of the daemon loop, written by its watchdog thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonLoopStatus {
    pub pid: u32,
    pub session: String,
    /// When the watchdog wrote this snapshot.
    pub written_at: DateTime<Utc>,
    /// When the loop last completed a full pass.
    pub last_pass_at: DateTime<Utc>,
    /// The loop step running now (or last entered).
    pub phase: String,
    pub passes: u64,
    /// Spawn/shutdown actions dequeued from `spawn_queue` but not yet run.
    pub pending_spawns: usize,
    /// Worker whose worktree provisioning is in flight, and since when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight_spawn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight_started_at: Option<DateTime<Utc>>,
    /// Kernel wait channel of the loop's thread (Linux), e.g. `pipe_read`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_thread_wait: Option<String>,
    /// Helper processes the watchdog killed to unblock a wedged pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helpers_killed: Vec<String>,
    /// Outcome of the most recent spawn-queue reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reset: Option<String>,
    /// Pass latency since the previous snapshot (GH #1165), measured from the
    /// top of a pass to its end, excluding the idle sleep. `None` when no
    /// pass completed in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_pass_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_pass_ms: Option<u64>,
    /// Passes in the window, and how many took 100 ms or longer.
    #[serde(default)]
    pub window_passes: u64,
    #[serde(default)]
    pub passes_over_100ms: u64,
    /// Per-phase latency since the previous snapshot (cas-ee9ab), keyed by
    /// phase name. A slow pass is attributed to the phase that spent it;
    /// the single `phase` field above only says where the loop is now.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub phase_latency: std::collections::BTreeMap<String, PhaseLatency>,
    /// The last [`SLOW_RING_CAP`] steps that ran over their budget, oldest
    /// first (cas-6931).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slow_steps: Vec<SlowStepEvent>,
    /// The lane wedged now, if any (cas-6931).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wedge: Option<LaneWedge>,
    /// Occupancy of each job lane (`read`, `write`, `blocking`, `external`)
    /// as the job framework (cas-1240) reports it, once the daemon runs one.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub job_lanes: std::collections::BTreeMap<String, JobLaneHealth>,
    /// Blocking calls made on the io or control lane so far (factory loop v2
    /// §6.6, report mode), and the call sites that made them.
    #[serde(default)]
    pub lane_violations: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_violation_sites: Vec<String>,
    /// TUI frames sent in the window, by cause (`input`, `layout`,
    /// `output_focused`, `output_unfocused`; cas-77f39, GH #1210). Frames per
    /// second are their sum × 1000 / `frame_window_ms`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub frames: std::collections::BTreeMap<String, u64>,
    /// Further causes carried by those frames instead of drawing their own.
    #[serde(default)]
    pub frames_coalesced: u64,
    /// Median bytes of one frame in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_bytes_p50: Option<u64>,
    /// Length of the frame window, in milliseconds.
    #[serde(default)]
    pub frame_window_ms: u64,
    /// TUI frames per second over the window, to one decimal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames_per_s: Option<f64>,
    /// Commander (WebSocket) clients connected to the daemon when this
    /// snapshot was written (GH #1196). Operator turns reach a device only
    /// through one, so `Some(0)` lets a send say so at once. `None` in older
    /// files: unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commander_clients: Option<u64>,
}

/// One job lane's occupancy (factory loop v2 §4.2, §6.5).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLaneHealth {
    /// Jobs waiting, on the queue or behind a busy key.
    pub queued: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_queued_ms: Option<u64>,
    /// Critical jobs waiting; never dropped, so their age is the metric.
    pub critical_backlog: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_critical_ms: Option<u64>,
    pub dropped_refresh: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<RunningJobHealth>,
}

/// The job a lane is running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningJobHealth {
    pub kind: String,
    pub key: String,
    /// How long the job itself has run; zero while it waits for the writer.
    pub age_ms: u64,
    pub budget_ms: u64,
    pub waiting_for_writer: bool,
    pub writer_wait_ms: u64,
}

/// One step that ran over its budget (factory loop v2 §6.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlowStepEvent {
    pub lane: String,
    pub step: String,
    pub elapsed_ms: u64,
    pub budget_ms: u64,
    pub at: DateTime<Utc>,
}

/// A wedged lane (factory loop v2 §6.4): the step it is stuck in, for how
/// long, and the loop thread's kernel wait channel when the lane is the loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWedge {
    pub lane: String,
    pub step: String,
    pub duration_ms: u64,
    pub detected_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wchan: Option<String>,
}

/// Latency of one loop phase over a status window (cas-ee9ab).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseLatency {
    /// Times the phase ran in the window.
    #[serde(default)]
    pub entries: u64,
    /// Longest single run of the phase, in milliseconds.
    #[serde(default)]
    pub max_ms: u64,
    /// Runs that took 100 ms or longer.
    #[serde(default)]
    pub over_100ms: u64,
}

/// A supervisor's request to restart the spawn queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnQueueResetRequest {
    pub requested_at: DateTime<Utc>,
    pub requester: String,
}

/// The oldest spawn/shutdown request still waiting to be dequeued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSpawnRequest {
    pub id: i64,
    pub action: String,
    pub created_at: DateTime<Utc>,
}

fn health_dir(cas_dir: &Path) -> PathBuf {
    cas_dir.join("factory-daemon")
}

/// Session names become file names; keep them to a safe alphabet.
fn file_stem(session: &str) -> String {
    session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn status_path(cas_dir: &Path, session: &str) -> PathBuf {
    health_dir(cas_dir).join(format!("{}.loop.json", file_stem(session)))
}

pub fn reset_request_path(cas_dir: &Path, session: &str) -> PathBuf {
    health_dir(cas_dir).join(format!("{}.reset.json", file_stem(session)))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    crate::footprint_watchdog::note_write();
    std::fs::rename(&tmp, path)
}

pub fn write_status(cas_dir: &Path, status: &DaemonLoopStatus) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(status).map_err(std::io::Error::other)?;
    write_atomic(&status_path(cas_dir, &status.session), &bytes)
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MirrorAttachment {
    pub name: String,
    pub transcript: PathBuf,
    pub agy_session: Option<String>,
}

/// Only a successful mirror scan can tell hook and MCP processes that a
/// pane is attached. A stale daemon or a removed transcript cannot promise
/// delivery. Publish changes immediately and refresh on the health cadence.
#[derive(Default)]
pub struct CommanderMirror(HealthWriteCadence<Option<MirrorAttachment>>);

impl CommanderMirror {
    fn path(root: &Path, session: &str) -> PathBuf {
        health_dir(root).join(format!("{}.mirror.json", file_stem(session)))
    }

    pub fn publish(
        &mut self,
        root: &Path,
        session: &str,
        attached: Option<MirrorAttachment>,
    ) -> std::io::Result<()> {
        self.0.write_if_due(attached.clone(), Instant::now(), || {
            let path = Self::path(root, session);
            let Some(attachment) = attached else {
                return match std::fs::remove_file(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    result => result,
                };
            };
            let data = (session, attachment, std::process::id(), Utc::now());
            write_atomic(&path, &serde_json::to_vec(&data).map_err(std::io::Error::other)?)
        })
    }

    pub fn attached(root: &Path, session: &str, target: &str) -> bool {
        let Ok(bytes) = std::fs::read(Self::path(root, session)) else { return false };
        let Ok((scope, attachment, pid, at)) =
            serde_json::from_slice::<(String, MirrorAttachment, u32, DateTime<Utc>)>(&bytes)
        else { return false };
        scope == session && (target == "supervisor" || target == attachment.name)
            && (0..STATUS_STALE_SECS).contains(&(Utc::now() - at).num_seconds())
            && cas_runtime::process_liveness::pid_alive(pid)
            // PreInvocation can record a new conversation and drain mail
            // before the daemon sees /clear. The previous log still exists.
            && match attachment.agy_session {
                Some(id) => cas_pty::agy_state_dir()
                    .and_then(|dir| cas_pty::agy_transcript_in(&dir, &id))
                    .is_some_and(|current| current == attachment.transcript),
                None => attachment.transcript.is_file(),
            }
    }
}

pub fn status_write_key(status: &DaemonLoopStatus) -> DaemonLoopStatus {
    // Clock and latency changes refresh on the cadence; retain them in the file.
    let mut key = status.clone();
    key.written_at = DateTime::UNIX_EPOCH;
    key.last_pass_at = DateTime::UNIX_EPOCH;
    key.passes = 0;
    key.max_pass_ms = None;
    key.p99_pass_ms = None;
    key.window_passes = 0;
    key.passes_over_100ms = 0;
    key.phase_latency.clear();
    key.frames.clear();
    key.frames_coalesced = 0;
    key.frame_bytes_p50 = None;
    key.frame_window_ms = 0;
    key.frames_per_s = None;
    if let Some(wedge) = &mut key.wedge {
        wedge.duration_ms = 0;
    }
    for lane in key.job_lanes.values_mut() {
        lane.oldest_queued_ms = None;
        lane.oldest_critical_ms = None;
        if let Some(job) = &mut lane.running {
            job.age_ms = 0;
            job.writer_wait_ms = 0;
        }
    }
    key
}

pub fn read_status(cas_dir: &Path, session: &str) -> Option<DaemonLoopStatus> {
    let bytes = std::fs::read(status_path(cas_dir, session)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Record a reset request for the daemon of `session`. A newer request
/// replaces an unapplied older one.
pub fn request_reset(cas_dir: &Path, session: &str, requester: &str) -> std::io::Result<()> {
    let request = SpawnQueueResetRequest {
        requested_at: Utc::now(),
        requester: requester.to_string(),
    };
    let bytes = serde_json::to_vec_pretty(&request).map_err(std::io::Error::other)?;
    write_atomic(&reset_request_path(cas_dir, session), &bytes)
}

/// The pending reset request, without consuming it.
pub fn pending_reset(cas_dir: &Path, session: &str) -> Option<SpawnQueueResetRequest> {
    let bytes = std::fs::read(reset_request_path(cas_dir, session)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Consume the pending reset request. An unreadable file is removed too, so a
/// corrupt request cannot re-trigger on every pass.
pub fn take_reset(cas_dir: &Path, session: &str) -> Option<SpawnQueueResetRequest> {
    let path = reset_request_path(cas_dir, session);
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice(&bytes)
        .ok()
        .or(Some(SpawnQueueResetRequest {
            requested_at: Utc::now(),
            requester: "unreadable request".to_string(),
        }))
}

/// A supervisor's `factory action=restart_supervisor` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorRestartRequest {
    pub requested_at: DateTime<Utc>,
    pub requester: String,
}

/// A restart request older than this is dropped. The daemon normally reads it
/// within a second; ending a session long after it asked would surprise it.
pub const SUPERVISOR_RESTART_REQUEST_TTL_SECS: i64 = 60;

pub fn supervisor_restart_path(cas_dir: &Path, session: &str) -> PathBuf {
    health_dir(cas_dir).join(format!("{}.supervisor-restart.json", file_stem(session)))
}

/// Record a restart request for the daemon of `session`. This is a file rather
/// than a spawn-queue row because an older daemon reads an unknown queue action
/// as a spawn; it ignores this file.
pub fn request_supervisor_restart(cas_dir: &Path, session: &str, requester: &str) -> std::io::Result<()> {
    let request = SupervisorRestartRequest {
        requested_at: Utc::now(),
        requester: requester.to_string(),
    };
    let bytes = serde_json::to_vec_pretty(&request).map_err(std::io::Error::other)?;
    write_atomic(&supervisor_restart_path(cas_dir, session), &bytes)
}

/// Consume the pending restart request. This ends a live supervisor, so unlike
/// [`take_reset`] an unreadable or expired request is removed without acting.
pub fn take_supervisor_restart(cas_dir: &Path, session: &str, now: DateTime<Utc>) -> Option<SupervisorRestartRequest> {
    let path = supervisor_restart_path(cas_dir, session);
    let bytes = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_slice::<SupervisorRestartRequest>(&bytes).ok().filter(|request| {
        now.signed_duration_since(request.requested_at).num_seconds() < SUPERVISOR_RESTART_REQUEST_TTL_SECS
    })
}

/// The recovery instruction every warning ends with.
pub const RESTART_HINT: &str = "Recover without restarting the session: \
     `factory action=restart_spawn_queue`.";

/// Warnings for `worker_status`, or `None` when the spawn queue is healthy.
///
/// `pending` is this session's `spawn_queue` rows still waiting to be
/// dequeued, oldest first. `status` is the daemon's latest loop snapshot.
pub fn spawn_queue_health_warnings(
    now: DateTime<Utc>,
    pending: &[PendingSpawnRequest],
    status: Option<&DaemonLoopStatus>,
) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(status) = status {
        let written_age = now.signed_duration_since(status.written_at).num_seconds();
        let pass_age = now.signed_duration_since(status.last_pass_at).num_seconds();
        if written_age > STATUS_STALE_SECS {
            lines.push(format!(
                "⚠ FACTORY DAEMON SILENT: its loop watchdog (pid {}) last reported {}s ago; \
                 the daemon may have exited.",
                status.pid, written_age
            ));
        } else if pass_age > LOOP_WEDGED_SECS {
            let wait = status
                .loop_thread_wait
                .as_deref()
                .map(|wait| format!(", thread waiting in {wait}"))
                .unwrap_or_default();
            lines.push(format!(
                "⚠ FACTORY DAEMON LOOP WEDGED: no completed pass for {}s; stuck in phase \
                 '{}' (pid {}{}). Spawn, shutdown and message delivery are not being processed.",
                pass_age, status.phase, status.pid, wait
            ));
        }
        if status.pending_spawns > 0 && pass_age > LOOP_WEDGED_SECS {
            lines.push(format!(
                "  {} dequeued spawn/shutdown action(s) are waiting inside the daemon.",
                status.pending_spawns
            ));
        }
        if let (Some(worker), Some(started)) = (
            status.in_flight_spawn.as_deref(),
            status.in_flight_started_at,
        ) {
            let age = now.signed_duration_since(started).num_seconds();
            if age > IN_FLIGHT_SPAWN_SLOW_SECS {
                lines.push(format!(
                    "⚠ SPAWN IN FLIGHT FOR {age}s: worktree provisioning for '{worker}' has not \
                     finished; queued spawns wait behind it."
                ));
            }
        }
        if !status.helpers_killed.is_empty() {
            lines.push(format!(
                "  Watchdog killed hung helper process(es) to unblock the loop: {}.",
                status.helpers_killed.join(", ")
            ));
        }
    }
    if let Some(oldest) = pending.first() {
        let age = now.signed_duration_since(oldest.created_at).num_seconds();
        if age > SPAWN_REQUEST_STALL_SECS {
            lines.push(format!(
                "⚠ SPAWN QUEUE STALLED: {} request(s) not dequeued; oldest #{} ({}) queued {}s ago.",
                pending.len(),
                oldest.id,
                oldest.action,
                age
            ));
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.push(format!("  {RESTART_HINT}"));
    if let Some(reset) = status.and_then(|status| status.last_reset.as_deref()) {
        lines.push(format!("  Last reset: {reset}"));
    }
    Some(lines.join("\n"))
}

/// This session's pending spawn-queue rows, oldest first. Rows scoped to
/// another session belong to another daemon and are left out; unscoped legacy
/// rows can be drained by any daemon, so they count.
pub fn pending_requests_for_session(cas_dir: &Path, session: &str) -> Vec<PendingSpawnRequest> {
    let Ok(queue) = crate::store::open_spawn_queue_store(cas_dir) else {
        return Vec::new();
    };
    queue
        .peek(50)
        .unwrap_or_default()
        .into_iter()
        .filter(|request| {
            request
                .factory_session
                .as_deref()
                .is_none_or(|owner| owner == session)
        })
        .map(|request| PendingSpawnRequest {
            id: request.id,
            action: request.action.as_str().to_string(),
            created_at: request.created_at,
        })
        .collect()
}

/// The `worker_status` section for `session`, or empty when healthy.
pub fn worker_status_section(cas_dir: &Path, session: &str) -> String {
    let pending = pending_requests_for_session(cas_dir, session);
    let status = read_status(cas_dir, session);
    spawn_queue_health_warnings(Utc::now(), &pending, status.as_ref())
        .map(|warnings| format!("{warnings}\n\n"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-b492: only a fresh, readable request may end a live supervisor.
    #[test]
    fn supervisor_restart_acts_only_on_a_fresh_readable_request() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        request_supervisor_restart(dir.path(), "s", "sup").unwrap();
        assert_eq!(take_supervisor_restart(dir.path(), "s", now).unwrap().requester, "sup");
        assert!(take_supervisor_restart(dir.path(), "s", now).is_none(), "consumed once");

        request_supervisor_restart(dir.path(), "s", "sup").unwrap();
        let later = now + chrono::Duration::seconds(SUPERVISOR_RESTART_REQUEST_TTL_SECS + 1);
        assert!(take_supervisor_restart(dir.path(), "s", later).is_none(), "expired");

        std::fs::write(supervisor_restart_path(dir.path(), "s"), b"not json").unwrap();
        assert!(take_supervisor_restart(dir.path(), "s", now).is_none(), "unreadable");
        assert!(!supervisor_restart_path(dir.path(), "s").exists(), "never re-read");
    }

    fn status(now: DateTime<Utc>, pass_age: i64) -> DaemonLoopStatus {
        DaemonLoopStatus {
            pid: 4242,
            session: "cas-src-test".to_string(),
            written_at: now,
            last_pass_at: now - chrono::Duration::seconds(pass_age),
            phase: "refresh".to_string(),
            passes: 10,
            pending_spawns: 0,
            in_flight_spawn: None,
            in_flight_started_at: None,
            loop_thread_wait: None,
            helpers_killed: Vec::new(),
            last_reset: None,
            max_pass_ms: None,
            p99_pass_ms: None,
            window_passes: 0,
            passes_over_100ms: 0,
            phase_latency: Default::default(),
            slow_steps: Vec::new(),
            wedge: None,
            job_lanes: Default::default(),
            lane_violations: 0,
            lane_violation_sites: Vec::new(),
            frames: Default::default(),
            frames_coalesced: 0,
            frame_bytes_p50: None,
            frame_window_ms: 0,
            frames_per_s: None,
            commander_clients: None,
        }
    }

    #[test]
    fn a_healthy_loop_and_a_fresh_queue_add_nothing() {
        let now = Utc::now();
        let pending = [PendingSpawnRequest {
            id: 1,
            action: "spawn".into(),
            created_at: now - chrono::Duration::seconds(2),
        }];
        assert_eq!(
            spawn_queue_health_warnings(now, &pending, Some(&status(now, 1))),
            None
        );
        assert_eq!(spawn_queue_health_warnings(now, &[], None), None);
    }

    #[test]
    fn a_wedged_loop_names_its_phase_the_oldest_request_and_the_recovery() {
        let now = Utc::now();
        let mut wedged = status(now, 1_900);
        wedged.pending_spawns = 2;
        wedged.loop_thread_wait = Some("pipe_read".into());
        let pending = [
            PendingSpawnRequest {
                id: 2204,
                action: "shutdown".into(),
                created_at: now - chrono::Duration::seconds(1_850),
            },
            PendingSpawnRequest {
                id: 2205,
                action: "spawn".into(),
                created_at: now - chrono::Duration::seconds(30),
            },
        ];
        let text = spawn_queue_health_warnings(now, &pending, Some(&wedged)).unwrap();

        assert!(text.contains("restart_spawn_queue"), "{text}");
    }

    #[test]
    fn a_silent_daemon_and_a_slow_spawn_are_reported() {
        let now = Utc::now();
        let mut silent = status(now, 5);
        silent.written_at = now - chrono::Duration::seconds(300);
        let text = spawn_queue_health_warnings(now, &[], Some(&silent)).unwrap();

        let mut slow = status(now, 1);
        slow.in_flight_spawn = Some("vivid-finch-91".into());
        slow.in_flight_started_at = Some(now - chrono::Duration::seconds(400));
        let text = spawn_queue_health_warnings(now, &[], Some(&slow)).unwrap();
    }

    #[test]
    fn status_and_reset_requests_round_trip_through_the_session_directory() {
        let temp = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let snapshot = status(now, 1);
        write_status(temp.path(), &snapshot).unwrap();
        assert_eq!(read_status(temp.path(), "cas-src-test"), Some(snapshot));

        assert!(take_reset(temp.path(), "cas-src-test").is_none());
        request_reset(temp.path(), "cas-src-test", "supervisor-1").unwrap();
        assert_eq!(
            pending_reset(temp.path(), "cas-src-test")
                .unwrap()
                .requester,
            "supervisor-1"
        );
        assert_eq!(
            take_reset(temp.path(), "cas-src-test").unwrap().requester,
            "supervisor-1"
        );
        assert!(pending_reset(temp.path(), "cas-src-test").is_none());
    }
}
