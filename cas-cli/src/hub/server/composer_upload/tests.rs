use crate::hub::server::{open_preview, preview_hashes, save};
use std::fs::File;

/// cas-a4c4: a ticket and every content request reuse one verified digest;
/// a changed file is hashed again and refused.
#[test]
fn open_preview_hashes_each_upload_once_per_change() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project/.cas");
    std::fs::create_dir_all(&root).unwrap();
    let artifacts = temp.path().join("artifacts");
    std::fs::write(
        root.join("config.toml"),
        format!(
            "[factory]\nartifacts_root = {:?}\n",
            artifacts.to_str().unwrap()
        ),
    )
    .unwrap();
    let project = root.parent().unwrap().to_str().unwrap();
    let saved = save(
        project,
        "factory-a",
        "device",
        "upload",
        "notes.txt",
        b"hello",
        "text/plain",
    )
    .unwrap()
    .unwrap();
    let record = cas_store::SqliteArtifactStore::open(&root)
        .unwrap()
        .get(&saved.artifact_id)
        .unwrap()
        .unwrap();
    let age = |path: &str, seconds: u64| {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(seconds),
            )
            .unwrap();
    };
    age(&saved.path, 60);
    let before = preview_hashes();
    for _ in 0..3 {
        open_preview(&root, "factory-a", &record).unwrap();
    }
    assert_eq!(preview_hashes() - before, 1, "an unchanged upload is hashed once");
    std::fs::write(&saved.path, b"HELLO").unwrap();
    age(&saved.path, 30);
    assert!(open_preview(&root, "factory-a", &record).is_err());
    assert_eq!(
        preview_hashes() - before,
        2,
        "a changed upload is hashed again and refused"
    );
}
