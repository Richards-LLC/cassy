use super::*;

#[test]
fn transcript_mtime_age_reads_recent_write() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fresh.jsonl");
    std::fs::write(&path, b"{}").unwrap();
    let age = transcript_mtime_age(&path).expect("fresh file must have mtime");
    assert!(
        age < Duration::from_secs(5),
        "just-written file should be < 5s old, got {age:?}"
    );
}

#[test]
fn transcript_mtime_age_none_for_missing_file() {
    let missing = Path::new("/tmp/does-not-exist-cas-4513");
    assert!(transcript_mtime_age(missing).is_none());
}
