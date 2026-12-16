//! Durable ownership records for factory worker process groups.
//!
//! Worker panes are spawned through `portable_pty`, which calls `setsid(2)` in
//! the child. The pane child is therefore both the session leader and process
//! group leader. Recording that PGID lets exact factory teardown paths kill
//! descendants which have outlived the interactive harness, and lets GC report
//! groups left behind by an abruptly-dead factory daemon.

use cas_runtime::process_liveness;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROCESS_GROUP_DIR: &str = "factory-process-groups";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedProcessGroup {
    pub worker_name: String,
    pub factory_session: String,
    pub pgid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_starttime: Option<u64>,
    /// cas-99f5 (GH #86): the worker's cgroup v2 scope, when the host provides
    /// a writable delegated tree. This is the only containment tier that
    /// reaches descendants which left the process group via `setsid` (Node's
    /// `detached: true`). Absent on hosts without cgroup v2 delegation and on
    /// records written before this field existed — both degrade to PGID-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<PathBuf>,
    pub recorded_at: DateTime<Utc>,
}

impl crate::factory_target_cache::ProcessGroup for TrackedProcessGroup {
    fn worker_name(&self) -> &str {
        &self.worker_name
    }

    fn may_be_live(&self) -> bool {
        may_be_live(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReapOutcome {
    Reaped,
    AlreadyGone,
    FingerprintMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupIdentity {
    Original,
    Gone,
    FingerprintMismatch,
    Unverifiable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGroupStatus {
    Live,
    Gone,
    FingerprintMismatch,
    Unverifiable,
}

fn registry_dir(cas_root: &Path) -> PathBuf {
    cas_root.join(PROCESS_GROUP_DIR)
}

fn record_path(cas_root: &Path, pgid: u32) -> PathBuf {
    registry_dir(cas_root).join(format!("{pgid}.json"))
}

/// Persist ownership immediately after a worker pane is spawned.
/// Persist ownership, recording a cgroup scope the caller has already placed
/// the worker into.
///
/// The scope is passed in rather than created here on purpose: writing a pid
/// into `cgroup.procs` moves a live process, which is far too consequential to
/// hide inside a registry write. [`contain_worker`] is the one place that
/// performs it.
///
/// Production always goes through [`track_contained`] so containment and the
/// record that describes it are established together; this uncontained form
/// remains for tests that only exercise the registry.
#[cfg(any(test, feature = "test-support"))]
pub fn track(
    cas_root: &Path,
    worker_name: &str,
    factory_session: &str,
    pgid: u32,
) -> io::Result<TrackedProcessGroup> {
    track_contained(cas_root, worker_name, factory_session, pgid, None)
}

/// cas-99f5 (GH #86): put a freshly spawned worker in its own cgroup.
///
/// Called immediately after spawn, long before the worker CLI can launch a dev
/// server: cgroup membership is inherited at fork, so everything the worker
/// starts from here on is contained, including descendants that later call
/// `setsid` and leave the process group.
///
/// Returns `None` when the host has no writable cgroup v2 delegation, which is
/// a normal, logged outcome — process-group containment remains the floor.
pub fn contain_worker(
    worker_name: &str,
    factory_session: &str,
    pgid: u32,
) -> Option<PathBuf> {
    let dir = super::cgroup::create_scope(factory_session, worker_name)?;
    match super::cgroup::add_pid(&dir, pgid) {
        Ok(()) => {
            tracing::info!(
                worker = %worker_name,
                pgid,
                cgroup = %dir.display(),
                "cas-99f5: worker contained in cgroup scope"
            );
            Some(dir)
        }
        Err(error) => {
            tracing::warn!(
                worker = %worker_name,
                pgid,
                cgroup = %dir.display(),
                error = %error,
                "cas-99f5: could not join worker cgroup scope; \
                 falling back to process-group containment"
            );
            super::cgroup::remove_scope(&dir);
            None
        }
    }
}

pub fn track_contained(
    cas_root: &Path,
    worker_name: &str,
    factory_session: &str,
    pgid: u32,
    cgroup: Option<PathBuf>,
) -> io::Result<TrackedProcessGroup> {
    let record = TrackedProcessGroup {
        worker_name: worker_name.to_string(),
        factory_session: factory_session.to_string(),
        pgid,
        pid_starttime: process_liveness::read_pid_starttime(pgid),
        cgroup,
        recorded_at: Utc::now(),
    };
    let dir = registry_dir(cas_root);
    fs::create_dir_all(&dir)?;
    let path = record_path(cas_root, pgid);
    let tmp = dir.join(format!(".{pgid}.{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(&record)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, &path)?;
    Ok(record)
}

pub fn untrack(cas_root: &Path, pgid: u32) -> io::Result<()> {
    let path = record_path(cas_root, pgid);
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn list(cas_root: &Path) -> io::Result<Vec<TrackedProcessGroup>> {
    let dir = registry_dir(cas_root);
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut records = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if entry.path().extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path()) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<TrackedProcessGroup>(&bytes) else {
            continue;
        };
        records.push(record);
    }
    records.sort_by_key(|record| record.pgid);
    Ok(records)
}

/// True only while the original process group still owns this PGID.
///
/// The `/proc` starttime check prevents a stale record from targeting an
/// unrelated process after PID reuse. If the original leader has already been
/// reaped but descendants remain, Linux keeps the PGID allocated to that
/// leaderless group; a `/proc` pgrp scan recognizes that safe-to-reap state.
pub fn is_live(record: &TrackedProcessGroup) -> bool {
    group_identity(record) == GroupIdentity::Original
}

pub fn status(record: &TrackedProcessGroup) -> ProcessGroupStatus {
    match group_identity(record) {
        GroupIdentity::Original => ProcessGroupStatus::Live,
        GroupIdentity::Gone => ProcessGroupStatus::Gone,
        GroupIdentity::FingerprintMismatch => ProcessGroupStatus::FingerprintMismatch,
        GroupIdentity::Unverifiable => ProcessGroupStatus::Unverifiable,
    }
}

pub fn may_be_live(record: &TrackedProcessGroup) -> bool {
    match status(record) {
        ProcessGroupStatus::Live => true,
        ProcessGroupStatus::Gone | ProcessGroupStatus::FingerprintMismatch => false,
        ProcessGroupStatus::Unverifiable => {
            #[cfg(unix)]
            if let Ok(pgid) = libc::pid_t::try_from(record.pgid)
                && pgid > 1
                && unsafe { libc::killpg(pgid, 0) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return false;
            }
            true
        }
    }
}

fn group_identity(record: &TrackedProcessGroup) -> GroupIdentity {
    #[cfg(target_os = "linux")]
    {
        let Some(expected) = record.pid_starttime else {
            return GroupIdentity::Unverifiable;
        };
        return match process_liveness::read_pid_starttime(record.pgid) {
            Some(actual) if actual == expected => {
                let leader_is_zombie = process_state_and_group(record.pgid)
                    .is_some_and(|(state, _)| state == 'Z');
                if leader_is_zombie && !process_group_has_live_members(record.pgid) {
                    GroupIdentity::Gone
                } else {
                    GroupIdentity::Original
                }
            }
            Some(_) => GroupIdentity::FingerprintMismatch,
            None if process_group_has_live_members(record.pgid) => GroupIdentity::Original,
            None => GroupIdentity::Gone,
        };
    }

    #[cfg(target_os = "macos")]
    {
        let Some(expected) = record.pid_starttime else {
            return GroupIdentity::Unverifiable;
        };
        let Some(actual_starttime) = process_liveness::read_pid_starttime(record.pgid) else {
            return if process_liveness::pid_alive(record.pgid) {
                GroupIdentity::Unverifiable
            } else if macos_process_group_has_members(record.pgid) {
                // As on Linux, a leaderless group cannot acquire a new leader
                // with the same PGID while those original members remain.
                GroupIdentity::Original
            } else {
                GroupIdentity::Gone
            };
        };
        if actual_starttime != expected {
            return GroupIdentity::FingerprintMismatch;
        }
        // SAFETY: getpgid is a read-only process-table query. Both the start
        // timestamp and process-group relationship must still match.
        let actual_pgid = unsafe { libc::getpgid(record.pgid as libc::pid_t) };
        if actual_pgid == record.pgid as libc::pid_t {
            GroupIdentity::Original
        } else {
            GroupIdentity::Gone
        }
    }

    #[cfg(all(
        unix,
        not(any(target_os = "linux", target_os = "macos"))
    ))]
    {
        // No stable, supported process-start fingerprint is available here.
        // Destructive cleanup must fail closed instead of trusting a recycled
        // numeric PGID. We also preserve the record when the original leader
        // appears gone because this platform has no supported group-member
        // probe to prove that descendants are gone too.
        GroupIdentity::Unverifiable
    }

    #[cfg(not(unix))]
    {
        if process_liveness::pid_alive(record.pgid) {
            GroupIdentity::Original
        } else {
            GroupIdentity::Gone
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_process_group_has_members(pgid: u32) -> bool {
    let mut pids = [0 as libc::pid_t; 64];
    // SAFETY: proc_listpgrppids writes at most `size_of_val(pids)` bytes into
    // the supplied stack buffer and does not retain the pointer.
    let written = unsafe {
        libc::proc_listpgrppids(
            pgid as libc::pid_t,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(&pids) as libc::c_int,
        )
    };
    written > 0 && pids.iter().any(|pid| *pid > 0)
}

#[cfg(target_os = "linux")]
fn process_group_has_live_members(pgid: u32) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            return false;
        };
        process_state_and_group(pid).is_some_and(|(state, group)| state != 'Z' && group == pgid)
    })
}

#[cfg(target_os = "linux")]
fn process_state_and_group(pid: u32) -> Option<(char, u32)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    process_state_and_group_from_stat(&stat)
}

#[cfg(target_os = "linux")]
fn process_state_and_group_from_stat(stat: &str) -> Option<(char, u32)> {
    let after_comm = stat.rsplit_once(')')?.1.trim_start();
    // Fields after comm begin with: state (3), ppid (4), pgrp (5).
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?.chars().next()?;
    fields.next()?;
    let pgid = fields.next()?.parse().ok()?;
    Some((state, pgid))
}

pub fn age(record: &TrackedProcessGroup) -> Duration {
    (Utc::now() - record.recorded_at)
        .to_std()
        .unwrap_or_default()
}

/// cas-99f5 (GH #86): kill and remove a worker's cgroup scope, logging every
/// process it reaped (pid, comm, listening ports).
///
/// Safe to call on every teardown path and on records that predate cgroup
/// containment — a record without a scope, or a scope already gone, is a no-op.
pub fn reap_cgroup_scope(record: &TrackedProcessGroup) {
    let Some(ref dir) = record.cgroup else {
        return;
    };
    match super::cgroup::kill_scope(dir) {
        Ok(reaped) => {
            if !reaped.is_empty() {
                tracing::info!(
                    worker = %record.worker_name,
                    factory_session = %record.factory_session,
                    pgid = record.pgid,
                    cgroup = %dir.display(),
                    reaped = %super::cgroup::describe_reaped(&reaped),
                    "cas-99f5: worker teardown reaped contained processes"
                );
            }
            super::cgroup::remove_scope(dir);
        }
        Err(error) => tracing::warn!(
            worker = %record.worker_name,
            cgroup = %dir.display(),
            error = %error,
            "cas-99f5: worker cgroup teardown failed; \
             process-group containment still applies"
        ),
    }
}

/// Reclaim one fingerprint-matched orphan process group.
pub async fn reap(
    cas_root: &Path,
    record: &TrackedProcessGroup,
) -> io::Result<ReapOutcome> {
    if let Some(outcome) = reap_signal(cas_root, record)? {
        return Ok(outcome);
    }
    for _ in 0..REAP_POLLS {
        if let Some(outcome) = reap_poll(cas_root, record)? {
            return Ok(outcome);
        }
        tokio::time::sleep(REAP_POLL_INTERVAL).await;
    }
    Err(reap_survived(record))
}

/// cas-58a3: [`reap`] for a thread with no async runtime (a daemon job
/// lane). The same signal and the same bounded wait, with a thread sleep.
pub fn reap_blocking(cas_root: &Path, record: &TrackedProcessGroup) -> io::Result<ReapOutcome> {
    if let Some(outcome) = reap_signal(cas_root, record)? {
        return Ok(outcome);
    }
    for _ in 0..REAP_POLLS {
        if let Some(outcome) = reap_poll(cas_root, record)? {
            return Ok(outcome);
        }
        std::thread::sleep(REAP_POLL_INTERVAL);
    }
    Err(reap_survived(record))
}

const REAP_POLLS: usize = 20;
const REAP_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Kill the cgroup and signal the group. `Some` when the reap is already
/// decided without waiting.
fn reap_signal(cas_root: &Path, record: &TrackedProcessGroup) -> io::Result<Option<ReapOutcome>> {
    // cas-99f5 (GH #86): kill the cgroup FIRST, before any process-group
    // identity check can short-circuit.
    //
    // Ordering is load-bearing. A worker whose CLI has already exited reads as
    // `Gone` below and returns early — but that is precisely the state in which
    // an escaped `npm run dev` is still holding port 5173. The cgroup contains
    // only processes this factory put there, so killing it is safe even when
    // the PGID is unverifiable or has been recycled onto an unrelated process.
    reap_cgroup_scope(record);

    match group_identity(record) {
        GroupIdentity::Original => {}
        GroupIdentity::Gone => {
            untrack(cas_root, record.pgid)?;
            return Ok(Some(ReapOutcome::AlreadyGone));
        }
        GroupIdentity::FingerprintMismatch => {
            untrack(cas_root, record.pgid)?;
            return Ok(Some(ReapOutcome::FingerprintMismatch));
        }
        GroupIdentity::Unverifiable => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to signal process group {}: durable process identity cannot be verified",
                    record.pgid
                ),
            ));
        }
    }

    #[cfg(unix)]
    {
        // SAFETY: the PGID was resolved from a durable, starttime-fingerprinted
        // factory record and revalidated immediately above.
        let rc = unsafe { libc::killpg(record.pgid as libc::pid_t, libc::SIGKILL) };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
    }

    #[cfg(not(unix))]
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "process-group cleanup requires Unix",
        ));
    }

    Ok(None)
}

/// One wait check after the signal: the group is gone (and untracked).
fn reap_poll(cas_root: &Path, record: &TrackedProcessGroup) -> io::Result<Option<ReapOutcome>> {
    if is_live(record) {
        return Ok(None);
    }
    untrack(cas_root, record.pgid)?;
    Ok(Some(ReapOutcome::Reaped))
}

fn reap_survived(record: &TrackedProcessGroup) -> io::Error {
    io::Error::other(format!(
        "process group {} still exists after SIGKILL",
        record.pgid
    ))
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    // app-test #[test]
    pub fn track_round_trips_and_untrack_is_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let record = track(temp.path(), "worker-a", "factory-a", std::process::id()).unwrap();
        let listed = list(temp.path()).unwrap();
        assert_eq!(listed, vec![record.clone()]);

        untrack(temp.path(), record.pgid).unwrap();
        untrack(temp.path(), record.pgid).unwrap();
        assert!(list(temp.path()).unwrap().is_empty());
    }

    // -----------------------------------------------------------------------
    // cas-99f5 (GH #86): containment must survive a descendant that leaves the
    // process group, on every teardown path.
    // -----------------------------------------------------------------------

    /// Records written before cgroup containment existed must still load and
    /// tear down — the field is optional, and its absence means PGID-only.
    // app-test #[test]
    pub fn records_without_a_cgroup_still_load_and_reap() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = r#"{
            "worker_name": "legacy-worker",
            "factory_session": "legacy-session",
            "pgid": 4242,
            "recorded_at": "2026-08-04T21:19:44Z"
        }"#;
        let record: TrackedProcessGroup = serde_json::from_str(legacy).unwrap();

        assert_eq!(record.cgroup, None);
        assert_eq!(record.worker_name, "legacy-worker");
        // No scope to kill: a no-op, never an error.
        reap_cgroup_scope(&record);
        let _ = temp;
    }

    /// The crash path's exact shape: the worker CLI is already dead, so the
    /// process group reads as `Gone` — but a dev server it detached is still
    /// alive and holding a port. Teardown must reap it anyway.
    /// cas-f9d5: a factory-session label unique to this test process and
    /// call, for tests that create a real scope in the host's shared delegated
    /// cgroup tree. Concurrent suites run in separate processes, so the pid
    /// separates them; the counter separates calls within one process.
    fn hermetic_scope_session(label: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        format!(
            "{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// cas-f9d5: the shared-scope hazard, modelled without a real cgroup.
    /// Two suites that create the same scope name adopt one scope, so the
    /// first teardown reaps the other suite's live leader. Hermetic names give
    /// each its own scope, and each teardown reaps only its own process.
    // app-test #[test]
    pub fn concurrent_suites_need_distinct_scopes_to_reap_only_their_own_leader() {
        use super::super::cgroup::{FakeScopeOps, ScopeOps};
        let host = FakeScopeOps::default();
        let (suite_a, suite_b) = (4_201, 4_202);

        let shared_a = host.create_scope("reap-test", "escapee-host").unwrap();
        let shared_b = host.create_scope("reap-test", "escapee-host").unwrap();
        assert_eq!(shared_a, shared_b, "a fixed name is one scope for both suites");
        host.add_pid(&shared_a, suite_a).unwrap();
        host.add_pid(&shared_b, suite_b).unwrap();
        let reaped: Vec<u32> = host.kill_scope(&shared_b).unwrap().iter().map(|p| p.pid).collect();
        assert!(reaped.contains(&suite_a), "suite B's reap killed suite A's leader: {reaped:?}");
        host.remove_scope(&shared_a);

        let own_a = host.create_scope(&hermetic_scope_session("reap-test"), "escapee-host").unwrap();
        let own_b = host.create_scope(&hermetic_scope_session("reap-test"), "escapee-host").unwrap();
        assert_ne!(own_a, own_b);
        host.add_pid(&own_a, suite_a).unwrap();
        host.add_pid(&own_b, suite_b).unwrap();
        let reaped: Vec<u32> = host.kill_scope(&own_b).unwrap().iter().map(|p| p.pid).collect();
        assert_eq!(reaped, vec![suite_b], "each teardown reaps only its own scope");
        let reaped: Vec<u32> = host.kill_scope(&own_a).unwrap().iter().map(|p| p.pid).collect();
        assert_eq!(reaped, vec![suite_a]);
    }

    #[cfg(target_os = "linux")]
    // app-test #[tokio::test]
    pub async fn reap_kills_an_escaped_descendant_after_the_worker_cli_is_gone() {
        use crate::bounded_process::Command;

        let temp = tempfile::tempdir().unwrap();
        // cas-f9d5: the scope lives in the host's shared delegated tree, so its
        // name must be this invocation's alone. A fixed name let a concurrent
        // suite adopt the same scope and kill this test's leader on its reap.
        let session = hermetic_scope_session("reap-test");
        let Some(record_scope) = super::super::cgroup::create_scope(&session, "escapee-host")
        else {
            eprintln!(
                "skipping: no writable delegated cgroup v2 tree on this host — \
                 PGID containment is the floor here"
            );
            return;
        };

        let pid_file = temp.path().join("escapee.pid");
        let go_file = temp.path().join("go");
        let script = format!(
            "while [ ! -f '{}' ]; do sleep 0.02; done; \
             setsid sleep 300 & echo $! > '{}'; sleep 0.3",
            go_file.display(),
            pid_file.display()
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        // SAFETY: setsid between fork and exec, as the factory spawns a worker.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = command.spawn().unwrap();
        let pgid = leader.id();
        super::super::cgroup::add_pid(&record_scope, pgid).unwrap();
        fs::write(&go_file, b"go").unwrap();

        let record = track_contained(
            temp.path(),
            "escapee-host",
            &session,
            pgid,
            Some(record_scope.clone()),
        )
        .unwrap();
        assert_eq!(
            record.cgroup.as_deref(),
            Some(record_scope.as_path()),
            "the reap acts only on this invocation's own scope"
        );

        // The worker CLI exits, leaving the detached descendant behind.
        assert!(leader.wait().unwrap().success());
        let escapee: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(
            process_liveness::pid_alive(escapee),
            "precondition: the detached descendant outlives the worker CLI"
        );
        // SAFETY: read-only process-table query.
        let escapee_pgid = unsafe { libc::getpgid(escapee as libc::pid_t) };
        assert_ne!(
            escapee_pgid, pgid as libc::pid_t,
            "precondition: the descendant escaped the worker's process group"
        );

        let outcome = reap(temp.path(), &record).await.unwrap();
        assert!(
            matches!(outcome, ReapOutcome::Reaped | ReapOutcome::AlreadyGone),
            "unexpected teardown outcome: {outcome:?}"
        );

        let mut died = false;
        for _ in 0..40 {
            if !process_liveness::pid_alive(escapee)
                || process_state_and_group(escapee).is_some_and(|(state, _)| state == 'Z')
            {
                died = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        super::super::cgroup::remove_scope(&record_scope);
        assert!(
            died,
            "GH #86: an escaped dev server must not outlive worker teardown"
        );
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn parses_linux_process_group_from_stat_with_spaces_in_comm() {
        let stat = "123 (worker name) S 10 456 456 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 99";
        assert_eq!(process_state_and_group_from_stat(stat), Some(('S', 456)));
    }

    #[cfg(target_os = "linux")]
    // app-test #[tokio::test]
    pub async fn reap_refuses_a_recycled_pgid_fingerprint_at_kill_time() {
        let temp = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let mut record = track(temp.path(), "stale-worker", "dead-factory", pid).unwrap();
        record.pid_starttime = record.pid_starttime.map(|start| start + 1);

        assert_eq!(
            reap(temp.path(), &record).await.unwrap(),
            ReapOutcome::FingerprintMismatch
        );
        assert!(
            process_liveness::pid_alive(pid),
            "fingerprint mismatch must never signal the recycled process"
        );
    }

    #[cfg(target_os = "linux")]
    // app-test #[tokio::test]
    pub async fn reap_preserves_an_unverifiable_live_record() {
        let temp = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let mut record = track(temp.path(), "legacy-worker", "legacy-factory", pid).unwrap();
        record.pid_starttime = None;
        fs::write(
            record_path(temp.path(), pid),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();

        assert_eq!(status(&record), ProcessGroupStatus::Unverifiable);
        let error = reap(temp.path(), &record).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            process_liveness::pid_alive(pid),
            "unverifiable identity must never be signaled"
        );
        assert_eq!(list(temp.path()).unwrap(), vec![record]);
    }

    #[cfg(unix)]
    // app-test #[tokio::test]
    pub async fn reap_kills_a_synthetic_long_lived_process_group() {
        use crate::bounded_process::Command;

        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 300 & wait"]);
        // SAFETY: setsid is async-signal-safe and runs in the child between
        // fork and exec, isolating the test from cargo's process group.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let pgid = child.id();
        let record = track(temp.path(), "synthetic-worker", "synthetic-factory", pgid).unwrap();
        assert!(is_live(&record));

        assert_eq!(
            reap(temp.path(), &record).await.unwrap(),
            ReapOutcome::Reaped
        );
        let _ = child.wait();
        assert!(!is_live(&record));
        assert!(list(temp.path()).unwrap().is_empty());
    }

    #[cfg(target_os = "linux")]
    // app-test #[tokio::test]
    pub async fn reap_kills_group_after_the_original_leader_has_exited() {
        use crate::bounded_process::Command;

        let temp = tempfile::tempdir().unwrap();
        let child_pid_path = temp.path().join("child.pid");
        let script = format!(
            "sleep 300 & echo $! > '{}' ; sleep 0.25",
            child_pid_path.display()
        );
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        // SAFETY: isolate the synthetic lane from cargo's process group.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = command.spawn().unwrap();
        let pgid = leader.id();
        let record = track(temp.path(), "leaderless-worker", "dead-factory", pgid).unwrap();
        assert!(is_live(&record));

        assert!(leader.wait().unwrap().success());
        let child_pid: u32 = fs::read_to_string(&child_pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            process_liveness::pid_alive(child_pid),
            "synthetic long-lived child must survive its shell leader"
        );
        assert!(
            is_live(&record),
            "leaderless descendants must keep the tracked group live"
        );

        assert_eq!(
            reap(temp.path(), &record).await.unwrap(),
            ReapOutcome::Reaped
        );
        assert!(
            !process_liveness::pid_alive(child_pid)
                || process_state_and_group(child_pid).is_some_and(|(state, _)| state == 'Z'),
            "leaderless synthetic child must be terminated"
        );
    }

    #[cfg(target_os = "linux")]
    // app-test #[tokio::test]
    pub async fn reap_kills_leaderless_cas_named_child_holding_registry_file() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::fd::FromRawFd;
        use crate::bounded_process::Command;
        use std::process::Stdio;

        // Clean up only this test's fingerprinted group, including on panic.
        struct GroupCleanup<'a>(&'a Path, &'a TrackedProcessGroup);
        impl Drop for GroupCleanup<'_> {
            fn drop(&mut self) { let _ = reap_blocking(self.0, self.1); }
        }
        struct ChildCleanup(std::process::Child);
        impl Drop for ChildCleanup {
            fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
        }

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("cas.db");
        fs::write(&db_path, b"sentinel").unwrap();
        // The cas-named child reports readiness after exec and after FD 9
        // opens the registry. Keep its leader alive until tracking and the
        // exit monitor are installed; no scheduling sleep establishes either.
        let script = r#"
exec -a cas bash -c 'printf "%s\n" "$BASHPID"; sleep 300 & wait' 9>>"$DB_PATH" &
read -r release
"#;
        let mut command = Command::new("bash");
        command.args(["-c", script]).env("DB_PATH", &db_path)
            .stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: isolate the synthetic worker lane from cargo's group.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 { return Err(io::Error::last_os_error()); }
                Ok(())
            });
        }
        let mut leader = command.spawn().unwrap();
        let pgid = leader.id();
        let record = track(temp.path(), "cas-worker", "dead-factory", pgid).unwrap();
        let _cleanup = GroupCleanup(temp.path(), &record);
        let mut ready = String::new();
        BufReader::new(leader.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        let child_pid: u32 = ready.trim().parse().unwrap();
        let child_start = process_liveness::read_pid_starttime(child_pid).unwrap();
        assert_eq!(fs::read_link(format!("/proc/{child_pid}/fd/9")).unwrap(), db_path);
        assert_eq!(fs::read(format!("/proc/{child_pid}/cmdline")).unwrap()
            .split(|byte| *byte == 0).next(), Some(b"cas".as_slice()));

        // SAFETY: pidfd_open returns a new owned descriptor for this live PID.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child_pid, 0) };
        assert!(fd >= 0, "pidfd_open: {}", io::Error::last_os_error());
        // SAFETY: the successful syscall above transfers this descriptor to File.
        let exit = tokio::io::unix::AsyncFd::new(unsafe { fs::File::from_raw_fd(fd as i32) }).unwrap();
        leader.stdin.take().unwrap().write_all(b"release\n").unwrap();
        assert!(leader.wait().unwrap().success());
        assert_eq!(process_liveness::read_pid_starttime(child_pid), Some(child_start));
        assert!(is_live(&record), "the ready registry holder outlives its leader");

        let mut unrelated = ChildCleanup(Command::new("sleep").arg("300").spawn().unwrap());
        assert_eq!(reap(temp.path(), &record).await.unwrap(), ReapOutcome::Reaped);
        // One kernel exit event observes this exact incarnation. A separate
        // kill(0), then stat read can falsely fail when exit happens between them.
        let _exited = tokio::time::timeout(Duration::from_secs(5), exit.readable()).await
            .expect("registry holder did not exit").unwrap();
        assert!(unrelated.0.try_wait().unwrap().is_none(), "unrelated child must survive teardown");
        assert!(list(temp.path()).unwrap().is_empty());
    }
}
