use super::commit_is_merged_into_parent;

#[test]
fn commit_is_merged_into_parent_false_for_unknown_sha() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["commit", "-q", "--allow-empty", "-m", "seed"]] {
        let status = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@test")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    }
    assert!(!commit_is_merged_into_parent(
        dir.path(),
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        "main"
    ));
}
