//! Fixtures shared by `workflow_tests::factory_worker_check` and `cas-cli/src/workflow_app_tests/factory_worker_check.rs`.

use crate::factory_worker_check::*;
use crate::bounded_process::Command;
use std::path::Path;

#[cfg(unix)]
/// cas-84b3: the fixture's HEAD, measured without the runner's own
/// `clean_head`. Expectations built with `clean_head` agreed with any
/// receipt it wrote, even one naming a short or wrong commit.
pub fn fixture_head(repo: &Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "git rev-parse HEAD failed");
    let head = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(
        head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "fixture HEAD must be a full commit id: {head}"
    );
    head
}

pub fn fixture_commit(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]).unwrap();
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    git(repo, &["add", "."]).unwrap();
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
}

pub fn fixture_commit_as(repo: &Path, message: &str) {
    git(repo, &["add", "-A"]).unwrap();
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            message,
        ],
    )
    .unwrap();
}

#[cfg(unix)]
pub fn fake_cargo(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
