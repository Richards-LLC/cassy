//! Change stamps that let polling loops skip work while nothing changed.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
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
