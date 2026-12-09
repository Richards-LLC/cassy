//! Long-lived processes (hub, factory daemon) read `config.toml` many times a
//! second through unrelated callers. One read per file version is enough.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fs_stamp::Stamp;

/// The file's text, reread whenever its stamp changes or is not settled.
pub fn read_config_text(path: &Path) -> std::io::Result<Arc<str>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, Arc<str>)>>> = Mutex::new(None);
    let stamp = crate::fs_stamp::settled(path);
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let cache = cache.get_or_insert_default();
    if let Some(stamp) = stamp
        && let Some((seen, text)) = cache.get(path)
        && *seen == stamp
    {
        return Ok(text.clone());
    }
    let text: Arc<str> = std::fs::read_to_string(path)?.into();
    match stamp {
        Some(stamp) if stamp != Stamp::default() => cache.insert(path.to_path_buf(), (stamp, text.clone())),
        _ => cache.remove(path),
    };
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::read_config_text;

    #[test]
    fn rereads_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();
        assert_eq!(&*read_config_text(&path).unwrap(), "a = 1\n");
        std::fs::write(&path, "a = 2\n").unwrap();
        assert_eq!(&*read_config_text(&path).unwrap(), "a = 2\n", "same size, same clock tick");
        std::fs::remove_file(&path).unwrap();
        assert!(read_config_text(&path).is_err());
    }
}
