//! Fixtures shared by `workflow_tests::factory_target_cache_retirement` and `cas-cli/src/workflow_app_tests/factory_target_cache/retirement.rs`.
#![cfg(unix)]

use crate::factory_target_cache::*;
use std::fs;
use std::path::{Path, PathBuf};

pub fn git(repo: &Path, args: &[&str]) {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git must be available for worktree discovery coverage");
    assert!(
        output.status.success(),
        "git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "fixture@example.invalid"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    fs::write(repo.join("source"), "keep").unwrap();
    fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "fixture"]);
    let root = repo.join(".cas");
    let worker = root.join("worktrees/retired");
    fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-qb",
            "factory/retired",
            worker.to_str().unwrap(),
        ],
    );
    drop(
        owner::acquire(&root, &worker)
            .unwrap()
            .unwrap(),
    );
    fs::create_dir_all(worker.join("target/debug/deps")).unwrap();
    fs::write(worker.join("target/debug/.cargo-lock"), "").unwrap();
    fs::write(worker.join("target/debug/deps/output"), "regenerable").unwrap();
    fs::write(worker.join("target/worker-check.log"), "proof log").unwrap();
    fs::create_dir_all(worker.join("target/nextest")).unwrap();
    fs::write(worker.join("target/nextest/junit.xml"), "proof receipt").unwrap();
    let artifacts = temp.path().join("artifacts/cas-fixture");
    (temp, root, worker, artifacts)
}
