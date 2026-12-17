//! cas-0a21: serialize transactional delivery merges per repository + target
//! ref.
//!
//! `worktree_merge` reads the target tip in preflight and then runs a Git
//! merge. Without a lock, two supervisors merging into the same target
//! interleave: both observe the reviewed `target_sha`, both authorize, and the
//! second merge is rooted at the first one's merge commit rather than at the
//! tip its receipt was reviewed against.
//!
//! The lock is keyed on the *canonical repository identity* (the resolved git
//! common dir, shared by a checkout and all of its linked worktrees) combined
//! with the target ref. Distinct repositories, and distinct target refs inside
//! one repository, hash to distinct keys and therefore never contend — merges
//! that cannot possibly interfere are never serialized against each other.
//!
//! This is an advisory OS file lock, so it only orders *Cassy-mediated* merges.
//! It deliberately does not attempt to stop a human running `git commit`
//! directly; that case is caught by the compare-and-swap of `receipt.target_sha`
//! and by the post-merge first-parent check in the caller.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Domain separator so this hash can never collide with another Cassy digest
/// that happens to run over the same bytes.
const DOMAIN: &str = "cas-0a21/delivery-target-lock/v1";

/// Held for the duration of a transactional delivery's critical section.
/// Releases the OS lock on drop, including on panic or early return.
pub struct DeliveryTargetLock {
    _file: File,
    key: String,
    path: PathBuf,
    held: Option<HeldLap>,
}

/// The delivery merge holding the lock, recorded in the lock file while held.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockHolder {
    pub pid: u32,
    pub task_id: Option<String>,
    pub source: String,
    pub candidate: Option<String>,
    pub acquired_at: String,
}

impl LockHolder {
    pub fn describe(&self) -> String {
        format!(
            "task {} (pid {}, source {}, candidate {}, since {})",
            self.task_id.as_deref().unwrap_or("<none>"),
            self.pid,
            self.source,
            self.candidate.as_deref().unwrap_or("<none>"),
            self.acquired_at,
        )
    }
}

struct HeldLap {
    task_id: Option<String>,
    lap: u32,
    acquired: Instant,
}

/// Outcome of a bounded delivery-lock acquisition.
pub enum TargetLockWait {
    Acquired(DeliveryTargetLock),
    /// A merge of this same delivery already holds the lock.
    SameDelivery { holder: LockHolder, path: PathBuf },
    /// The queue made no progress for the whole wait bound, or the outer
    /// bound passed. `ahead` counts live waiters queued before this one.
    Expired { holder: Option<LockHolder>, path: PathBuf, waited: Duration, ahead: usize },
}

/// How long a delivery merge waits without queue progress before refusing
/// with the holder's identity (cas-38c3). Progress is a new holder, a waiter
/// ahead leaving, or a live recorded holder still working: a merge never
/// gives up its place behind a live merge, only behind an unrecorded or
/// vanished holder. A moving queue is waited out, in arrival order.
pub const DELIVERY_LOCK_WAIT: Duration = Duration::from_secs(10 * 60);
/// Outer bound on one queued wait, even behind a live holder; it matches the
/// two-hour bound of an armed merge retry.
pub const DELIVERY_LOCK_MAX_WAIT: Duration = Duration::from_secs(2 * 60 * 60);
const DELIVERY_LOCK_POLL: Duration = Duration::from_millis(250);
/// How often a waiter behind a live holder reports that it is still queued.
const QUEUED_REPORT: Duration = Duration::from_secs(60);
static TICKET_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// cas-38c3: one waiter's place in a target's FIFO queue. Only the oldest live
/// ticket may take the lock, so approved merges land in arrival order instead
/// of racing every 250 ms. The waiter holds an exclusive OS lock on its ticket
/// for as long as it waits, so a ticket is abandoned exactly when no process
/// holds it: a paused waiter keeps its place, and a crashed one (or a reused
/// pid) frees it. Dropping the ticket leaves the queue.
struct Ticket {
    _file: File,
    path: PathBuf,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Ticket {
    fn take(lock_path: &Path, holder: &LockHolder) -> std::io::Result<Self> {
        let dir = lock_path.with_extension("queue");
        std::fs::create_dir_all(&dir).map_err(|error| path_error(&dir, error))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let seq = TICKET_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{nanos:024}-{:010}-{seq:08}.ticket", holder.pid));
        Self::claim(path, holder)
    }

    /// Lock before publishing the name, so no reader ever sees it unowned.
    fn claim(path: PathBuf, holder: &LockHolder) -> std::io::Result<Self> {
        let pending = path.with_extension("claiming");
        let mut file = OpenOptions::new().create(true).truncate(true).write(true).open(&pending)
            .map_err(|error| path_error(&pending, error))?;
        file.lock_exclusive().map_err(|error| path_error(&pending, error))?;
        // Who is queued: read by `delivery_merge_active`. Order comes from the name.
        let _ = serde_json::to_writer(&mut file, holder);
        std::fs::rename(&pending, &path).map_err(|error| path_error(&path, error))?;
        Ok(Self { _file: file, path })
    }

    /// A waiter whose ticket vanished re-claims the same name, so it never
    /// competes for the lock outside the queue.
    fn ensure(&mut self, holder: &LockHolder) -> std::io::Result<()> {
        if !self.path.exists() {
            let path = std::mem::take(&mut self.path);
            *self = Self::claim(path, holder)?;
        }
        Ok(())
    }

    /// Live tickets queued before this one. Abandoned tickets are removed.
    fn ahead(&self) -> usize {
        let (Some(dir), Some(ours)) = (self.path.parent(), self.path.file_name()) else { return 0 };
        live_tickets(dir).into_iter().filter(|(name, _)| name.as_os_str() < ours).count()
    }
}

/// Live tickets in a queue directory with their holders, removing abandoned ones.
fn live_tickets(dir: &Path) -> Vec<(std::ffi::OsString, Option<LockHolder>)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter_map(|entry| {
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".ticket") {
            return None;
        }
        let mut file = File::open(entry.path()).ok()?;
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {
                let _ = std::fs::remove_file(entry.path());
                None
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let mut text = String::new();
                let holder = file.read_to_string(&mut text).ok()
                    .and_then(|_| serde_json::from_str(&text).ok());
                Some((name, holder))
            }
            Err(_) => None,
        }
    }).collect()
}

/// cas-38c3: whether a merge of `task_id` holds, or is queued for, any
/// delivery-target lock under `cas_root`. Reads only; takes no lock.
pub fn delivery_merge_active(cas_root: &Path, task_id: &str) -> bool {
    let dir = cas_root.join("locks").join("delivery-target");
    let Ok(entries) = std::fs::read_dir(&dir) else { return false };
    entries.flatten().any(|entry| {
        let path = entry.path();
        match path.extension().and_then(|extension| extension.to_str()) {
            // A released lock is truncated and a crashed holder's pid is dead.
            Some("lock") => read_holder(&path).is_some_and(|holder| holder.task_id.as_deref() == Some(task_id)),
            Some("queue") => live_tickets(&path).iter()
                .any(|(_, holder)| holder.as_ref().and_then(|holder| holder.task_id.as_deref()) == Some(task_id)),
            _ => false,
        }
    })
}

fn laps() -> &'static Mutex<HashMap<String, u32>> {
    static LAPS: std::sync::OnceLock<Mutex<HashMap<String, u32>>> = std::sync::OnceLock::new();
    LAPS.get_or_init(Default::default)
}

impl Drop for DeliveryTargetLock {
    fn drop(&mut self) {
        if let Some(held) = &self.held {
            let _ = self._file.set_len(0);
            tracing::info!(
                lock_key = %self.key,
                task_id = held.task_id.as_deref().unwrap_or(""),
                lap = held.lap,
                held_ms = held.acquired.elapsed().as_millis() as u64,
                "delivery-target lock lap released"
            );
        }
        // `flock` is inherited across fork. Closing only the parent's file
        // descriptor does not release the lock while a forked child still
        // holds its inherited reference, even when FD_CLOEXEC ensures a later
        // exec will close it. Explicit LOCK_UN releases the shared lock at the
        // operation boundary instead of extending it to the child's lifetime.
        if let Err(error) = FileExt::unlock(&self._file) {
            // Drop must never panic (especially during unwinding), but a
            // failed unlock can strand every delivery targeting this ref.
            tracing::error!(
                lock_key = %self.key,
                error = %error,
                "failed to release delivery-target lock"
            );
        }
    }
}

impl DeliveryTargetLock {
    /// Stable, opaque identity of the (repository, target ref) pair this lock
    /// guards. Contains no raw path or branch text, so it is safe to log.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// This delivery's locked pass number in this process (1 = first).
    pub fn lap(&self) -> u32 {
        self.held.as_ref().map_or(0, |held| held.lap)
    }

    fn record(&mut self, holder: &LockHolder) {
        let written = serde_json::to_vec(holder).map_err(std::io::Error::other).and_then(|bytes| {
            self._file.set_len(0)?;
            self._file.rewind()?;
            self._file.write_all(&bytes)
        });
        if let Err(error) = written {
            tracing::warn!(lock_key = %self.key, %error, "delivery-target lock holder not recorded");
        }
        let lap = holder.task_id.as_ref().map_or(1, |task| {
            let mut laps = laps().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let lap = laps.entry(task.clone()).or_insert(0);
            *lap += 1;
            *lap
        });
        self.held = Some(HeldLap { task_id: holder.task_id.clone(), lap, acquired: Instant::now() });
    }
}

fn read_holder(path: &Path) -> Option<LockHolder> {
    let mut text = String::new();
    File::open(path).ok()?.read_to_string(&mut text).ok()?;
    let holder: LockHolder = serde_json::from_str(&text).ok()?;
    cas_runtime::server_signals::pid_alive(holder.pid).then_some(holder)
}

/// Compute the opaque lock key for a canonical repo identity + target ref.
///
/// Pure and total: unit-testable without touching the filesystem.
pub fn delivery_target_key(canonical_repo: &Path, target_ref: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN.as_bytes());
    hasher.update([0u8]);
    hasher.update(canonical_repo.as_os_str().as_encoded_bytes());
    hasher.update([0u8]);
    hasher.update(target_ref.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Acquire the exclusive delivery lock for `canonical_repo` + `target_ref`,
/// blocking until it is available.
///
/// `cas_root` only decides where the lock file lives — the *identity* comes
/// entirely from `canonical_repo` + `target_ref`, so two Cassy roots pointed at
/// one repository still serialize correctly as long as they share a root.
pub fn lock_delivery_target(
    cas_root: &Path,
    canonical_repo: &Path,
    target_ref: &str,
) -> std::io::Result<DeliveryTargetLock> {
    let lock = open_delivery_lock(cas_root, canonical_repo, target_ref)?;
    lock._file.lock_exclusive().map_err(|error| path_error(&lock.path, error))?;
    Ok(lock)
}

/// Acquire for one delivery merge, recording `holder` while held.
/// A merge of the same task already holding the lock answers at once. Other
/// merges queue FIFO (cas-38c3): only the oldest live waiter tries the lock,
/// and the wait is refused only after `wait` without progress (see
/// [`DELIVERY_LOCK_WAIT`]). `on_wait` runs when the first attempt finds the
/// lock held or the queue non-empty, on each queue move, and at least once a
/// minute while waiting, so callers can refresh their wait deadline.
pub fn lock_delivery_target_for(
    cas_root: &Path,
    canonical_repo: &Path,
    target_ref: &str,
    holder: &LockHolder,
    wait: Duration,
    mut on_wait: impl FnMut(&Path, Option<&LockHolder>),
) -> std::io::Result<TargetLockWait> {
    let mut lock = open_delivery_lock(cas_root, canonical_repo, target_ref)?;
    let mut ticket = Ticket::take(&lock.path, holder)?;
    let started = Instant::now();
    let mut progress_at = started;
    let mut reported_at = started;
    let mut seen: Option<(Option<LockHolder>, usize)> = None;
    loop {
        ticket.ensure(holder)?;
        let ahead = ticket.ahead();
        if ahead == 0 {
            match lock._file.try_lock_exclusive() {
                Ok(()) => {
                    drop(ticket);
                    lock.record(holder);
                    return Ok(TargetLockWait::Acquired(lock));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(path_error(&lock.path, error)),
            }
        }
        let current = read_holder(&lock.path);
        if let Some(current) = current.as_ref()
            && holder.task_id.is_some()
            && current.task_id == holder.task_id
        {
            return Ok(TargetLockWait::SameDelivery { holder: current.clone(), path: lock.path.clone() });
        }
        // Progress: a new holder, a waiter ahead leaving, or a live recorded
        // holder still at work. Only an unrecorded or vanished holder stalls.
        let state = (current.clone(), ahead);
        let moved = seen.as_ref().is_some_and(|(previous, before)| previous != &state.0 || ahead < *before);
        if moved || current.is_some() {
            progress_at = Instant::now();
        }
        if seen.is_none() || moved || reported_at.elapsed() >= QUEUED_REPORT {
            reported_at = Instant::now();
            on_wait(&lock.path, current.as_ref());
        }
        seen = Some(state);
        if progress_at.elapsed() >= wait || started.elapsed() >= DELIVERY_LOCK_MAX_WAIT {
            return Ok(TargetLockWait::Expired {
                holder: current, path: lock.path.clone(), waited: started.elapsed(), ahead,
            });
        }
        std::thread::sleep(DELIVERY_LOCK_POLL.min(wait.saturating_sub(progress_at.elapsed())));
    }
}

/// The live holder of this target's lock when it is a merge of `task_id`.
/// Never waits and never takes the lock while another merge holds it.
pub fn same_delivery_holder(
    cas_root: &Path,
    canonical_repo: &Path,
    target_ref: &str,
    task_id: &str,
) -> std::io::Result<Option<(LockHolder, PathBuf)>> {
    let lock = open_delivery_lock(cas_root, canonical_repo, target_ref)?;
    let Some(holder) = read_holder(&lock.path).filter(|holder| holder.task_id.as_deref() == Some(task_id)) else {
        return Ok(None);
    };
    match lock._file.try_lock_exclusive() {
        Ok(()) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(Some((holder, lock.path.clone()))),
        Err(error) => Err(path_error(&lock.path, error)),
    }
}

/// Nonblocking acquisition for daemon jobs that must honor cancellation while
/// another session validates the integration target.
pub fn try_lock_delivery_target(
    cas_root: &Path,
    canonical_repo: &Path,
    target_ref: &str,
) -> std::io::Result<Option<DeliveryTargetLock>> {
    let lock = open_delivery_lock(cas_root, canonical_repo, target_ref)?;
    match lock._file.try_lock_exclusive() {
        Ok(()) => Ok(Some(lock)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(path_error(&lock.path, error)),
    }
}

fn open_delivery_lock(
    cas_root: &Path,
    canonical_repo: &Path,
    target_ref: &str,
) -> std::io::Result<DeliveryTargetLock> {
    let key = delivery_target_key(canonical_repo, target_ref);
    let dir = cas_root.join("locks").join("delivery-target");
    std::fs::create_dir_all(&dir).map_err(|error| path_error(&dir, error))?;
    let path: PathBuf = dir.join(format!("{key}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path).map_err(|error| path_error(&path, error))?;
    Ok(DeliveryTargetLock { _file: file, key, path, held: None })
}

fn path_error(path: &Path, error: std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("delivery-target lock {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn key_is_stable_and_separates_repositories_and_targets() {
        let repo_a = PathBuf::from("/repos/alpha/.git");
        let repo_b = PathBuf::from("/repos/beta/.git");

        // Stable across calls — the lock must be re-findable.
        assert_eq!(
            delivery_target_key(&repo_a, "main"),
            delivery_target_key(&repo_a, "main")
        );
        // Same repository, different target refs: independent.
        assert_ne!(
            delivery_target_key(&repo_a, "main"),
            delivery_target_key(&repo_a, "release")
        );
        // Different repositories, same target ref: independent.
        assert_ne!(
            delivery_target_key(&repo_a, "main"),
            delivery_target_key(&repo_b, "main")
        );
        // Field boundaries are unambiguous: no concatenation collision
        // between (repo "…/a", ref "bc") and (repo "…/ab", ref "c").
        assert_ne!(
            delivery_target_key(Path::new("/r/a"), "bc"),
            delivery_target_key(Path::new("/r/ab"), "c")
        );
    }

    #[test]
    fn independent_targets_do_not_block_each_other() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        // Holding `main` must not prevent acquiring `release` in the same
        // repository, nor the same ref in a different repository.
        let _main = lock_delivery_target(temp.path(), &repo, "main").unwrap();
        let _release = lock_delivery_target(temp.path(), &repo, "release").unwrap();
        let _other_repo =
            lock_delivery_target(temp.path(), Path::new("/repos/beta/.git"), "main").unwrap();
    }

    #[test]
    fn same_repo_and_target_is_mutually_exclusive_across_handles() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let held = lock_delivery_target(temp.path(), &repo, "main").unwrap();
        let key = held.key().to_string();

        // A second *process-level* acquisition of the same key must not be
        // grantable while the first is held. fs2 locks are per-file-handle,
        // so assert via try_lock on an independent handle.
        let path = temp
            .path()
            .join("locks")
            .join("delivery-target")
            .join(format!("{key}.lock"));
        let contender = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(
            contender.try_lock_exclusive().is_err(),
            "a held delivery-target lock must exclude a concurrent acquirer"
        );

        drop(held);
        // Released on drop, so the contender can now take it.
        contender
            .try_lock_exclusive()
            .expect("released delivery-target lock must be immediately reacquirable");
    }

    #[cfg(unix)]
    #[test]
    fn delivery_target_lock_descriptor_is_close_on_exec() {
        use std::os::fd::AsRawFd;

        let temp = TempDir::new().unwrap();
        let held =
            lock_delivery_target(temp.path(), Path::new("/repos/alpha/.git"), "main").unwrap();
        let flags = unsafe { libc::fcntl(held._file.as_raw_fd(), libc::F_GETFD) };

        assert!(flags >= 0, "F_GETFD must succeed for the lock descriptor");
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "delivery-target locks must not leak across exec"
        );
    }

    #[cfg(unix)]
    #[test]
    fn spawned_process_does_not_retain_delivery_target_lock() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let held = lock_delivery_target(temp.path(), &repo, "main").unwrap();
        let key = held.key().to_string();
        let path = temp
            .path()
            .join("locks")
            .join("delivery-target")
            .join(format!("{key}.lock"));
        let contender = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();

        // Spawn the exec'd program directly. Killing the shell used here
        // previously left its `sleep` grandchild for CI's post-job reaper,
        // obscuring real leaked-process failures with known test noise.
        let mut child = crate::bounded_process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn a child that stays alive after exec");
        drop(held);
        let reacquire = contender.try_lock_exclusive();
        let _ = child.kill();
        child.wait().expect("reap the spawned child");

        reacquire.expect("an exec'd child must not inherit the delivery-target lock");
    }

    #[cfg(unix)]
    #[test]
    fn dropping_guard_unlocks_even_when_forked_child_inherits_descriptor() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let held = lock_delivery_target(temp.path(), &repo, "main").unwrap();
        let key = held.key().to_string();
        let path = temp
            .path()
            .join("locks")
            .join("delivery-target")
            .join(format!("{key}.lock"));
        let contender = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();

        let mut pipe_fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let child = unsafe { libc::fork() };
        assert!(
            child >= 0,
            "fork failed: {}",
            std::io::Error::last_os_error()
        );
        if child == 0 {
            unsafe {
                libc::close(pipe_fds[1]);
                let mut byte = 0u8;
                let _ = libc::read(
                    pipe_fds[0],
                    (&mut byte as *mut u8).cast::<libc::c_void>(),
                    1,
                );
                libc::close(pipe_fds[0]);
                libc::_exit(0);
            }
        }

        unsafe { libc::close(pipe_fds[0]) };
        drop(held);
        let reacquire = contender.try_lock_exclusive();

        let byte = 1u8;
        unsafe {
            let _ = libc::write(pipe_fds[1], (&byte as *const u8).cast::<libc::c_void>(), 1);
            libc::close(pipe_fds[1]);
            let mut status = 0;
            let _ = libc::waitpid(child, &mut status, 0);
        }

        reacquire.expect(
            "dropping the guard must unlock even while a forked child retains the descriptor",
        );
    }
    fn holder(task: &str) -> LockHolder {
        LockHolder { pid: std::process::id(), task_id: Some(task.into()), source: format!("factory/{task}"),
            ..LockHolder::default() }
    }

    fn queue(temp: &TempDir, repo: &Path, task: &str, wait: Duration) -> TargetLockWait {
        lock_delivery_target_for(temp.path(), repo, "main", &holder(task), wait, |_, _| {}).unwrap()
    }

    /// cas-38c3 incident: cas-6527 and cas-e06d queued behind cas-8604, whose
    /// lock passed to the next merge after ~12 minutes; both were refused at
    /// 600 s although the queue kept moving. Waiting resets on progress.
    #[test]
    fn a_waiter_behind_a_moving_queue_lands_after_the_wait_bound_cas_38c3() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let TargetLockWait::Acquired(first) = queue(&temp, &repo, "cas-8604", Duration::ZERO) else { panic!("first") };
        let (second_queued, queued) = std::sync::mpsc::channel();
        let second = std::thread::spawn({
            let (root, repo) = (temp.path().to_path_buf(), repo.clone());
            move || {
                let wait = lock_delivery_target_for(&root, &repo, "main", &holder("cas-e06d"),
                    Duration::from_secs(30), |_, _| { let _ = second_queued.send(()); }).unwrap();
                let TargetLockWait::Acquired(lock) = wait else { panic!("second merge must land") };
                std::thread::sleep(Duration::from_millis(1000));
                drop(lock);
            }
        });
        queued.recv().unwrap();
        let started = Instant::now();
        let third = std::thread::spawn({
            let (root, repo) = (temp.path().to_path_buf(), repo.clone());
            move || lock_delivery_target_for(&root, &repo, "main", &holder("cas-6527"),
                Duration::from_millis(2000), |_, _| {}).unwrap()
        });
        // The queue outlasts one wait bound: 2 s for the first, 1 s for the second.
        std::thread::sleep(Duration::from_millis(2000));
        drop(first);
        second.join().unwrap();
        let landed = third.join().unwrap();
        assert!(matches!(landed, TargetLockWait::Acquired(_)),
            "a waiter behind a moving queue must land, not expire after {:?}", started.elapsed());
        assert!(started.elapsed() > Duration::from_millis(2000), "the test must outlast one wait bound");
    }

    #[test]
    fn the_oldest_live_waiter_takes_the_lock_and_stale_tickets_are_skipped_cas_38c3() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let path = open_delivery_lock(temp.path(), &repo, "main").unwrap().path.clone();
        let earlier = Ticket::take(&path, &holder("cas-9cfc")).unwrap();
        // A waiter paused for minutes (suspended, swapped out) keeps its place.
        let paused = std::time::SystemTime::now() - Duration::from_secs(600);
        File::open(&earlier.path).unwrap().set_modified(paused).unwrap();
        assert!(delivery_merge_active(temp.path(), "cas-9cfc"), "a queued merge is an active attempt");
        // The lock is free, but an earlier live waiter goes first.
        let jumped = queue(&temp, &repo, "cas-46b9", Duration::from_millis(400));
        assert!(matches!(jumped, TargetLockWait::Expired { ahead: 1, .. }), "a later waiter must not jump the queue");
        // A crashed waiter's ticket never blocks the queue.
        let dead = path.with_extension("queue").join(format!("{:024}-{:010}-{:08}.ticket", 0, i32::MAX, 0));
        std::fs::write(&dead, b"{}").unwrap();
        drop(earlier);
        assert!(matches!(queue(&temp, &repo, "cas-46b9", Duration::from_millis(400)), TargetLockWait::Acquired(_)));
        assert!(!dead.exists(), "a dead waiter's ticket is removed");
        assert!(!delivery_merge_active(temp.path(), "cas-9cfc"), "a merge that left the queue is not active");
    }

    /// cas-38c3 review: one approved merge behind a single live holder that
    /// outlasts the wait bound (cas-8604 held main ~12 minutes) still lands.
    #[test]
    fn a_waiter_behind_one_long_live_holder_lands_instead_of_expiring_cas_38c3() {
        let temp = TempDir::new().unwrap();
        let repo = PathBuf::from("/repos/alpha/.git");
        let TargetLockWait::Acquired(first) = queue(&temp, &repo, "cas-8604", Duration::ZERO) else { panic!("first") };
        assert!(delivery_merge_active(temp.path(), "cas-8604"), "the holder is an active attempt");
        let waiter = std::thread::spawn({
            let (root, repo) = (temp.path().to_path_buf(), repo.clone());
            move || lock_delivery_target_for(&root, &repo, "main", &holder("cas-6527"),
                Duration::from_millis(500), |_, _| {}).unwrap()
        });
        std::thread::sleep(Duration::from_millis(1500));
        drop(first);
        assert!(matches!(waiter.join().unwrap(), TargetLockWait::Acquired(_)));
    }

    #[test]
    fn nonblocking_delivery_lock_observes_contention_and_release() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join(".git");
        let held = lock_delivery_target(temp.path(), &repo, "integration/project").unwrap();
        assert!(
            try_lock_delivery_target(temp.path(), &repo, "integration/project")
                .unwrap()
                .is_none()
        );
        drop(held);
        assert!(
            try_lock_delivery_target(temp.path(), &repo, "integration/project")
                .unwrap()
                .is_some()
        );
    }
}
