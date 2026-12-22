//! The lock a worker's close shares and its shutdown holds alone.

use std::fs::{File, OpenOptions};
use std::path::Path;

/// These lock files are never unlinked: replacing an inode could admit a close
/// concurrently with teardown. File locks end with their owning process.
pub fn worker_lock(root: &Path, id: &str) -> Result<File, String> {
    use sha2::{Digest, Sha256};
    let directory = root.join("worker-close-locks");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(directory.join(format!("{}.lock", hex::encode(Sha256::digest(id.as_bytes())))))
        .map_err(|e| e.to_string())
}

/// Hold through signalling/retirement, not just admission. Force and recycle
/// cannot discard publication that has not reached its durable outcome yet.
pub fn shutdown_guards<'a>(root: &Path, workers: impl IntoIterator<Item = &'a str>) -> Result<Vec<File>, String> {
    workers.into_iter().map(|id| {
        try_shutdown_guard(root, id)?.ok_or_else(|| format!(
            "Worker {id} still owns a close or its outcome writer. Wait for CLOSE_OUTCOME, then retry shutdown. code=worker_close_pending"))
    }).collect()
}

pub fn try_shutdown_guard(root: &Path, id: &str) -> Result<Option<File>, String> {
    let lock = worker_lock(root, id)?;
    match fs2::FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(Some(lock)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}
