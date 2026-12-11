//! Long-lived processes (hub, factory daemon) read `config.toml` and session
//! records many times a second through unrelated callers. One read per file
//! version is enough.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fs_stamp::Stamp;

/// The file's text, reread whenever its stamp changes or is not settled.
pub fn read_cached_text(path: &Path) -> std::io::Result<Arc<str>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, Arc<str>)>>> = Mutex::new(None);
    let lock = || CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let stamp = crate::fs_stamp::settled(path);
    if let Some(stamp) = stamp
        && let Some((seen, text)) = lock().get_or_insert_default().get(path)
        && *seen == stamp
    {
        return Ok(text.clone());
    }
    // Read without the lock: a stalled file (a FIFO, a hung mount) must not
    // block every other caller's config read.
    let text: Arc<str> = std::fs::read_to_string(path)?.into();
    let mut cache = lock();
    let cache = cache.get_or_insert_default();
    match stamp {
        Some(stamp) if stamp != Stamp::default() => cache.insert(path.to_path_buf(), (stamp, text.clone())),
        _ => cache.remove(path),
    };
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::read_cached_text;

    #[test]
    fn rereads_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();
        assert_eq!(&*read_cached_text(&path).unwrap(), "a = 1\n");
        std::fs::write(&path, "a = 2\n").unwrap();
        assert_eq!(&*read_cached_text(&path).unwrap(), "a = 2\n", "same size, same clock tick");
        std::fs::remove_file(&path).unwrap();
        assert!(read_cached_text(&path).is_err());
    }
}
