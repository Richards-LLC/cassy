//! The per-worktree lane lock: one capped run or supervisor receipt write
//! at a time, with holder details for refusals.

use super::*;

// Shared with parked-cache eviction: a cache cannot be evicted while its
// capped builder owns the lane, even between process inspection and spawn.
pub(crate) struct LaneLock {
    pub(super) file: File,
    pub(super) stale_holder: Option<LaneLockHolder>,
}
impl Drop for LaneLock {
    fn drop(&mut self) {
        // The file itself remains as the stable flock inode, but owner details
        // should survive only a crashed holder, not a clean release.
        let _ = self.file.set_len(0);
        let _ = FileExt::unlock(&self.file);
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct LaneLockHolder {
    pub(super) pid: u32,
    pub(super) command: String,
    pub(super) started_at: String,
    #[serde(default)]
    pub(super) kind: Option<LaneLockKind>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LaneLockKind {
    SupervisorReceipt,
    CappedRun,
}

pub(crate) fn try_lock_lane(cas_root: &Path, repo: &Path) -> std::io::Result<Option<LaneLock>> {
    try_lock_lane_at(
        &lane_lock_path(cas_root, repo)?,
        "factory lane operation",
        None,
    )
}

pub(super) fn lock_supervisor_receipt_lane(cas_root: &Path, repo: &Path) -> Result<LaneLock> {
    let path = lane_lock_path(cas_root, repo)?;
    try_lock_lane_at(
        &path,
        "record_test_receipt",
        Some(LaneLockKind::SupervisorReceipt),
    )?
    .ok_or_else(|| lane_lock_refusal(&path))
}

pub(super) fn try_lock_lane_with_command(
    cas_root: &Path,
    repo: &Path,
    command: &str,
) -> std::io::Result<Option<LaneLock>> {
    try_lock_lane_at(
        &lane_lock_path(cas_root, repo)?,
        command,
        Some(LaneLockKind::CappedRun),
    )
}

pub(super) fn try_lock_lane_at(
    path: &Path,
    command: &str,
    kind: Option<LaneLockKind>,
) -> std::io::Result<Option<LaneLock>> {
    std::fs::create_dir_all(path.parent().expect("lane lock directory"))?;
    let mut lock = lock_file(path).map_err(std::io::Error::other)?;
    match lock.try_lock_exclusive() {
        Ok(()) => {
            use std::io::{Read, Seek, SeekFrom, Write};
            lock.seek(SeekFrom::Start(0))?;
            let mut old_contents = String::new();
            lock.read_to_string(&mut old_contents)?;
            let stale_holder = serde_json::from_str::<LaneLockHolder>(&old_contents)
                .ok()
                .filter(|holder| lane_holder_is_alive(holder.pid) == Some(false));
            let holder = LaneLockHolder {
                pid: std::process::id(),
                command: sanitize_lane_command(command),
                started_at: chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                kind,
            };
            lock.set_len(0)?;
            lock.seek(SeekFrom::Start(0))?;
            serde_json::to_writer(&mut lock, &holder).map_err(std::io::Error::other)?;
            lock.flush()?;
            Ok(Some(LaneLock {
                file: lock,
                stale_holder,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn sanitize_lane_command(command: &str) -> String {
    command
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .take(240)
        .collect::<String>()
        .trim()
        .to_string()
}

pub(super) fn worker_check_command(args: &[String]) -> String {
    let suffix = args.join(" ");
    // The executable is stable even when a private Cargo path is used for
    // isolated tests; the suffix is exactly the admitted worker command.
    let command = if suffix.is_empty() {
        "cargo".to_string()
    } else {
        format!("cargo {suffix}")
    };
    sanitize_lane_command(&command)
}

pub(super) fn lane_lock_refusal(path: &Path) -> anyhow::Error {
    let holder = std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok());
    LaneLockBusy(holder).into()
}

#[derive(Debug)]
pub(super) struct LaneLockBusy(pub(super) Option<LaneLockHolder>);

impl std::fmt::Display for LaneLockBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let details = self
            .0
            .as_ref()
            .map(|holder| lane_holder_description(holder, chrono::Utc::now()))
            .unwrap_or_else(|| "Holder details are unavailable. Retry later.".to_string());
        write!(f, "Worktree lane is busy. {details}")
    }
}

impl std::error::Error for LaneLockBusy {}

pub(super) fn stale_lane_holder_notice(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    let age = lane_holder_age(holder, now);
    let command = sanitize_lane_command(&holder.command);
    format!(
        "worker-check lane: stale previous holder metadata for pid {} ({command}), started {age} ago; continuing with the lane",
        holder.pid
    )
}

pub(super) fn lane_holder_description(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    let age = lane_holder_age(holder, now);
    let start = sanitize_lane_command(&holder.started_at);
    let command = sanitize_lane_command(&holder.command);
    let operation = match holder.kind {
        Some(LaneLockKind::SupervisorReceipt) => "supervisor test receipt recording".to_owned(),
        Some(LaneLockKind::CappedRun) => format!("capped worker run, {command}"),
        None => command,
    };
    let when = format!("started {age} ago ({start})");
    match lane_holder_is_alive(holder.pid) {
        Some(true) => format!(
            "Held by pid {} ({operation}), {when}. Retry when the lane is free.",
            holder.pid
        ),
        Some(false) => format!(
            "Stale holder metadata for pid {} ({operation}), {when}. Inspect the owner of the OS lock.",
            holder.pid
        ),
        None => format!(
            "Holder pid {} ({operation}) has unknown liveness, {when}. Retry later.",
            holder.pid
        ),
    }
}

pub(super) fn lane_holder_age(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    chrono::DateTime::parse_from_rfc3339(&holder.started_at)
        .ok()
        .map(|started| {
            let seconds = (now - started.with_timezone(&chrono::Utc)).num_seconds().max(0);
            if seconds >= 3600 {
                format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
            } else if seconds >= 60 {
                format!("{}m", seconds / 60)
            } else {
                format!("{seconds}s")
            }
        })
        .unwrap_or_else(|| "an unknown time".to_string())
}

#[cfg(unix)]
pub(super) fn lane_holder_is_alive(pid: u32) -> Option<bool> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Some(false);
    }
    // SAFETY: signal zero only checks whether this recorded PID exists.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        Some(true)
    } else {
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Some(false),
            Some(libc::EPERM) => Some(true),
            _ => None,
        }
    }
}

#[cfg(not(unix))]
pub(super) fn lane_holder_is_alive(_pid: u32) -> Option<bool> {
    None
}

pub(super) fn lane_lock_path(cas_root: &Path, repo: &Path) -> std::io::Result<PathBuf> {
    // GC must lock the same lane after its checkout has been removed. Never
    // resolve arbitrary missing paths or dangling symlinks as worker lanes.
    let repo = repo.canonicalize().or_else(|error| {
        if crate::factory_scratch::removed_worker(cas_root, repo) {
            Ok(repo.to_path_buf())
        } else { Err(error) }
    })?;
    let key = hex::encode(Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    Ok(cas_root.join("worker-check-slots").join(format!("lane-{key}.lock")))
}

/// Positive, read-only evidence of a capped check waiting for admission or
/// executing in this worktree. A leftover lock file is not a running build.
/// Never take even a shared lock here: it can refuse a concurrent builder.
#[cfg(target_os = "linux")]
pub(crate) fn lane_is_busy(cas_root: &Path, repo: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match std::fs::metadata(lane_lock_path(cas_root, repo)?) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(flock_held_on_inode(&std::fs::read_to_string("/proc/locks")?, metadata.ino()))
}

/// Whether a `/proc/locks` table shows a held FLOCK on this inode. The
/// device field is not compared: on btrfs subvolumes and overlayfs it can
/// differ from the `stat` device, which hid a running build (cas-c53a).
#[cfg(target_os = "linux")]
pub(super) fn flock_held_on_inode(locks: &str, inode: u64) -> bool {
    locks.lines().any(|line| {
        let mut fields = line.split_whitespace();
        // Waiters have `->` before FLOCK; only actual holders count.
        fields.next().is_some()
            && fields.next() == Some("FLOCK")
            && fields
                .nth(3)
                .and_then(|identity| identity.rsplit(':').next())
                .and_then(|ino| ino.parse::<u64>().ok())
                == Some(inode)
    })
}

/// No passive lock table is available on these platforms. Unknown evidence
/// leaves the idle signal alone rather than competing for build admission.
#[cfg(not(target_os = "linux"))]
pub(crate) fn lane_is_busy(_cas_root: &Path, _repo: &Path) -> std::io::Result<bool> {
    Ok(false)
}
