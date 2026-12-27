use super::*;
use crate::test_env_guard::TestEnvGuard;
use crate::bounded_process::Command;
use tempfile::TempDir;

pub fn git_command(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    command
}

pub fn git(dir: &std::path::Path, args: &[&str]) {
    let status = git_command(dir, args).status().expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// Build a repo with `main` carrying one seed commit, branch off
/// into `factory/<worker>`, and return the tempdir on the worker
/// branch. Caller adds whatever commits it wants on top.
pub fn init_factory_repo(worker: &str) -> TempDir {
    init_factory_repo_with_parent(worker, "main")
}

/// Same as [`init_factory_repo`] but the initial (parent) branch is
/// named `parent_branch` instead of the hardcoded `main` — used by
/// cas-c631's regression coverage to simulate a local-only
/// `epic/<slug>` parent branch.
fn init_factory_repo_with_parent(worker: &str, parent_branch: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", parent_branch]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
    dir
}

pub fn worker_task(assignee: &str) -> Task {
    Task {
        id: "cas-test1".to_string(),
        title: "worker task".to_string(),
        status: TaskStatus::InProgress,
        assignee: Some(assignee.to_string()),
        ..Default::default()
    }
}

pub fn base_req(id: &str) -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }
}

/// A `main` repo with a bare `origin` (so the trunk target is
/// remote-backed, the shape the GH #1004 staging target had) and a
/// worker branch `factory/worker` carrying one task commit.
pub fn handoff_repo() -> (TempDir, TempDir) {
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task delivery"]);
    (dir, bare)
}

/// Commit with an explicit committer/author date so a test can place
/// commits before or after a task's attribution window.
fn git_at(dir: &std::path::Path, args: &[&str], date: &str) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

pub fn commit_file_at(dir: &std::path::Path, name: &str, body: &str, date: &str) {
    std::fs::write(dir.join(name), body).unwrap();
    git_at(dir, &["add", name], date);
    git_at(dir, &["commit", "-q", "-m", &format!("feat: {name}")], date);
}

pub fn window_at(epoch: i64, basis: &'static str) -> TaskCommitReceiptWindow {
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        basis,
        task_floor: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        identity: TaskCommitIdentity::default(),
    }
}

pub fn head_sha(dir: &std::path::Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn commit_local(p: &std::path::Path, path: &str, message: &str) -> String {
    std::fs::write(p.join(path), format!("// {message}\n")).unwrap();
    git(p, &["add", path]);
    git(p, &["commit", "-q", "-m", message]);
    rev_parse_local(p, "HEAD")
}

pub fn rev_parse_local(dir: &std::path::Path, refname: &str) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", refname])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "rev-parse {refname} failed");
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(sha.len(), 40, "rev-parse {refname} must yield a full commit id: {sha}");
    sha
}

pub mod park;
#[cfg(test)]
mod merge_gate;
pub mod supervisor_close;
#[cfg(test)]
mod attribution;
pub mod delivery_content;
#[cfg(test)]
mod awaiting_merge_anchor;
