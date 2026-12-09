//! Long-lived processes (hub, factory daemon) read `config.toml` many times a
//! second through unrelated callers. One read per file version is enough.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type Stamp = (u64, u64, i64, i64, i64, i64);

/// The file's text, reread only when its size, inode, mtime or ctime changes.
/// The stamp is taken before the read, so a write racing the read is caught by
/// the next call. Filesystem clocks are coarse, so a file changed in the last
/// two seconds is always reread (a same-size rewrite can keep its stamp).
pub fn read_config_text(path: &Path) -> std::io::Result<Arc<str>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, Arc<str>)>>> = Mutex::new(None);
    let meta = std::fs::metadata(path)?;
    let stamp = (meta.len(), meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec());
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let settled = meta.modified().ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age >= std::time::Duration::from_secs(2));
    if settled
        && let Some((seen, text)) = cache.get_or_insert_default().get(path)
        && *seen == stamp
    {
        return Ok(text.clone());
    }
    let text: Arc<str> = std::fs::read_to_string(path)?.into();
    cache.get_or_insert_default().insert(path.to_path_buf(), (stamp, text.clone()));
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::read_config_text;

    #[test]
    fn rereads_only_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();
        assert_eq!(&*read_config_text(&path).unwrap(), "a = 1\n");
        std::fs::write(&path, "a = 2\n").unwrap();
        assert_eq!(&*read_config_text(&path).unwrap(), "a = 2\n", "same size, new write");
        std::fs::remove_file(&path).unwrap();
        assert!(read_config_text(&path).is_err());
    }
}
