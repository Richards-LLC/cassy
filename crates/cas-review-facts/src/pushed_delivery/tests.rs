use super::*;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = cas_runtime::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// cas-e9d6: agents share one Git identity, so a tip someone else pushed
/// to the worker's origin branch is told apart by the worker's own local
/// branch, which never received it.
#[test]
fn a_tip_pushed_by_someone_else_is_not_the_workers_delivery_cas_e9d6() {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let repo = tempfile::tempdir().unwrap();
    let repo = repo.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["checkout", "-q", "-b", "factory/w"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "worker delivery"]);
    git(repo, &["push", "-q", "origin", "factory/w"]);
    let mut task = Task::new("cas-e9d6".into(), "lane".into());
    task.assignee = Some("w".into());
    let worker_tip = git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(pushed_delivery_tip(repo, &task, "factory/w", &worker_tip), Ok(()));

    let other = tempfile::tempdir().unwrap();
    git(other.path(), &["clone", "-q", "-b", "factory/w", origin.path().to_str().unwrap(), "."]);
    git(other.path(), &["commit", "-q", "--allow-empty", "-m", "supervisor fixup"]);
    git(other.path(), &["push", "-q", "origin", "factory/w"]);
    let foreign_tip = git(other.path(), &["rev-parse", "HEAD"]);
    git(repo, &["fetch", "-q", "origin"]);
    let refused = pushed_delivery_tip(repo, &task, "factory/w", &foreign_tip).unwrap_err();
    assert!(refused.contains("not on w's local factory/w"), "{refused}");
}
