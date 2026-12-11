//! Change stamps that let polling loops skip work while nothing changed.
//!
//! Long-lived processes (hub, factory daemon) read `config.toml`, session
//! records and logs many times a second through unrelated callers. One read
//! per file version is enough.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Size, inode, mtime and ctime (seconds and nanoseconds) of a path.
pub type Stamp = (u64, u64, i64, i64, i64, i64);

/// The path's stamp, or `None` when it changed in the last two seconds:
/// filesystem clocks are coarse, so a write in the same tick as a read can
/// keep the stamp that read saw. A missing path has a settled empty stamp.
/// Take the stamp before reading, so a write racing the read changes it.
pub fn settled(path: &Path) -> Option<Stamp> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Some(Stamp::default());
    };
    let age = meta.modified().ok()?.elapsed().ok()?;
    (age >= Duration::from_secs(2)).then(|| {
        (meta.len(), meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec())
    })
}

pub fn listed(dir: &Path, keep: fn(&Path) -> bool) -> std::io::Result<Vec<PathBuf>> {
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

/// The file's text, reread whenever its stamp changes or is not settled.
pub fn read_cached_text(path: &Path) -> std::io::Result<Arc<str>> {
    cached(path, u64::MAX, || std::fs::read_to_string(path))
}

/// The whole lines in the last `limit` bytes of the file, reread whenever its
/// stamp changes or is not settled.
pub fn read_cached_tail_lines(path: &Path, limit: u64) -> std::io::Result<Arc<str>> {
    cached(path, limit, || {
        let mut file = std::fs::File::open(path)?;
        let start = file.metadata()?.len().saturating_sub(limit);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(match start {
            0 => text.into_owned(),
            _ => text.split_once('\n').map_or_else(String::new, |(_, lines)| lines.to_owned()),
        })
    })
}

fn cached(path: &Path, limit: u64, load: impl FnOnce() -> std::io::Result<String>) -> std::io::Result<Arc<str>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (u64, Stamp, Arc<str>)>>> = Mutex::new(None);
    let lock = || CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = settled(path);
    if let Some(stamp) = stamp
        && let Some((seen_limit, seen, text)) = lock().get_or_insert_default().get(path)
        && *seen_limit == limit
        && *seen == stamp
    {
        return Ok(text.clone());
    }
    // Read without the lock: a stalled file (a FIFO, a hung mount) must not
    // block every other caller's read.
    let text: Arc<str> = load()?.into();
    let mut cache = lock();
    let cache = cache.get_or_insert_default();
    match stamp {
        Some(stamp) if stamp != Stamp::default() => cache.insert(path.to_path_buf(), (limit, stamp, text.clone())),
        _ => cache.remove(path),
    };
    Ok(text)
}
