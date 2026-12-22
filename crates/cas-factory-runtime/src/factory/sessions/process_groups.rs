//! Ownership records of factory worker process groups, and whether a recorded
//! group is still the one that was recorded.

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
pub enum GroupIdentity {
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

pub fn registry_dir(cas_root: &Path) -> PathBuf {
    cas_root.join(PROCESS_GROUP_DIR)
}

pub fn record_path(cas_root: &Path, pgid: u32) -> PathBuf {
    registry_dir(cas_root).join(format!("{pgid}.json"))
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

pub fn group_identity(record: &TrackedProcessGroup) -> GroupIdentity {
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
pub fn process_state_and_group(pid: u32) -> Option<(char, u32)> {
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

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn parses_linux_process_group_from_stat_with_spaces_in_comm() {
        let stat = "123 (worker name) S 10 456 456 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 99";
        assert_eq!(process_state_and_group_from_stat(stat), Some(('S', 456)));
    }
}
