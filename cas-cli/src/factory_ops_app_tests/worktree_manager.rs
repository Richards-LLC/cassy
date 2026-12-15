//! Worker worktree cleanup against the application's shared-server
//! registry, moved from `cas_factory_ops::worktree::manager`.

use std::path::PathBuf;

use tempfile::TempDir;

use crate::bounded_process::Command;
use crate::worktree::{RemoveOutcome, WorktreeConfig, WorktreeManager};

fn create_test_repo() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();

    Command::new("git")
        .args(["init"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    std::fs::write(repo_path.join("README.md"), "# Test").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    (temp, repo_path)
}

#[test]
#[cfg(unix)]
fn worker_cleanup_preserves_live_shared_server_stand_cas_daa1() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, repo_path) = create_test_repo();
    std::fs::write(repo_path.join(".git/info/exclude"), ".cas/\n").unwrap();
    let cas_root = repo_path.join(".cas");
    let mut manager = WorktreeManager::new(&repo_path, WorktreeConfig::default()).unwrap();
    let owner = "clean-wolf-stand";
    let path = manager.ensure_worker_worktree(owner).unwrap().path.clone();
    let sibling = "clean-wolf";
    let sibling_path = manager.ensure_worker_worktree(sibling).unwrap().path.clone();
    let branch = manager.branch_name_for_worker(owner);
    let stand = path.join(".cas/stand");
    std::fs::create_dir_all(&stand).unwrap();
    let data = stand.join("state");
    std::fs::write(&data, b"stand state").unwrap();
    assert_eq!(manager.git().uncommitted_file_count(&path).unwrap(), 0);
    let mut server = Command::new("sleep").arg("120").current_dir(&stand).spawn().unwrap();
    let pid = server.id();
    let record = cas_root.join("factory-servers/srv-stand.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    // The registry's record of a running shared server, fingerprinted so
    // cleanup sees a proven-live process.
    let shared_server = |state: &str| {
        serde_json::json!({
            "id": "srv-stand",
            "name": "stand",
            "command": "exec sleep 120",
            "cwd": stand,
            "pid": pid,
            "pid_starttime": crate::server_signals::read_pid_starttime(pid),
            "owner_worker": owner,
            "shared": true,
            "started_at": "2026-01-01T00:00:00Z",
            "state": state,
        })
        .to_string()
    };
    std::fs::write(&record, shared_server("running")).unwrap();

    let sibling_cleanup = manager.attempt_remove_worker(sibling);
    let held_cleanup = manager.attempt_remove_worker(owner);
    let preserved_data = std::fs::read(&data);
    let server_exit = server.try_wait().unwrap();
    std::fs::write(&record, shared_server("stopped")).unwrap();
    server.kill().unwrap();
    server.wait().unwrap();

    assert_eq!(sibling_cleanup.unwrap(), RemoveOutcome::Removed);
    assert!(!sibling_path.exists());
    assert!(held_cleanup.is_err());
    assert_eq!(preserved_data.unwrap().as_slice(), b"stand state");
    assert_eq!(server_exit, None, "the shared server must still be running");
    assert!(manager.git().branch_exists(&branch).unwrap());
    assert_eq!(
        manager.attempt_remove_worker(owner).unwrap(),
        RemoveOutcome::Removed,
    );
    assert!(!path.exists());
    assert!(!manager.git().branch_exists(&branch).unwrap());
    assert!(manager.get_worker(owner).is_none());
}
