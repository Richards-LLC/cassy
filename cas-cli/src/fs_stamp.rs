//! Change stamps that let polling loops skip work while nothing changed.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Size, inode, mtime and ctime (seconds and nanoseconds) of a path.
pub(crate) type Stamp = (u64, u64, i64, i64, i64, i64);

/// The path's stamp, or `None` when it changed in the last two seconds:
/// filesystem clocks are coarse, so a write in the same tick as a read can
/// keep the stamp that read saw. A missing path has a settled empty stamp.
/// Take the stamp before reading, so a write racing the read changes it.
pub(crate) fn settled(path: &Path) -> Option<Stamp> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Some(Stamp::default());
    };
    let age = meta.modified().ok()?.elapsed().ok()?;
    (age >= Duration::from_secs(2)).then(|| {
        (meta.len(), meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec())
    })
}

pub(crate) fn listed(dir: &Path, keep: fn(&Path) -> bool) -> std::io::Result<Vec<PathBuf>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, Vec<PathBuf>)>>> = Mutex::new(None);
    let lock = || CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = settled(dir);
    if let Some(stamp) = stamp
        && let Some((seen, paths)) = lock().get_or_insert_default().get(dir)
        && *seen == stamp
    {
        return Ok(paths.clone());
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if keep(&path) {
            paths.push(path);
        }
    }
    let mut cache = lock();
    let cache = cache.get_or_insert_default();
    match stamp {
        Some(stamp) if stamp != Stamp::default() => cache.insert(dir.to_path_buf(), (stamp, paths.clone())),
        _ => cache.remove(dir),
    };
    Ok(paths)
}
