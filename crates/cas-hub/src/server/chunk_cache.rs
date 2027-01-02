//! Retain lazy assets for tabs that outlive the hub binary that served them.

use crate::artifacts::paths::open_beneath;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

const RETENTION: Duration = Duration::from_secs(7 * 86400);

fn replace(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(bytes)?;
    temp.persist(path)?;
    Ok(())
}

pub(super) fn refresh(root: &Path, chunks: &[(&str, &[u8])]) -> anyhow::Result<()> {
    let dir = root.join("chunks");
    crate::hub::state::ensure_private_dir(&dir)?;
    // Start the grace period when a release is replaced, even after months of uptime.
    let manifest = dir.join("current");
    if manifest.is_file() {
        for name in fs::read_to_string(&manifest)?.lines() {
            if super::super::chunk_assets::content_type(name).is_some()
                && !chunks.iter().any(|&(current, _)| current == name)
                && let Ok(file) = open_beneath(root, &Path::new("chunks").join(name))
            {
                file.set_modified(SystemTime::now())?;
            }
        }
    }
    let mut names = String::new();
    for &(name, bytes) in chunks {
        replace(&dir.join(name), bytes)?;
        names.push_str(name);
        names.push('\n');
    }
    replace(&manifest, names.as_bytes())?;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if super::super::chunk_assets::content_type(&entry.file_name().to_string_lossy()).is_some()
            && entry.file_type()?.is_file()
            && entry.metadata()?.modified()?.elapsed().is_ok_and(|age| age > RETENTION)
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(super) fn read(root: &Path, name: &str) -> Option<Vec<u8>> {
    super::super::chunk_assets::content_type(name)?;
    let mut file = open_beneath(root, &Path::new("chunks").join(name)).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_chunks_survive_upgrade_then_expire() {
        let home = crate::hub::test_fixtures::private_tempdir();
        let root = home.path();
        let old = "chunk-viewer-AAAAAAAA.js";
        let path = root.join("chunks").join(old);
        let age = SystemTime::now() - RETENTION - Duration::from_secs(10);
        refresh(root, &[(old, b"old JS")]).unwrap();
        fs::File::open(&path).unwrap().set_modified(age).unwrap();
        let current: &[(&str, &[u8])] = &[("chunk-viewer-BBBBBBBB.js", b"new JS")];
        refresh(root, current).unwrap();
        assert_eq!(read(root, old).unwrap(), b"old JS");
        assert_eq!(read(root, current[0].0).unwrap(), b"new JS");
        fs::File::open(&path).unwrap().set_modified(age).unwrap();
        refresh(root, current).unwrap();
        assert!(!path.exists());
        assert!(read(root, "../current").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("chunks/current"), &path).unwrap();
            assert!(read(root, old).is_none());
        }
    }
}
