//! Provenance for newly created private targets. Legacy output is never adopted.
//! The external lease survives target quarantine and is inherited by builders.
use super::*;
use cas_runtime::process_liveness::read_pid_starttime;
use cas_types::factory_scratch::{is_target_slot, target_slot_records, target_slots_dir, WORKER_TARGET_OWNERS};
use sha2::{Digest, Sha256};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

pub const MARKER: &str = ".cas-worker-target-owner";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    version: u32,
    worktree: PathBuf,
    worktree_dev: u64,
    worktree_ino: u64,
    target_dev: u64,
    target_ino: u64,
    lease_dev: u64,
    lease_ino: u64,
    pid: u32,
    start: u64,
    boot: String,
    active: bool,
    generation: String,
    #[serde(default)]
    released: bool,
    #[serde(default)]
    task_id: Option<String>,
    // A failed recycle must survive the next harness registration. Keep the
    // slot's evidence owner intact while this task uses the successor's slot.
    #[serde(default)]
    failed_handoff_task: Option<String>,
}

pub struct Lease {
    file: fs::File,
    record_path: PathBuf,
    lock_path: PathBuf,
    record: Record,
    builder: bool,
    removed_worktree: bool,
}

fn owned_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no pointer arguments or side effects.
    if metadata.uid() != unsafe { libc::geteuid() }
        || metadata.file_type().is_symlink()
        || (metadata.is_file() && metadata.nlink() != 1)
    {
        return Err(io::Error::other("unverifiable target ownership path"));
    }
    Ok(metadata)
}

fn private_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = owned_metadata(path)?;
    if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other("unverifiable target ownership path"));
    }
    Ok(metadata)
}

fn worktree_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = owned_metadata(path)?;
    // Git checkouts follow the host umask and may be group writable. Only
    // CAS-created target and provenance paths require private permissions.
    if !metadata.is_dir() || metadata.mode() & 0o002 != 0 {
        return Err(io::Error::other("unverifiable worker checkout"));
    }
    Ok(metadata)
}

fn target_is_ignored(worktree: &Path) -> io::Result<bool> {
    // Ownership-only fixtures have no Git checkout. Production checkouts must
    // ignore output already; never edit the operator's shared Git exclusions.
    if !worktree.join(".git").exists() {
        return Ok(true);
    }
    for path in ["target/".to_string(), format!("target/{MARKER}")] {
        let status = crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(["check-ignore", "-q", "--"])
            .arg(path)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .status()?;
        if status.code() == Some(1) {
            return Ok(false);
        }
        if !status.success() {
            return Err(io::Error::other(
                "cannot verify worker target ignore policy",
            ));
        }
    }
    Ok(true)
}

fn boot() -> io::Result<String> {
    #[cfg(target_os = "linux")]
    {
        Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(String::new())
    } // macOS start identity is an absolute timestamp.
}

fn owner_live(record: &Record) -> io::Result<bool> {
    if !record.active || record.boot != boot()? {
        return Ok(false);
    }
    if let Some(start) = read_pid_starttime(record.pid) {
        #[cfg(target_os = "linux")]
        if fs::read_to_string(format!("/proc/{}/stat", record.pid))?
            .rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().next())
            .is_some_and(|state| matches!(state, "Z" | "X"))
        {
            return Ok(false);
        }
        return Ok(start == record.start);
    }
    #[cfg(target_os = "linux")]
    {
        match fs::symlink_metadata(format!("/proc/{}", record.pid)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            _ => Err(io::Error::other(
                "target owner process identity unavailable",
            )),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: signal zero only probes existence; unknown identities retain output.
        if unsafe { libc::kill(record.pid as i32, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            Ok(false)
        } else {
            Err(io::Error::other(
                "target owner process identity unavailable",
            ))
        }
    }
}

/// A current `(dev, ino)` and the recorded one it must match.
type FileMatch = ((u64, u64), (u64, u64));

/// Whether every current file is the recorded one. macOS assigns volume device
/// numbers at boot, so a restart renumbers whole records: there, inodes may match
/// under new numbers only if every number changed and files that shared a volume
/// still do. One moved file is another volume. Callers also check the path and
/// generation marker.
fn same_files(files: &[FileMatch]) -> bool {
    files.iter().all(|(now, then)| now.1 == then.1)
        && (files.iter().all(|(now, then)| now.0 == then.0)
            || cfg!(target_os = "macos")
                && files.iter().all(|(now, then)| now.0 != then.0
                    && files.iter().all(|(other, before)| (now.0 == other.0) == (then.0 == before.0))))
}

fn write_record(path: &Path, record: &Record) -> io::Result<()> {
    use std::io::Write;
    let temporary = path.with_extension(format!("partial-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(record).map_err(io::Error::other)?)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(
            path.parent()
                .ok_or_else(|| io::Error::other("missing ownership parent"))?,
        )?
        .sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn owner_directory(cas_root: &Path, worktree: &Path) -> io::Result<PathBuf> {
    let cas_root = cas_root.canonicalize()?;
    let worktree = worktree.canonicalize().or_else(|error| {
        if crate::factory_scratch::removed_worker(&cas_root, worktree) {
            Ok(worktree.to_path_buf())
        } else {
            Err(error)
        }
    })?;
    let workers = crate::config::worktree_root_for_cas_root(&cas_root).canonicalize()?;
    if worktree.parent() != Some(workers.as_path()) {
        return Err(io::Error::other(
            "target ownership requires a private worker checkout",
        ));
    }
    let directory = cas_root.join(WORKER_TARGET_OWNERS);
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !private_metadata(&directory)?.is_dir() {
        return Err(io::Error::other("invalid ownership directory"));
    }
    Ok(directory)
}

pub fn slot_key(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    if is_target_slot(name) {
        return Some(name);
    }
    let (slot, suffix) = name.strip_prefix(QUARANTINE_PREFIX)?.rsplit_once("--")?;
    (is_target_slot(slot) && uuid::Uuid::parse_str(suffix).is_ok()).then_some(slot)
}

fn paths(cas_root: &Path, worktree: &Path, target: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let directory = owner_directory(cas_root, worktree)?;
    let key = slot_key(target).filter(|_| target.parent() == Some(slot_directory(cas_root).as_path()))
        .map(str::to_owned)
        .unwrap_or_else(|| hex::encode(Sha256::digest(worktree.as_os_str().as_encoded_bytes())));
    Ok((
        directory.join(format!("{key}.json")),
        directory.join(format!("{key}.lock")),
    ))
}

pub(super) fn slot_directory(cas_root: &Path) -> PathBuf {
    target_slots_dir(crate::factory_scratch::configured_scratch_root(cas_root).as_deref(), cas_root)
}

fn read_record(path: &Path) -> io::Result<Record> {
    private_metadata(path)?;
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

pub(super) fn slot_worktree(cas_root: &Path, path: &Path) -> Option<PathBuf> {
    if path.parent()? != slot_directory(cas_root) { return None; }
    let record = read_record(&cas_root.join(WORKER_TARGET_OWNERS)
        .join(format!("{}.json", slot_key(path)?))).ok()?;
    let workers = crate::config::worktree_root_for_cas_root(cas_root);
    let canonical_workers = workers.canonicalize().ok();
    let parent = record.worktree.parent()?;
    (parent == workers.as_path() || canonical_workers.as_deref() == Some(parent))
        .then_some(record.worktree)
}

pub fn assign_slot(cas_root: &Path, worktree: &Path, task_id: Option<&str>) -> io::Result<()> {
    let cas_root = cas_root.canonicalize()?;
    let worktree = worktree.canonicalize()?;
    let _allocator = lock_allocation(&cas_root, &worktree)?;

    let root = slot_directory(&cas_root);
    let mut available = Vec::new();
    for (slot, path) in target_slot_records(&cas_root) {
        let Ok(record) = read_record(&path) else { continue };
        let target = root.join(slot);
        if !record.released && record.worktree == worktree {
            if fs::symlink_metadata(&target).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
                release_missing_slot(&path, &record, &target)?;
                continue;
            }
            let mut lease = open_target(&cas_root, &worktree, &target, false)?
                .ok_or_else(|| io::Error::other("assigned build slot could not be verified"))?;
            lease.record.task_id = task_id.map(str::to_owned).or_else(|| lease.record.task_id.take());
            if task_id.is_some() {
                lease.record.failed_handoff_task = None;
            }
            return write_record(&lease.record_path, &lease.record);
        }
        if record.released && target.is_dir() {
            let same_task = task_id.is_some() && task_id == record.task_id.as_deref();
            available.push((!same_task, !target.join("debug").is_dir(), target, record));
        }
    }
    available.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    for (different_task, _, target, previous) in available {
        if different_task && previous.task_id.as_ref().is_some_and(|id| {
            crate::store::open_task_store_local(&cas_root).ok()
                .and_then(|store| store.get(id).ok()).is_some_and(|task| !task.is_terminal())
        }) {
            continue;
        }
        let Ok(Some(mut lease)) = open_target(&cas_root, &previous.worktree, &target, false) else { continue };
        if lease.record != previous || !lease.record.released { continue; }
        lease.bind_worktree(worktree, &target)?;
        lease.record.released = false;
        lease.record.task_id = task_id.map(str::to_owned);
        lease.record.failed_handoff_task = None;
        return write_record(&lease.record_path, &lease.record);
    }
    let target = root.join(format!("slot-{}", uuid::Uuid::new_v4().simple()));
    let mut lease = open_target(&cas_root, &worktree, &target, true)?
        .ok_or_else(|| io::Error::other("new build slot has no ownership record"))?;
    lease.record.task_id = task_id.map(str::to_owned);
    write_record(&lease.record_path, &lease.record)
}

fn release_missing_slot(record_path: &Path, record: &Record, target: &Path) -> io::Result<()> {
    let lock_path = record_path.with_extension("lock");
    let lock = OpenOptions::new().read(true).write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&lock_path)?;
    if let Err(error) = lock.try_lock_exclusive() {
        drop(lock);
        return Err(if error.kind() == io::ErrorKind::WouldBlock { held_lease_error(&lock_path) } else { error });
    }
    let (held, at_path) = (lock.metadata()?, private_metadata(&lock_path)?);
    let lease = (record.lease_dev, record.lease_ino);
    let mut current = read_record(record_path)?;
    if current != *record
        || !at_path.is_file()
        || !same_files(&[((held.dev(), held.ino()), lease)])
        || (at_path.dev(), at_path.ino()) != (held.dev(), held.ino())
        || !fs::symlink_metadata(target).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        return Err(io::Error::other("build slot assignment changed"));
    }
    current.released = true;
    write_record(record_path, &current)
}

pub(super) fn abandoned_slots(cas_root: &Path) -> Vec<(PathBuf, String, PathBuf)> {
    let root = slot_directory(cas_root);
    target_slot_records(cas_root).filter_map(|(slot, path)| {
        let record = read_record(&path).ok()?;
        let target = root.join(slot);
        if record.released || !target.is_dir() {
            return None;
        }
        Some((record.worktree, record.task_id?, target))
    }).collect()
}

pub(super) fn released_removed_slot(cas_root: &Path, target: &Path) -> Option<(PathBuf, Option<String>)> {
    if target.parent()? != slot_directory(cas_root) { return None; }
    let record = read_record(&cas_root.join(WORKER_TARGET_OWNERS)
        .join(format!("{}.json", slot_key(target)?))).ok()?;
    if !record.released || !crate::factory_scratch::removed_worker(cas_root, &record.worktree) {
        return None;
    }
    Some((record.worktree, record.task_id))
}

fn lock_allocation(cas_root: &Path, worktree: &Path) -> io::Result<fs::File> {
    let allocator = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(owner_directory(cas_root, worktree)?.join("slot-allocation.lock"))?;
    allocator.lock_exclusive()?;
    Ok(allocator)
}

/// Moves a predecessor's unreleased same-task slot to its successor, output intact.
/// `Err` names what still holds it.
pub(super) fn adopt_predecessor_slot(
    cas_root: &Path,
    predecessor: &Path,
    successor: &Path,
    task_id: &str,
    in_use: impl Fn(&Path, &[i32]) -> bool,
) -> io::Result<Result<(), String>> {
    let _allocator = lock_allocation(cas_root, successor)?;
    if super::retirement::registered_live_owner(cas_root, predecessor)? {
        return Ok(Err("predecessor has a live registration or process group".into()));
    }
    let Some((slot, _)) = target_slot_records(cas_root).find(|(_, path)| read_record(path).is_ok_and(|record| {
        !record.released && record.worktree == predecessor && record.task_id.as_deref() == Some(task_id)
    })) else {
        return Ok(Err("predecessor slot assignment changed".into()));
    };
    let target = slot_directory(cas_root).join(slot);
    let mut lease = match open_target(cas_root, predecessor, &target, false) {
        Ok(Some(lease)) => lease,
        Ok(None) => return Ok(Err("predecessor slot ownership is unverified".into())),
        Err(error) => return Ok(Err(format!("predecessor slot lease: {error}"))),
    };
    if in_use(&target, &[lease.fd()]) {
        return Ok(Err("a live process uses the slot target or process evidence is unavailable".into()));
    }
    lease.bind_worktree(successor.to_path_buf(), &target)?;
    lease.record.failed_handoff_task = None;
    write_record(&lease.record_path, &lease.record).map(Ok)
}

/// Other workers' slots for one task. A live worker keeps its slot while a
/// successor takes another, so several can exist at once.
#[derive(Default)]
pub(super) struct Predecessors {
    /// Assigned to a worker that is no longer live, in stable order.
    pub closed: Vec<PathBuf>,
    pub live: Option<PathBuf>,
    pub released: bool,
}

pub(super) fn predecessors(
    cas_root: &Path,
    worktree: &Path,
    task_id: &str,
    has_own_slot: bool,
) -> io::Result<Predecessors> {
    let slots = slot_directory(cas_root);
    let mut records: Vec<_> = target_slot_records(cas_root)
        // Giving up a build slot is only worthwhile for one that has output.
        .filter(|(name, _)| !has_own_slot || slots.join(name).is_dir())
        .filter_map(|(_, path)| read_record(&path).ok())
        .filter(|record| record.worktree != worktree && record.task_id.as_deref() == Some(task_id))
        .map(|record| (record.worktree, record.released))
        .collect();
    records.sort();
    records.dedup();
    let mut found = Predecessors::default();
    for (predecessor, released) in records {
        if released {
            found.released = true;
        } else if super::retirement::registered_live_owner(cas_root, &predecessor)? {
            found.live.get_or_insert(predecessor);
        } else {
            found.closed.push(predecessor);
        }
    }
    Ok(found)
}

pub(super) fn holds_slot_for(cas_root: &Path, worktree: &Path, task_id: &str) -> bool {
    target_slot_records(cas_root).filter_map(|(_, path)| read_record(&path).ok())
        .any(|record| !record.released && record.worktree == worktree && record.task_id.as_deref() == Some(task_id))
}

pub(super) fn displaced_slot_artifact_owner(
    cas_root: &Path,
    worktree: &Path,
    task_id: &str,
) -> io::Result<Option<String>> {
    let target = crate::factory_scratch::worker_target_dir(worktree);
    if slot_key(&target).is_none() {
        return Ok(None);
    }
    let worktree = worktree.canonicalize()?;
    let (record, _) = paths(cas_root, &worktree, &target)?;
    let current = read_record(&record)?;
    if current.released || current.worktree != worktree {
        return Err(io::Error::other("build slot assignment changed"));
    }
    if current.task_id.as_deref() == Some(task_id)
        || current.failed_handoff_task.as_deref() == Some(task_id)
    {
        return Ok(None);
    }
    let slots = slot_directory(cas_root);
    let has_predecessor = target_slot_records(cas_root).any(|(name, path)| {
        read_record(&path).is_ok_and(|record| {
            record.worktree != worktree && record.task_id.as_deref() == Some(task_id)
                && slots.join(name).is_dir()
        })
    });
    Ok(has_predecessor.then(|| current.task_id.unwrap_or_else(|| "_retired-workers".to_owned())))
}

pub fn bind_task(cas_root: &Path, worktree: &Path, task_id: &str) -> io::Result<bool> {
    let cas_root = cas_root.canonicalize()?;
    if displaced_slot_artifact_owner(&cas_root, worktree, task_id)?.is_some() {
        let worktree = worktree.canonicalize()?;
        let found = predecessors(&cas_root, &worktree, task_id, true)?;
        for predecessor in &found.closed {
            match for_retirement(&cas_root, predecessor) {
                Ok(Some(_)) => return Ok(true),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        return Ok(found.closed.is_empty() && found.released);
    }
    let target = crate::factory_scratch::worker_target_dir(worktree);
    if slot_key(&target).is_some() && let Some(mut lease) = for_retirement(&cas_root, worktree)? {
        if lease.record.task_id.as_deref() == Some(task_id)
            || lease.record.failed_handoff_task.as_deref() == Some(task_id)
        {
            return Ok(false);
        }
        lease.record.task_id = Some(task_id.to_owned());
        lease.record.failed_handoff_task = None;
        write_record(&lease.record_path, &lease.record)?;
    }
    Ok(false)
}

pub(super) fn keep_own_slot_after_failed_handoff(
    cas_root: &Path,
    worktree: &Path,
    task_id: &str,
) -> io::Result<()> {
    let target = crate::factory_scratch::worker_target_dir(worktree);
    if slot_key(&target).is_none() {
        return Err(io::Error::other("successor has no private build slot"));
    }
    let mut lease = for_retirement(cas_root, worktree)?
        .ok_or_else(|| io::Error::other("successor build slot ownership is unverified"))?;
    lease.record.failed_handoff_task = Some(task_id.to_owned());
    write_record(&lease.record_path, &lease.record)
}

pub fn release_unlaunched_slot(worktree: &Path) -> io::Result<()> {
    let Some(root) = cas_types::factory_scratch::managed_worktree_store(worktree) else { return Ok(()) };
    if slot_key(&crate::factory_scratch::worker_target_dir(worktree)).is_some()
        && let Some(mut lease) = for_retirement(root, worktree)?
        && !super::retirement::registered_live_owner(root, &lease.record.worktree)?
    {
        lease.release_slot(None)?;
    }
    Ok(())
}

/// Must precede seed data or Cargo. Existing unmarked targets remain legacy.
pub fn acquire(cas_root: &Path, worktree: &Path) -> io::Result<Option<Lease>> {
    // Review output is owned and collected with its entire disposable checkout.
    if crate::factory_review_scratch::is_managed_checkout(cas_root, worktree) {
        return Ok(None);
    }
    let mut lease = open(cas_root, worktree, true)?;
    if let Some(lease) = lease.as_mut() {
        lease.record.pid = std::process::id();
        lease.record.start = read_pid_starttime(lease.record.pid)
            .ok_or_else(|| io::Error::other("builder start identity unavailable"))?;
        lease.record.boot = boot()?;
        lease.record.active = true;
        write_record(&lease.record_path, &lease.record)?;
        lease.builder = true;
    }
    Ok(lease)
}

pub fn for_retirement(cas_root: &Path, worktree: &Path) -> io::Result<Option<Lease>> {
    open(cas_root, worktree, false)
}

/// Identify a held lease's original live builder without adopting or changing
/// its provenance. Inherited survivors alone cannot qualify for a recycle wait.
pub fn builder_identity(cas_root: &Path, worktree: &Path) -> io::Result<Option<(u32, u64)>> {
    let worktree = worktree.canonicalize()?;
    let target = crate::factory_scratch::worker_target_dir(&worktree);
    let (record_path, lock_path) = paths(cas_root, &worktree, &target)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;
    match file.try_lock_exclusive() {
        Ok(()) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(error),
    }
    private_metadata(&record_path)?;
    let record = serde_json::from_slice(&fs::read(&record_path)?).map_err(io::Error::other)?;
    let lease = Lease {
        file, record_path, lock_path, record, builder: false, removed_worktree: false,
    };
    if lease.record.worktree == worktree
        && lease.revalidate(&target)?
        && owner_live(&lease.record)?
    {
        Ok(Some((lease.record.pid, lease.record.start)))
    } else {
        Ok(None)
    }
}

/// Caller has already validated the exact managed target/quarantine layout.
/// The durable inode/generation record still has to match this actual target.
pub(super) fn for_gc(cas_root: &Path, worktree: &Path, target: &Path) -> io::Result<Option<Lease>> {
    let lease = open_target(cas_root, worktree, target, false)?;
    if slot_key(target).is_some() && lease.as_ref().is_some_and(|lease| !lease.record.released) {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "build slot is assigned"));
    }
    Ok(lease)
}

fn open(cas_root: &Path, worktree: &Path, create: bool) -> io::Result<Option<Lease>> {
    let worktree = worktree.canonicalize()?;
    let target = crate::factory_scratch::worker_target_dir(&worktree);
    open_target(cas_root, &worktree, &target, create)
}

pub(super) fn open_target(
    cas_root: &Path,
    worktree: &Path,
    target: &Path,
    create: bool,
) -> io::Result<Option<Lease>> {
    let removed_worktree = !create
        && relocated_target(worktree, target)
        && crate::factory_scratch::removed_worker(cas_root, worktree);
    let worktree = if removed_worktree {
        worktree.to_path_buf()
    } else {
        worktree.canonicalize()?
    };
    let relocated = crate::factory_scratch::is_relocated(&worktree, &target);
    if fs::symlink_metadata(&target)
        .is_ok_and(|metadata| !metadata.is_dir() || metadata.file_type().is_symlink())
    {
        return Err(io::Error::other("private target must be a real directory"));
    }
    // A relocated target is outside the checkout, so Git never sees it.
    if create && !relocated && !target.exists() && !target_is_ignored(&worktree)? {
        tracing::warn!(worktree = %worktree.display(), "worker target is not ignored; using legacy output without ownership; retirement disabled");
        return Ok(None);
    }
    let (record_path, lock_path) = paths(cas_root, &worktree, target)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;
    let lock_meta = private_metadata(&lock_path)?;
    if !lock_meta.is_file() || file.metadata()?.ino() != lock_meta.ino() {
        return Err(io::Error::other("invalid target lease"));
    }
    if let Err(error) = file.try_lock_exclusive() {
        // The contender opened this inode too, but does not own its lock.
        // Close that descriptor before observing the actual inherited holders.
        drop(file);
        return Err(if error.kind() == io::ErrorKind::WouldBlock {
            held_lease_error(&lock_path)
        } else {
            error
        });
    }
    let fresh = if create {
        if let Some(parent) = target.parent().filter(|_| relocated) {
            fs::create_dir_all(parent)?;
        }
        match fs::DirBuilder::new().mode(0o700).create(&target) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error),
        }
    } else {
        false
    };
    if fresh {
        let tree = worktree_metadata(&worktree)?;
        let data = private_metadata(&target)?;
        let record = Record {
            version: 1,
            worktree: worktree.clone(),
            worktree_dev: tree.dev(),
            worktree_ino: tree.ino(),
            target_dev: data.dev(),
            target_ino: data.ino(),
            lease_dev: lock_meta.dev(),
            lease_ino: lock_meta.ino(),
            pid: std::process::id(),
            start: read_pid_starttime(std::process::id())
                .ok_or_else(|| io::Error::other("creator start identity unavailable"))?,
            boot: boot()?,
            active: true,
            generation: uuid::Uuid::new_v4().to_string(),
            released: false,
            task_id: None,
            failed_handoff_task: None,
        };
        use std::io::Write;
        let mut marker = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(target.join(MARKER))?;
        marker.write_all(record.generation.as_bytes())?;
        marker.sync_all()?;
        fs::File::open(&target)?.sync_all()?;
        // The directory holding the target entry: the checkout when in-tree.
        fs::File::open(target.parent().unwrap_or(&worktree))?.sync_all()?;
        // Durable external provenance exists before any build data is written.
        write_record(&record_path, &record)?;
    }
    let record = match read_record(&record_path) {
        Ok(record) => record,
        Err(error) => {
            if target.join(MARKER).exists() {
                return Err(error);
            }
            return Ok(None);
        }
    };
    if record.worktree != worktree || (create && record.released) {
        if slot_key(target).is_some() {
            return Err(io::Error::other("build slot assignment changed"));
        }
        return Ok(None);
    }
    let mut lease = Lease {
        file,
        record_path,
        lock_path,
        record,
        builder: false,
        removed_worktree,
    };
    if !lease.revalidate(&target).unwrap_or(false) {
        if target.join(MARKER).exists() {
            return Err(io::Error::other(
                "target ownership changed or is unverifiable",
            ));
        }
        return Ok(None);
    }
    if !fresh && owner_live(&lease.record)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "target owner is still live",
        ));
    }
    lease.builder = fresh;
    Ok(Some(lease))
}

impl Lease {
    /// Point a verified slot at `worktree`, recording today's device numbers
    /// for all three files so the record stays consistent.
    fn bind_worktree(&mut self, worktree: PathBuf, target: &Path) -> io::Result<()> {
        let tree = worktree_metadata(&worktree)?;
        self.record.worktree = worktree;
        self.record.worktree_dev = tree.dev();
        self.record.worktree_ino = tree.ino();
        self.record.target_dev = private_metadata(target)?.dev();
        self.record.lease_dev = self.file.metadata()?.dev();
        Ok(())
    }

    pub(super) fn release_slot(&mut self, task_id: Option<&str>) -> io::Result<()> {
        self.record.released = true;
        self.record.task_id = task_id.map(str::to_owned).or_else(|| self.record.task_id.take());
        write_record(&self.record_path, &self.record)
    }

    pub(super) fn sole_assignment_for(&self, cas_root: &Path, task_id: &str) -> bool {
        !self.record.released
            && self.record.task_id.as_deref() == Some(task_id)
            && !target_slot_records(cas_root).any(|(_, path)| {
                path.file_name() != self.record_path.file_name()
                    && read_record(&path).is_ok_and(|other| {
                        !other.released && other.worktree == self.record.worktree
                    })
            })
    }

    pub fn revalidate(&self, actual_target: &Path) -> io::Result<bool> {
        let mut files: Vec<FileMatch> = Vec::new();
        let tree_matches = if self.record.released {
            true
        } else if self.removed_worktree {
            let cas_root = self
                .record_path
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| io::Error::other("missing ownership store"))?;
            crate::factory_scratch::removed_worker(cas_root, &self.record.worktree)
        } else {
            let tree = worktree_metadata(&self.record.worktree)?;
            files.push(((tree.dev(), tree.ino()), (self.record.worktree_dev, self.record.worktree_ino)));
            true
        };
        let target = private_metadata(actual_target)?;
        let lock = self.file.metadata()?;
        let current_lock = private_metadata(&self.lock_path)?;
        files.push(((target.dev(), target.ino()), (self.record.target_dev, self.record.target_ino)));
        files.push(((lock.dev(), lock.ino()), (self.record.lease_dev, self.record.lease_ino)));
        let marker = actual_target.join(MARKER);
        if !private_metadata(&marker)?.is_file() {
            return Ok(false);
        }
        private_metadata(&self.record_path)?;
        let current: Record =
            serde_json::from_slice(&fs::read(&self.record_path)?).map_err(io::Error::other)?;
        Ok(self.record.version == 1
            && self.record.start != 0
            && current == self.record
            && fs::read_to_string(marker)? == self.record.generation
            && tree_matches
            && target.is_dir()
            && current_lock.is_file()
            && same_files(&files)
            && (current_lock.dev(), current_lock.ino()) == (lock.dev(), lock.ino()))
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    /// Slot/lane locks stay CLOEXEC; only this output lifetime lease is inherited.
    pub fn inherit(&self, command: &mut crate::bounded_process::Command) {
        let fd = self.fd();
        // cas-4ad0: name the fd, so the test runner can close it.
        command.env(LEASE_FD_ENV, fd.to_string());
        // SAFETY: pre_exec only calls async-signal-safe fcntl; fd is held until wait.
        unsafe {
            command.pre_exec(move || {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

/// cas-4ad0: environment variable naming the inherited lease fd, so the
/// test runner wrapper can close it before a test binary starts.
pub const LEASE_FD_ENV: &str = "CAS_TARGET_LEASE_FD";

/// cas-4ad0: Cargo's target runner for test binaries in a capped worker
/// check. Cargo, rustc and build scripts keep the inherited output lease
/// (cas-f96d); a test binary, and anything it leaks, must not, or a leaked
/// fake server would lock the worktree out (EAGAIN) until killed.
pub const RELEASE_RUNNER: &str = r#"#!/bin/bash
# Bash is required here: dash mishandles dynamically selected fds >= 10 in eval.
# cas-4ad0: close the inherited worker target lease before a test binary runs.
case "${CAS_TARGET_LEASE_FD:-}" in
  ''|*[!0-9]*) ;;
  *) eval "exec ${CAS_TARGET_LEASE_FD}>&-" ;;
esac
unset CAS_TARGET_LEASE_FD
exec "$@"
"#;

/// cas-4ad0: write [`RELEASE_RUNNER`] into `dir` (0700) and return its path.
pub fn write_release_runner(dir: &Path) -> io::Result<PathBuf> {
    write_executable(dir, "release-target-lease-runner.sh", RELEASE_RUNNER)
}

/// cas-5b1144f9: the shared sccache server remembers the first compiler path it
/// sees. A worker check's PATH names rustc through a per-run symlink that is
/// deleted with the run, so hand sccache the permanent file behind it. When
/// that file has another name (a rustup proxy dispatches on argv[0]), run the
/// compiler without sccache.
pub fn write_sccache_wrapper(dir: &Path) -> io::Result<PathBuf> {
    let entry = r#"if [[ ! -x "$CAS_WORKER_SCCACHE" ]]; then exec "$@"; fi
if [[ -n "${CAS_WORKER_SANDBOX_SCCACHE_DIR:-}" ]]; then
  export TMPDIR="$CAS_WORKER_SANDBOX_SCCACHE_DIR"
  export SCCACHE_SERVER_UDS="$TMPDIR/s"
  export SCCACHE_DIR="$TMPDIR/cache"
else
  export TMPDIR=/tmp
fi
compiler="$(type -P -- "$1")"
while [[ -L "$compiler" ]]; do
  link="$(readlink "$compiler")"
  [[ "$link" == /* ]] || link="${compiler%/*}/$link"
  compiler="$link"
done
if [[ -x "$compiler" && "${compiler##*/}" == "${1##*/}" ]]; then
  set -- "$CAS_WORKER_SCCACHE" "$compiler" "${@:2}"
else
  exec "$@"
fi
"#;
    write_executable(dir, "worker-sccache-wrapper.sh", &RELEASE_RUNNER.replacen("#!/bin/bash\n", &format!("#!/bin/bash\n{entry}"), 1))
}

fn write_executable(dir: &Path, name: &str, content: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let temp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&temp, content)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o700))?;
    fs::rename(&temp, &path)?;
    Ok(path)
}

/// cas-4ad0: the `CARGO_TARGET_<HOST>_RUNNER` variable for this host, which
/// Cargo and nextest use to start test binaries (not build scripts).
pub fn host_runner_env() -> Option<String> {
    let vendor_os = if cfg!(target_os = "linux") {
        if cfg!(target_env = "musl") {
            "unknown-linux-musl"
        } else {
            "unknown-linux-gnu"
        }
    } else if cfg!(target_os = "macos") {
        "apple-darwin"
    } else {
        return None;
    };
    let triple = format!("{}-{vendor_os}", std::env::consts::ARCH);
    Some(format!(
        "CARGO_TARGET_{}_RUNNER",
        triple.to_uppercase().replace('-', "_")
    ))
}

/// cas-4ad0: processes holding an open descriptor on `lock_path` (Linux
/// `/proc`; elsewhere unknown, so empty).
pub fn lease_holders(lock_path: &Path) -> Vec<u32> {
    let mut holders = Vec::new();
    let wanted = lock_path
        .canonicalize()
        .unwrap_or_else(|_| lock_path.to_path_buf());
    let Ok(processes) = fs::read_dir("/proc") else {
        return holders;
    };
    for process in processes.flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        if fds
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|target| target == wanted))
        {
            holders.push(pid);
        }
    }
    holders.sort_unstable();
    holders
}

fn held_lease_error(lock_path: &Path) -> io::Error {
    let holders = lease_holders(lock_path);
    let holders = if holders.is_empty() {
        "an unidentified process".to_string()
    } else {
        format!(
            "pid {}",
            holders
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!(
            "worker target lease {} is held by {holders}; a build or a leaked test process \
             still uses this worktree's target. Wait for it, or kill a leaked process, then retry",
            lock_path.display()
        ),
    )
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.builder {
            self.record.active = false;
            if let Err(error) = write_record(&self.record_path, &self.record) {
                tracing::warn!(%error, "target ownership remains active; reclamation deferred");
            }
        }
        // Do not explicitly unlock: inherited descendants must keep the lease.
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        let worker = root.join("worktrees/worker");
        fs::create_dir_all(&worker).unwrap();
        // Reproduce ordinary Git checkout permissions under umask 0002,
        // without changing the process-wide umask in parallel tests.
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o775)).unwrap();
        (temp, root, worker)
    }

    #[test]
    fn sccache_outlives_the_run_that_started_it_cas_5b1144f9() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let wrapper = write_sccache_wrapper(root).unwrap();
        // Like the shared server: keep using the first compiler path it saw.
        let sccache = write_executable(root, "sccache", r#"#!/bin/bash
server="${0%/*}/server"
[[ -e "$server" ]] || type -P -- "$1" > "$server"
exec "$(cat "$server")" "${@:2}"
"#).unwrap();
        let report = "#!/bin/bash\nprintf '%s|' \"${0##*/}\" \"$@\"\n";
        let rustc = write_executable(&root.join("toolchain"), "rustc", report).unwrap();
        let rustup = write_executable(&root.join("cargo"), "rustup", report).unwrap();
        // Each run reaches its compiler through a symlink deleted with the run.
        let run = |target: &Path| {
            let bin = tempfile::tempdir_in(root).unwrap();
            std::os::unix::fs::symlink(target, bin.path().join("rustc")).unwrap();
            let output = std::process::Command::new(&wrapper)
                .args(["rustc", "--crate-name", "a b", ""])
                .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
                .env("CAS_WORKER_SCCACHE", &sccache)
                .env_remove("CAS_WORKER_SANDBOX_SCCACHE_DIR")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(run(&rustc), "rustc|--crate-name|a b||");
        assert_eq!(run(&rustc), "rustc|--crate-name|a b||");
        // A rustup proxy must still be called as rustc, not as rustup.
        fs::remove_file(root.join("server")).unwrap();
        assert_eq!(run(&rustup), "rustc|--crate-name|a b||");
        assert_eq!(run(&rustup), "rustc|--crate-name|a b||");
    }

    #[test]
    fn provenance_precedes_data_and_never_adopts_legacy_cas_f96d() {
        let (_temp, root, worker) = fixture();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        let record_path = lease.record_path.clone();
        assert!(
            fs::read_dir(worker.join("target"))
                .unwrap()
                .all(|entry| entry.unwrap().file_name() == MARKER)
        );
        assert!(lease.revalidate(&worker.join("target")).unwrap());
        assert_eq!(
            lease.record.start,
            read_pid_starttime(std::process::id()).unwrap()
        );
        assert!(for_retirement(&root, &worker).is_err());
        drop(lease);
        assert!(for_retirement(&root, &worker).unwrap().is_some());
        fs::rename(worker.join("target"), worker.join("old-target")).unwrap();
        fs::create_dir(worker.join("target")).unwrap();
        fs::write(worker.join("target/legacy-output"), b"legacy").unwrap();
        // Model filesystem inode reuse: all inode fields can match the new
        // legacy directory, but its missing generation marker still refuses.
        let mut record: Record = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        let reused = fs::metadata(worker.join("target")).unwrap();
        record.target_dev = reused.dev();
        record.target_ino = reused.ino();
        write_record(&record_path, &record).unwrap();
        // Even an old marker at this path cannot adopt a replacement inode.
        assert!(acquire(&root, &worker).unwrap().is_none());
        assert!(for_retirement(&root, &worker).unwrap().is_none());
        assert_eq!(
            fs::read(worker.join("target/legacy-output")).unwrap(),
            b"legacy"
        );
    }

    #[test]
    fn start_identity_and_replaced_lease_defeat_reuse_cas_f96d() {
        let (_temp, root, worker) = fixture();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        let path = lease.record_path.clone();
        let lock = lease.lock_path.clone();
        let mut record = lease.record.clone();
        drop(lease);
        record.active = true;
        write_record(&path, &record).unwrap();
        assert!(for_retirement(&root, &worker).is_err()); // matching live owner
        record.start += 1; // same PID, different process instance
        write_record(&path, &record).unwrap();
        let dead = for_retirement(&root, &worker).unwrap().unwrap();
        let renamed = worker.join("quarantined-target");
        fs::rename(worker.join("target"), &renamed).unwrap();
        assert!(dead.revalidate(&renamed).unwrap());
        drop(dead);
        fs::rename(&renamed, worker.join("target")).unwrap();
        // One file on another volume is not a renumbered one, on any host.
        record.target_dev += 1;
        write_record(&path, &record).unwrap();
        assert!(for_retirement(&root, &worker).is_err());
        record.target_dev -= 1;
        // A macOS restart renumbers the volume; elsewhere it is another disk.
        for dev in [&mut record.worktree_dev, &mut record.target_dev, &mut record.lease_dev] {
            *dev += 1;
        }
        write_record(&path, &record).unwrap();
        assert_eq!(for_retirement(&root, &worker).is_ok(), cfg!(target_os = "macos"));
        for dev in [&mut record.worktree_dev, &mut record.target_dev, &mut record.lease_dev] {
            *dev -= 1;
        }
        write_record(&path, &record).unwrap();
        let dead = for_retirement(&root, &worker).unwrap().unwrap();
        fs::rename(worker.join("target"), &renamed).unwrap();
        fs::remove_file(&lock).unwrap();
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!dead.revalidate(&renamed).unwrap());
    }

    #[test]
    fn group_writable_checkout_keeps_provenance_private_cas_f96d() {
        let (_temp, root, worker) = fixture();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        let record = lease.record_path.clone();
        let lock = lease.lock_path.clone();
        let target = worker.join("target");
        let marker = target.join(MARKER);
        let owners = record.parent().unwrap().to_path_buf();
        assert_eq!(fs::metadata(&worker).unwrap().mode() & 0o777, 0o775);
        for (path, mode) in [
            (&target, 0o700),
            (&owners, 0o700),
            (&record, 0o600),
            (&lock, 0o600),
            (&marker, 0o600),
        ] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, mode);
        }
        drop(lease);
        // Group write is allowed only on the checkout, never on target or
        // provenance files. Each independent mutation must retain output.
        for (path, private_mode) in [
            (&target, 0o700),
            (&owners, 0o700),
            (&record, 0o600),
            (&lock, 0o600),
            (&marker, 0o600),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(private_mode | 0o020)).unwrap();
            assert!(
                for_retirement(&root, &worker).is_err(),
                "{} must remain private",
                path.display()
            );
            fs::set_permissions(path, fs::Permissions::from_mode(private_mode)).unwrap();
            assert!(for_retirement(&root, &worker).unwrap().is_some());
        }
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            for_retirement(&root, &worker).is_err(),
            "world-writable checkout remains unverifiable"
        );
    }

    /// cas-4ad0: a test binary started through the release runner closes
    /// the inherited lease first, so a grandchild that outlives the run (a
    /// leaked fake server) no longer locks the worktree out.
    #[test]
    fn leaked_test_grandchild_does_not_hold_the_target_lease_cas_4ad0() {
        use std::io::BufRead;
        let (_temp, root, worker) = fixture();
        let runner = write_release_runner(&root.join("worker-check-slots")).unwrap();
        let fd_guards: Vec<_> = (0..16)
            .map(|_| fs::File::open("/dev/null").unwrap())
            .collect();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        assert!(lease.fd() >= 10, "fd guards must force a two-digit lease fd");
        let lock_path = lease.lock_path.clone();
        // The runner execs the "test binary", which leaks a sleeping child.
        let mut command = crate::bounded_process::Command::new(&runner);
        command
            .args(["sh", "-c", "sleep 30 </dev/null >/dev/null 2>&1 & echo $!"])
            .stdout(std::process::Stdio::piped());
        lease.inherit(&mut command);
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: i32 = line.trim().parse().unwrap();
        assert!(child.wait().unwrap().success());
        drop(lease);
        let reacquired = for_retirement(&root, &worker);
        let holders = lease_holders(&lock_path);
        // SAFETY: kill only signals the grandchild this test started.
        unsafe { libc::kill(grandchild, libc::SIGKILL) };
        assert!(
            reacquired.is_ok_and(|lease| lease.is_some()),
            "a leaked test grandchild still holds the lease"
        );
        assert!(!holders.contains(&(grandchild as u32)), "{holders:?}");
        drop(fd_guards);
    }

    /// cas-4ad0: a held lease refuses with the lock path and the holder PID,
    /// not a bare "Resource temporarily unavailable (os error 11)".
    #[cfg(target_os = "linux")]
    #[test]
    fn held_lease_refusal_names_lock_path_and_holder_cas_4ad0() {
        use std::io::BufRead;
        let (_temp, root, worker) = fixture();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        let lock_path = lease.lock_path.clone();
        let mut command = crate::bounded_process::Command::new("sh");
        command
            .args(["-c", "echo ready; read release"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        lease.inherit(&mut command);
        let mut holder = command.spawn().unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(holder.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        drop(lease);
        let refusal = for_retirement(&root, &worker).err().map(|error| error.to_string());
        let holders = lease_holders(&lock_path);
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(holders.contains(&holder.id()), "{holders:?}");
        let refusal = refusal.expect("the held lease refuses");
        assert!(refusal.contains(&lock_path.display().to_string()), "{refusal}");
        assert!(refusal.contains(&holder.id().to_string()), "{refusal}");
    }

    #[test]
    fn host_runner_env_names_this_targets_cargo_runner_cas_4ad0() {
        let name = host_runner_env().expect("supported host");
        assert!(name.starts_with("CARGO_TARGET_") && name.ends_with("_RUNNER"), "{name}");
        assert_eq!(name, name.to_uppercase());
        assert!(!name.contains('-'), "{name}");
        assert!(name.contains(&std::env::consts::ARCH.to_uppercase()), "{name}");
    }

    #[test]
    fn inherited_builder_lease_survives_runner_drop_cas_f96d() {
        use std::io::BufRead;
        let (_temp, root, worker) = fixture();
        let lease = acquire(&root, &worker).unwrap().unwrap();
        let mut command = crate::bounded_process::Command::new("sh");
        command
            .args(["-c", "echo ready; read release"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        lease.inherit(&mut command);
        let mut child = command.spawn().unwrap();
        let mut ready = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        drop(lease);
        let retained = for_retirement(&root, &worker).is_err();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            retained,
            "descendant must retain the inherited output lease"
        );
        assert!(for_retirement(&root, &worker).unwrap().is_some());
    }
}
