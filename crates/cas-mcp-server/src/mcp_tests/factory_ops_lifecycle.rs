//! `factory_ops_lifecycle` tests that need nothing from the `cas` application.

#[cfg(target_os = "linux")]
use crate::tools::service::factory_ops::shutdown_safety::{
    ShutdownWorkerSnapshot, shutdown_worktree_cleanup_verdict,
};

#[test]
fn shutdown_snapshot_renders_worker_specific_cleanup_verdict_gh_1035() {
    let repo = tempfile::tempdir().expect("test repo");
    let cas_root = repo.path().join(".cas");
    assert!(crate::bounded_process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status()
        .expect("git init")
        .success());
    let mut snapshot = ShutdownWorkerSnapshot {
        worker_name: "calm-hawk-84".to_string(),
        worker_id: "worker-id".to_string(),
        task_states: vec![],
        has_in_progress_task: false,
        worktree_state: "worktree=/repo/.cas/worktrees/calm-hawk-84 (dirty_files=0)".to_string(),
        worktree_cleanup_verdict: shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), false),
        unsafe_worktree: false,
        clone_path: None,
        shared_checkout: false,
    };
    assert!(snapshot.render().contains("will be removed at shutdown"));
    std::fs::write(repo.path().join("unfinished.txt"), "work").expect("write dirty file");
    snapshot.worktree_cleanup_verdict = shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), false);
    assert!(snapshot.render().contains("kept (dirty)"));
    std::fs::remove_file(repo.path().join("unfinished.txt")).expect("remove dirty file");
    snapshot.worktree_cleanup_verdict = shutdown_worktree_cleanup_verdict(&cas_root, repo.path(), true);
    assert!(snapshot.render().contains("kept (nonterminal tasks)"));
}
