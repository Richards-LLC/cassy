use crate::types::WorktreeStatus;
use crate::worktree::git::GitError;
use crate::worktree::manager::worker_ops::RemoveOutcome;
use crate::worktree::manager::*;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use tempfile::TempDir;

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
fn test_manager_creation() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    assert!(!manager.is_enabled());
    assert!(!manager.is_in_worktree());
}

#[test]
fn test_worktree_path_calculation_for_epic() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig {
        base_path: "../{project}-worktrees".to_string(),
        ..Default::default()
    };

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let path = manager.worktree_path_for_epic("cas-epic-1234");

    assert!(path.to_string_lossy().contains("-worktrees"));
    assert!(path.to_string_lossy().contains("cas-epic-1234"));
}

#[test]
fn test_branch_name_calculation_for_epic() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig {
        branch_prefix: "cas/".to_string(),
        ..Default::default()
    };

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let branch = manager.branch_name_for_epic("cas-epic-1234");

    assert_eq!(branch, "cas/cas-epic-1234");
}

#[test]
fn test_create_worktree_for_epic_disabled() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig {
        enabled: false,
        ..Default::default()
    };

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let result = manager.create_for_epic("cas-epic-1234", None);

    assert!(matches!(result, Err(WorktreeError::NotEnabled)));
}

#[test]
fn test_create_and_cleanup_worktree_for_epic() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig {
        enabled: true,
        auto_merge: false,
        cleanup_on_close: true,
        ..Default::default()
    };

    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let mut worktree = manager
        .create_for_epic("cas-epic-test-123", Some("agent-1"))
        .unwrap();

    assert!(worktree.path.exists());
    assert_eq!(worktree.status, WorktreeStatus::Active);
    assert_eq!(worktree.epic_id, Some("cas-epic-test-123".to_string()));

    manager.abandon(&mut worktree, false).unwrap();

    assert_eq!(worktree.status, WorktreeStatus::Removed);
    assert!(!worktree.path.exists());
}

#[test]
fn test_worktree_path_for_worker() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let path = manager.worktree_path_for_worker("swift-fox");

    assert!(path.to_string_lossy().contains(".cas/worktrees"));
    assert!(path.to_string_lossy().contains("swift-fox"));
}

#[test]
fn test_branch_name_for_worker() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let branch = manager.branch_name_for_worker("swift-fox");

    assert_eq!(branch, "factory/swift-fox");
}

#[test]
fn test_create_worker_worktree() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.create_for_worker("swift-fox").unwrap();

    assert!(worktree.path.exists());
    assert_eq!(worktree.status, WorktreeStatus::Active);
    assert!(worktree.epic_id.is_none());
    assert_eq!(worktree.branch, "factory/swift-fox");
}

#[cfg(unix)]
#[test]
fn worker_tracked_mcp_stays_git_clean_after_provisioning_gh_1047() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, repo) = create_test_repo();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "fixture git command failed: {}", String::from_utf8_lossy(&output.stderr));
        output
    };
    let original = serde_json::json!({"mcpServers": {
        "vercel": {"command": "vercel-fixture"},
        "neon": {"command": "neon-fixture"},
        "context7": {"command": "allowed-fixture"}
    }}).to_string();
    std::fs::write(repo.join(".mcp.json"), &original).unwrap();
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&["add", ".mcp.json", ".gitignore"]);
    git(&["commit", "-m", "Track supervisor MCP configuration"]);
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[factory]\nsupervisor_only_mcp = [\"vercel\", \"neon\"]\n").unwrap();
    let worker = cas_root.join("worktrees/worker-1");
    git(&["worktree", "add", "-b", "worker-fixture", worker.to_str().unwrap()]);
    provision_worker_project_config(&repo, &worker, "worker-1");
    let status = Command::new("git").args(["status", "--porcelain"])
        .current_dir(&worker).output().unwrap();
    assert!(status.status.success());
    assert!(status.stdout.is_empty(), "worker provisioning dirtied tracked configuration: {}", String::from_utf8_lossy(&status.stdout));
    assert_eq!(std::fs::read_to_string(worker.join(".mcp.json")).unwrap(), original);
    assert_eq!(std::fs::read_to_string(repo.join(".mcp.json")).unwrap(), original);
    let mcp: serde_json::Value = serde_json::from_slice(&std::fs::read(cas_root.join("worker-mcp/worker-1.json")).unwrap()).unwrap();
    assert!(mcp["mcpServers"].get("vercel").is_none());
    assert!(mcp["mcpServers"].get("neon").is_none());
    assert!(mcp["mcpServers"].get("context7").is_some());
    assert!(mcp["mcpServers"].get("cas").is_some());
}

#[cfg(unix)]
#[test]
fn worker_project_mcp_is_private_and_filtered_without_mutating_supervisor_gh_1047() {
    use std::os::unix::fs::PermissionsExt;
    let (temp, repo) = create_test_repo();
    std::fs::create_dir_all(repo.join(".cas")).unwrap();
    std::fs::write(repo.join(".cas/config.toml"), "[factory]\nsupervisor_only_mcp = [\"vercel\", \"neon\"]\nsupervisor_only_env = [\"VERCEL_TOKEN\"]\n").unwrap();
    let source = repo.join(".mcp.json");
    let original = serde_json::json!({"mcpServers": {
        "vercel": {"command": "vercel-fixture"},
        "neon": {"command": "neon-fixture"},
        "context7": {"command": "allowed-fixture", "env": {"VERCEL_TOKEN": "operator-fixture", "ALLOWED": "fixture"}}
    }}).to_string();
    std::fs::write(&source, &original).unwrap();
    let worker = temp.path().join("worker");
    std::fs::create_dir_all(&worker).unwrap();
    std::os::unix::fs::symlink(&source, worker.join(".mcp.json")).unwrap();
    provision_worker_project_config(&repo, &worker, "worker-1");
    assert!(std::fs::symlink_metadata(worker.join(".mcp.json")).unwrap().file_type().is_symlink(), "existing project links must remain untouched");
    let path = repo.join(".cas/worker-mcp/worker-1.json");
    let metadata = std::fs::symlink_metadata(&path).unwrap();
    assert!(!metadata.file_type().is_symlink());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(config["mcpServers"].get("vercel").is_none());
    assert!(config["mcpServers"].get("neon").is_none());
    assert_eq!(config["mcpServers"]["context7"]["env"]["ALLOWED"], "fixture");
    assert!(config["mcpServers"]["context7"]["env"].get("VERCEL_TOKEN").is_none());
    assert!(config["mcpServers"].get("cas").is_some());
    assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
    let supervisor = temp.path().join("supervisor");
    std::fs::create_dir_all(&supervisor).unwrap();
    symlink_project_config(&repo, &supervisor);
    assert_eq!(std::fs::read_to_string(supervisor.join(".mcp.json")).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn worker_project_support_shares_codex_hooks_without_copying_zig() {
    let (temp, repo_path) = create_test_repo();
    let source_codex = repo_path.join(".codex");
    std::fs::create_dir_all(&source_codex).unwrap();
    std::fs::write(source_codex.join("hooks.json"), "{\"hooks\": {}}\n").unwrap();
    let source_zig = repo_path.join(".context").join("zig");
    std::fs::create_dir_all(&source_zig).unwrap();
    std::fs::write(source_zig.join("zig"), "pinned zig binary").unwrap();
    let worktree = temp.path().join("worker");
    std::fs::create_dir_all(&worktree).unwrap();

    symlink_project_config(&repo_path, &worktree);

    let worker_codex = worktree.join(".codex");
    assert!(
        std::fs::symlink_metadata(&worker_codex)
            .unwrap()
            .file_type()
            .is_symlink(),
        "factory workers must share the project Codex config so its already-trusted hooks retain \
         the canonical source path"
    );
    assert_eq!(
        std::fs::read_to_string(worker_codex.join("hooks.json")).unwrap(),
        "{\"hooks\": {}}\n"
    );

    assert!(
        !worktree.join(".context").exists(),
        "compiler discovery belongs to the build script, not worktree provisioning"
    );
}

#[test]
fn test_ensure_worker_worktree_creates_new() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("calm-owl").unwrap();

    assert!(worktree.path.exists());
    assert_eq!(worktree.branch, "factory/calm-owl");
}

#[test]
fn test_ensure_worker_worktree_reuses_existing() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let path1 = manager
        .ensure_worker_worktree("swift-fox")
        .unwrap()
        .path
        .clone();

    let path2 = manager
        .ensure_worker_worktree("swift-fox")
        .unwrap()
        .path
        .clone();

    assert_eq!(path1, path2);
}

#[test]
fn test_worker_cwds() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    manager.ensure_worker_worktree("swift-fox").unwrap();
    manager.ensure_worker_worktree("calm-owl").unwrap();

    let cwds = manager.worker_cwds();

    assert_eq!(cwds.len(), 2);
    assert!(cwds.contains_key("swift-fox"));
    assert!(cwds.contains_key("calm-owl"));
}

#[test]
fn test_cleanup_workers() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let path1 = manager
        .ensure_worker_worktree("swift-fox")
        .unwrap()
        .path
        .clone();
    let path2 = manager
        .ensure_worker_worktree("calm-owl")
        .unwrap()
        .path
        .clone();

    assert!(path1.exists());
    assert!(path2.exists());

    let report = manager.cleanup_workers(false).unwrap();

    assert_eq!(report.cleaned.len(), 2);
    assert!(report.dirty_deferred.is_empty());
    assert!(!path1.exists());
    assert!(!path2.exists());
    assert!(manager.worker_cwds().is_empty());
}

#[test]
fn test_remove_single_worker() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let path1 = manager
        .ensure_worker_worktree("swift-fox")
        .unwrap()
        .path
        .clone();
    manager.ensure_worker_worktree("calm-owl").unwrap();

    manager.remove_worker("swift-fox", false).unwrap();

    assert!(!path1.exists());
    assert_eq!(manager.worker_cwds().len(), 1);
    assert!(manager.worker_cwds().contains_key("calm-owl"));
}

#[test]
fn test_slugify_title() {
    assert_eq!(slugify_title("Add User Auth"), "add-user-auth");
    assert_eq!(slugify_title("Cassy v1"), "cassy-v1");
    assert_eq!(slugify_title("Fix bug #123"), "fix-bug-123");
    assert_eq!(slugify_title("  Multiple   Spaces  "), "multiple-spaces");
    assert_eq!(
        slugify_title("Special!@#$%^&*()Characters"),
        "special-characters"
    );
    let long_title = "A".repeat(100);
    assert_eq!(slugify_title(&long_title).len(), 50);
}

#[test]
fn test_create_epic_branch() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let branch = manager
        .create_epic_branch("Add User Authentication")
        .unwrap();

    assert_eq!(branch, "epic/add-user-authentication");
    assert!(manager.git.branch_exists(&branch).unwrap());
}

#[test]
fn test_create_epic_branch_uses_trunk_not_current_head() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let trunk = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let trunk = String::from_utf8_lossy(&trunk.stdout).trim().to_string();
    let trunk_sha = Command::new("git")
        .args(["rev-parse", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let trunk_sha = String::from_utf8_lossy(&trunk_sha.stdout)
        .trim()
        .to_string();

    Command::new("git")
        .args(["checkout", "-q", "-b", "feature/supervisor-head"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("feature.txt"), "feature-only").unwrap();
    Command::new("git")
        .args(["add", "feature.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "feature-only"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let branch = manager.create_epic_branch("Base Regression").unwrap();
    let epic_sha = Command::new("git")
        .args(["rev-parse", &branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let epic_sha = String::from_utf8_lossy(&epic_sha.stdout).trim().to_string();

    assert_eq!(
        epic_sha, trunk_sha,
        "epic branch must be created from trunk {trunk}, not current feature HEAD"
    );
}

#[test]
fn test_create_epic_branch_idempotent() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let branch1 = manager.create_epic_branch("Test Epic").unwrap();
    let branch2 = manager.create_epic_branch("Test Epic").unwrap();

    assert_eq!(branch1, branch2);
    assert_eq!(branch1, "epic/test-epic");
}

#[test]
fn test_merge_workers_to_epic() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Test Merge").unwrap();

    let worktree = manager.create_for_worker("merge-worker").unwrap();

    std::fs::write(worktree.path.join("worker-file.txt"), "worker content").unwrap();
    Command::new("git")
        .args(["add", "worker-file.txt"])
        .current_dir(&worktree.path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Worker commit"])
        .current_dir(&worktree.path)
        .output()
        .unwrap();

    let results = manager.merge_workers_to_epic(&epic_branch).unwrap();

    assert_eq!(results.len(), 1);
    assert!(results[0].1, "Merge should succeed");

    manager.git.checkout(&epic_branch).unwrap();
    assert!(repo_path.join("worker-file.txt").exists());
}

/// cas-369f: mid-session merge with cleanup=false leaves worktree + branch.
#[test]
fn merge_and_cleanup_preserve_leaves_worktree_and_branch() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    config.cleanup_on_close = true; // config would clean — caller opts out
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Preserve Merge").unwrap();
    let mut worktree = manager.create_for_worker("preserve-worker").unwrap();
    let wt_path = worktree.path.clone();
    let worker_branch = worktree.branch.clone();

    std::fs::write(wt_path.join("mid-epic.txt"), "still working").unwrap();
    Command::new("git")
        .args(["add", "mid-epic.txt"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "mid-epic work"])
        .current_dir(&wt_path)
        .output()
        .unwrap();

    worktree.parent_branch = epic_branch.clone();
    let commit = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect("merge preserve");
    assert!(commit.is_some());

    assert!(
        wt_path.exists(),
        "worktree path must remain when cleanup=false (mid-session)"
    );
    assert!(
        manager.git.branch_exists(&worker_branch).unwrap(),
        "factory branch must remain when cleanup=false"
    );
    manager.git.checkout(&epic_branch).unwrap();
    assert!(
        repo_path.join("mid-epic.txt").exists(),
        "merge content must land on parent"
    );
}

/// cas-369f: cleanup=true still consumes the worktree after merge.
#[test]
fn merge_and_cleanup_true_removes_worktree() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Cleanup Merge").unwrap();
    let mut worktree = manager.create_for_worker("cleanup-merge-worker").unwrap();
    let wt_path = worktree.path.clone();
    let worker_branch = worktree.branch.clone();

    std::fs::write(wt_path.join("done.txt"), "lane done").unwrap();
    Command::new("git")
        .args(["add", "done.txt"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "done"])
        .current_dir(&wt_path)
        .output()
        .unwrap();

    worktree.parent_branch = epic_branch.clone();
    manager
        .merge_and_cleanup(&mut worktree, false, true)
        .expect("merge cleanup");

    assert!(
        !wt_path.exists(),
        "worktree must be removed when cleanup=true"
    );
    assert!(
        !manager.git.branch_exists(&worker_branch).unwrap(),
        "branch must be deleted when cleanup=true"
    );
}

/// cas-369f: force=true on dirty tree merges without implying cleanup.
#[test]
fn merge_force_dirty_does_not_remove_when_cleanup_false() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Force Dirty").unwrap();
    let mut worktree = manager.create_for_worker("force-dirty-worker").unwrap();
    let wt_path = worktree.path.clone();

    std::fs::write(wt_path.join("committed.txt"), "c").unwrap();
    Command::new("git")
        .args(["add", "committed.txt"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "committed"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    // Genuine uncommitted work: a tracked file modified after commit.
    // cas-006c: untracked-only no longer blocks a force-free merge, so this
    // must be a tracked modification to still exercise the force-required
    // path this test is about.
    std::fs::write(wt_path.join("committed.txt"), "modified after commit").unwrap();

    worktree.parent_branch = epic_branch;
    // Without force, dirty fails
    assert!(manager
        .merge_and_cleanup(&mut worktree, false, false)
        .is_err());
    // force=true merges dirty; cleanup=false keeps path
    manager
        .merge_and_cleanup(&mut worktree, true, false)
        .expect("force dirty merge preserve");
    assert!(wt_path.exists(), "force must not imply cleanup");
}

/// GH #2151: a parked delivery whose reused worker checkout is dirty, with no
/// reachable origin. A pushed delivery still needs origin proof; a
/// local_merge delivery integrates its exact local anchor without it.
#[test]
fn parked_local_delivery_merges_without_origin_proof_gh2151() {
    let (_temp, repo_path) = create_test_repo();
    let mut manager = WorktreeManager::new(&repo_path, WorktreeConfig::default()).unwrap();
    let epic_branch = manager.create_epic_branch("Local Merge").unwrap();
    let mut worktree = manager.create_for_worker("local-merge-worker").unwrap();
    let path = worktree.path.clone();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&path).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    std::fs::write(path.join("delivered.txt"), "delivered").unwrap();
    git(&["add", "delivered.txt"]);
    git(&["commit", "-m", "delivered work"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    // The worker's next task already edited the retained checkout.
    std::fs::write(path.join("delivered.txt"), "next task in progress").unwrap();
    worktree.parent_branch = epic_branch.clone();

    let pushed = manager.merge_parked_delivery_preserving_worktree(&mut worktree, &anchor, SourceProof::PushedRef, None, None);
    assert!(matches!(pushed, Err(WorktreeError::UncommittedChanges(_))), "{pushed:?}");
    manager.merge_parked_delivery_preserving_worktree(&mut worktree, &anchor, SourceProof::LocalAnchor, None, None)
        .expect("a local_merge delivery needs no origin source ref");
    let contained = Command::new("git").args(["merge-base", "--is-ancestor", &anchor, &epic_branch])
        .current_dir(&repo_path).status().unwrap();
    assert!(contained.success(), "the exact local anchor is integrated");
    let untouched = Command::new("git").args(["diff", "--quiet"]).current_dir(&path).status().unwrap();
    assert!(!untouched.success(), "the worker's in-progress edit is retained");
    assert_eq!(git(&["rev-parse", "HEAD"]), anchor);
}

#[test]
fn test_cleanup_worker_branches_after_merge() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Cleanup Test").unwrap();

    let worktree = manager.create_for_worker("cleanup-worker").unwrap();
    let worker_branch = worktree.branch.clone();

    std::fs::write(worktree.path.join("cleanup-file.txt"), "cleanup content").unwrap();
    Command::new("git")
        .args(["add", "cleanup-file.txt"])
        .current_dir(&worktree.path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Cleanup commit"])
        .current_dir(&worktree.path)
        .output()
        .unwrap();

    manager.merge_workers_to_epic(&epic_branch).unwrap();

    assert!(
        manager.git.branch_exists(&worker_branch).unwrap(),
        "Worker branch should exist"
    );

    assert!(
        manager
            .is_branch_merged(&worker_branch, &epic_branch)
            .unwrap(),
        "Worker branch should be merged into epic branch"
    );

    manager.remove_worker("cleanup-worker", true).unwrap();

    assert!(
        !manager.git.branch_exists(&worker_branch).unwrap(),
        "Worker branch should be deleted by remove_worker"
    );
}

#[test]
fn test_is_branch_merged() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let current = manager.git.current_branch().unwrap();
    Command::new("git")
        .args(["checkout", "-b", "test-merged"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("merged-file.txt"), "merged").unwrap();
    Command::new("git")
        .args(["add", "merged-file.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Merged commit"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", &current])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["merge", "test-merged", "--no-ff", "-m", "Merge test-merged"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    assert!(manager.is_branch_merged("test-merged", &current).unwrap());

    Command::new("git")
        .args(["checkout", "-b", "test-unmerged"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("unmerged-file.txt"), "unmerged").unwrap();
    Command::new("git")
        .args(["add", "unmerged-file.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Unmerged commit"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", &current])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    assert!(!manager.is_branch_merged("test-unmerged", &current).unwrap());
}

/// cas-2879 (QA cas-881f): a clean worktree whose branch holds a commit on
/// no remote or other branch keeps that commit on a rescue ref before the
/// branch is deleted, and the outcome names it.
#[test]
fn test_attempt_remove_worker_preserves_unpushed_commit_on_rescue_ref() {
    let (_temp, repo_path) = create_test_repo();
    let mut manager = WorktreeManager::new(&repo_path, WorktreeConfig::default()).unwrap();
    let path = manager.ensure_worker_worktree("lone-owl").unwrap().path.clone();
    std::fs::write(path.join("only-here.txt"), "work").unwrap();
    for args in [&["add", "only-here.txt"][..], &["commit", "-m", "only copy"][..]] {
        assert!(Command::new("git").args(args).current_dir(&path).status().unwrap().success());
    }
    let commit = crate::worktree::GitOperations::new(path.clone()).ref_sha("HEAD").unwrap();

    let outcome = manager.attempt_remove_worker("lone-owl").unwrap();

    let RemoveOutcome::RemovedPreserved(rescued) = outcome else {
        panic!("expected the commit to be preserved, got {outcome:?}");
    };
    assert_eq!(rescued.len(), 1);
    assert_eq!(rescued[0].unpushed_commits, 1);
    assert_eq!(manager.git.ref_sha(&rescued[0].refname).unwrap(), commit);
    assert!(rescued[0].refname.starts_with("refs/cas/rescue/lone-owl/"));
    assert!(!path.exists());
    assert!(!manager.git.branch_exists(&manager.branch_name_for_worker("lone-owl")).unwrap());
}

#[test]
fn test_attempt_remove_worker_dirty_modified_defers() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("dirty-hawk").unwrap();
    let path = worktree.path.clone();
    let branch = worktree.branch.clone();

    // Modify the tracked README to create an uncommitted change
    std::fs::write(path.join("README.md"), "# Modified").unwrap();

    let outcome = manager.attempt_remove_worker("dirty-hawk").unwrap();

    match outcome {
        RemoveOutcome::DirtyDeferred(warning) => {
            assert_eq!(warning.worker_name, "dirty-hawk");
            assert_eq!(warning.path, path);
            assert!(warning.file_count >= 1);
        }
        other => panic!("expected DirtyDeferred, got {other:?}"),
    }

    assert!(path.exists(), "dirty tree must be preserved");
    assert!(manager.git.branch_exists(&branch).unwrap());
    assert!(
        manager.get_worker("dirty-hawk").is_some(),
        "manager must keep tracking the dirty worker so a reaper can pick it up"
    );
}

/// cas-2ffe (GH #915): a crashed worker can leave its checkout unreadable to
/// `git status`. That must never read as clean: the tree, its branch and the
/// tracking entry all survive, and the caller gets the error.
#[test]
fn test_attempt_remove_worker_keeps_a_tree_git_cannot_read_cas_2ffe() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("crashed-otter").unwrap();
    let path = worktree.path.clone();
    let branch = worktree.branch.clone();
    std::fs::write(path.join("work-in-progress.rs"), "fn unsaved() {}").unwrap();
    // The linked worktree's `.git` pointer is left unreadable mid-crash.
    std::fs::write(path.join(".git"), "not a gitdir pointer").unwrap();

    let outcome = manager.attempt_remove_worker("crashed-otter");

    assert!(outcome.is_err(), "an unreadable tree is not clean: {outcome:?}");
    assert!(path.exists(), "the tree must survive");
    assert!(path.join("work-in-progress.rs").exists(), "uncommitted work must survive");
    assert!(manager.git.branch_exists(&branch).unwrap());
    assert!(
        manager.get_worker("crashed-otter").is_some(),
        "the manager keeps tracking it so a later pass can salvage it"
    );
}

#[test]
fn test_attempt_remove_worker_untracked_files_defer() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("spike-lynx").unwrap();
    let path = worktree.path.clone();

    // Untracked file only
    std::fs::write(path.join("scratch.txt"), "draft").unwrap();

    let outcome = manager.attempt_remove_worker("spike-lynx").unwrap();

    assert!(
        matches!(outcome, RemoveOutcome::DirtyDeferred(_)),
        "untracked-only worktrees must be treated as dirty"
    );
    assert!(path.exists());
}

#[test]
fn test_attempt_remove_worker_not_tracked() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let outcome = manager.attempt_remove_worker("never-spawned").unwrap();
    assert_eq!(outcome, RemoveOutcome::NotTracked);
}

#[test]
fn test_cleanup_workers_non_force_reports_dirty_deferred() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let clean_path = manager
        .ensure_worker_worktree("tidy-cat")
        .unwrap()
        .path
        .clone();
    let dirty_path = manager
        .ensure_worker_worktree("messy-dog")
        .unwrap()
        .path
        .clone();

    std::fs::write(dirty_path.join("wip.txt"), "in progress").unwrap();

    let report = manager.cleanup_workers(false).unwrap();

    assert_eq!(report.cleaned, vec!["tidy-cat".to_string()]);
    assert_eq!(report.dirty_deferred.len(), 1);
    assert_eq!(report.dirty_deferred[0].worker_name, "messy-dog");
    assert_eq!(report.dirty_deferred[0].path, dirty_path);
    assert!(report.dirty_deferred[0].file_count >= 1);

    assert!(!clean_path.exists());
    assert!(dirty_path.exists(), "dirty tree must survive non-force cleanup");
}

// --- cas-b082: epic-branch base resolution (fetch-before-branch + config) --

/// Write `.cas/config.toml` with `[factory] epic_base_branch = "<branch>"`
/// under `repo_root`, creating the `.cas` dir if needed.
fn write_epic_base_branch_config(repo_root: &std::path::Path, branch: &str) {
    let cas_dir = repo_root.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nepic_base_branch = \"{branch}\"\n"),
    )
    .unwrap();
}

/// Bare "origin" repo plus a local clone tracking it — a real git remote
/// setup (unlike `create_test_repo`'s local-only repo), so fetch-before-branch
/// behavior can be exercised. Returns (tempdir, origin bare path, local clone path).
fn create_repo_with_origin() -> (TempDir, PathBuf, PathBuf) {
    let temp = TempDir::new().unwrap();
    let origin_path = temp.path().join("origin.git");
    let local_path = temp.path().join("local");

    Command::new("git")
        .args(["init", "--bare", "-b", "main"])
        .arg(&origin_path)
        .output()
        .unwrap();

    Command::new("git")
        .args([
            "clone",
            origin_path.to_str().unwrap(),
            local_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    for (key, value) in [("user.email", "test@test.com"), ("user.name", "Test")] {
        Command::new("git")
            .args(["config", key, value])
            .current_dir(&local_path)
            .output()
            .unwrap();
    }

    std::fs::write(local_path.join("README.md"), "# Test").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&local_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(&local_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["push", "-u", "origin", "main"])
        .current_dir(&local_path)
        .output()
        .unwrap();

    (temp, origin_path, local_path)
}

/// Push `count` extra commits to `origin_path`'s `main` from a fresh clone,
/// simulating upstream moving ahead while `local_path` never fetches —
/// the exact BUG-epic-branch-stale-local-base-2026-07-08 scenario.
fn advance_origin_main(temp: &TempDir, origin_path: &std::path::Path, count: usize) {
    let advancer_path = temp.path().join("advancer");
    Command::new("git")
        .args([
            "clone",
            origin_path.to_str().unwrap(),
            advancer_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    for (key, value) in [("user.email", "test@test.com"), ("user.name", "Test")] {
        Command::new("git")
            .args(["config", key, value])
            .current_dir(&advancer_path)
            .output()
            .unwrap();
    }
    for i in 0..count {
        std::fs::write(advancer_path.join(format!("upstream-{i}.txt")), "x").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&advancer_path)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", &format!("upstream commit {i}")])
            .current_dir(&advancer_path)
            .output()
            .unwrap();
    }
    Command::new("git")
        .args(["push", "origin", "main"])
        .current_dir(&advancer_path)
        .output()
        .unwrap();
}

#[test]
fn test_create_epic_branch_fetches_and_uses_remote_tip_when_local_base_stale() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    // origin/main moves 3 commits ahead; local_path's tracking ref is stale
    // because it never fetches before create_epic_branch runs.
    advance_origin_main(&temp, &origin_path, 3);

    let config = WorktreeConfig::default();
    let manager = WorktreeManager::new(&local_path, config).unwrap();

    let stale_local_main_sha = manager.git().ref_sha("main").unwrap();
    let branch = manager
        .create_epic_branch("Stale Base Regression")
        .unwrap();
    let epic_sha = manager.git().ref_sha(&branch).unwrap();

    assert_ne!(
        epic_sha, stale_local_main_sha,
        "epic branch must not be cut from the stale local base — it must include \
         the 3 commits origin/main gained after clone"
    );

    // The 3 upstream-only commits must be reachable from the epic branch.
    let epic_has_upstream_files = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", &branch])
        .current_dir(&local_path)
        .output()
        .unwrap();
    let epic_tree = String::from_utf8_lossy(&epic_has_upstream_files.stdout);
    for i in 0..3 {
        assert!(
            epic_tree.contains(&format!("upstream-{i}.txt")),
            "epic branch tree must contain upstream-only file {i} fetched from origin/main"
        );
    }
}

#[test]
fn test_create_epic_branch_honors_configured_epic_base_branch() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    // Capture the manager's own view of the trunk (whatever this system's
    // git default-branch happens to be — "main" or "master") before adding
    // a divergent branch, so the test doesn't hardcode either name.
    let detected_trunk = WorktreeManager::new(&repo_path, config)
        .unwrap()
        .git()
        .detect_default_branch();

    // Create a "staging" branch one commit ahead of the detected default
    // branch, and point [factory] epic_base_branch at it.
    Command::new("git")
        .args(["checkout", "-q", "-b", "staging"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("staging-only.txt"), "staging").unwrap();
    Command::new("git")
        .args(["add", "staging-only.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "staging-only commit"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", &detected_trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    write_epic_base_branch_config(&repo_path, "staging");

    let config = WorktreeConfig::default();
    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let staging_sha = manager.git().ref_sha("staging").unwrap();
    let branch = manager.create_epic_branch("Configured Base").unwrap();
    let epic_sha = manager.git().ref_sha(&branch).unwrap();

    assert_eq!(
        epic_sha, staging_sha,
        "epic branch must be cut from the configured epic_base_branch (staging), \
         not the repo-detected default branch ({detected_trunk})"
    );
}

#[test]
fn test_create_epic_branch_rejects_corrupt_base_without_writing_ref_cas_42a4() {
    let (_temp, repo_path) = create_test_repo();
    write_epic_base_branch_config(&repo_path, "epic/corrupt-base");

    let corrupt_ref = repo_path.join(".git/refs/heads/epic/corrupt-base");
    std::fs::create_dir_all(corrupt_ref.parent().unwrap()).unwrap();
    std::fs::write(&corrupt_ref, "epic/corrupt-base\n").unwrap();

    let manager = WorktreeManager::new(&repo_path, WorktreeConfig::default()).unwrap();
    let error = manager
        .create_epic_branch("Must Not Exist")
        .expect_err("a corrupt configured base must abort epic branch creation");

    assert!(
        !repo_path
            .join(".git/refs/heads/epic/must-not-exist")
            .exists(),
        "failed epic creation must not write a loose ref"
    );
}

// --- cas-006c: merge/removal dirty-check classification --------------------

/// AC1: a worktree whose only dirty entry is the Cassy-generated
/// `.husky/_/` artifact merges WITHOUT force: true.
#[test]
fn merge_and_cleanup_husky_artifact_only_merges_without_force() {
    let (_temp, repo_path) = create_test_repo();
    commit_tracked_husky_dir(&repo_path);
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Husky Noise").unwrap();
    let mut worktree = manager.create_for_worker("husky-worker").unwrap();
    let wt_path = worktree.path.clone();

    // Exactly the false-positive from the bug report: an untracked
    // `.husky/_/` directory the worker startup hook creates itself.
    std::fs::create_dir_all(wt_path.join(".husky/_")).unwrap();
    std::fs::write(wt_path.join(".husky/_/husky.sh"), "# shim").unwrap();

    worktree.parent_branch = epic_branch;
    let result = manager.merge_and_cleanup(&mut worktree, false, false);

    assert!(
        result.is_ok(),
        "husky artifact alone must not require force: {result:?}"
    );
}

/// Same as above but with `cleanup=true` (the worktree directory is
/// actually deleted) — proves `.husky/_/` is genuinely *excluded*, not just
/// let through by cleanup=false's warn-only leniency for untracked paths.
#[test]
fn merge_and_cleanup_husky_artifact_only_merges_and_removes_without_force() {
    let (_temp, repo_path) = create_test_repo();
    commit_tracked_husky_dir(&repo_path);
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Husky Noise Cleanup").unwrap();
    let mut worktree = manager.create_for_worker("husky-cleanup-worker").unwrap();
    let wt_path = worktree.path.clone();

    std::fs::create_dir_all(wt_path.join(".husky/_")).unwrap();
    std::fs::write(wt_path.join(".husky/_/husky.sh"), "# shim").unwrap();

    worktree.parent_branch = epic_branch;
    let result = manager.merge_and_cleanup(&mut worktree, false, true);

    assert!(
        result.is_ok(),
        "husky artifact alone must not require force, even when cleanup removes the tree: {result:?}"
    );
    assert!(!wt_path.exists(), "cleanup=true must still remove the worktree");
}

/// AC2: a worktree with modified tracked files still blocks without force,
/// and the error names the offending path with its status.
#[test]
fn merge_and_cleanup_modified_tracked_file_blocks_and_names_path() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Real Wip").unwrap();
    let mut worktree = manager.create_for_worker("wip-worker").unwrap();
    let wt_path = worktree.path.clone();

    // Real, uncommitted, tracked modification.
    std::fs::write(wt_path.join("README.md"), "# real uncommitted work").unwrap();

    worktree.parent_branch = epic_branch;
    let err = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect_err("modified tracked file must still block without force");

    let message = err.to_string();
    assert!(
        message.contains("README.md"),
        "error must name the offending path: {message}"
    );
}

/// Commit a tracked `.husky/pre-commit` placeholder before a worktree is
/// created off this repo, so `.husky/` itself is already known to git —
/// matching real repos where husky's tracked hook scripts are committed.
/// Only the `_` runner subdir is left untracked afterward, which is why git
/// reports it individually (`?? .husky/_/`) instead of collapsing the whole
/// `.husky/` directory into one untracked entry.
fn commit_tracked_husky_dir(repo_path: &std::path::Path) {
    std::fs::create_dir_all(repo_path.join(".husky")).unwrap();
    std::fs::write(repo_path.join(".husky/pre-commit"), "#!/bin/sh\n").unwrap();
    Command::new("git")
        .args(["add", ".husky/pre-commit"])
        .current_dir(repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "add husky pre-commit hook"])
        .current_dir(repo_path)
        .output()
        .unwrap();
}

/// AC1/AC2 via `remove_worker` (worker_ops.rs:263 — the other named call
/// site in the bug report).
#[test]
fn remove_worker_husky_artifact_only_removes_without_force() {
    let (_temp, repo_path) = create_test_repo();
    commit_tracked_husky_dir(&repo_path);
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("husky-remove").unwrap();
    let path = worktree.path.clone();

    std::fs::create_dir_all(path.join(".husky/_")).unwrap();
    std::fs::write(path.join(".husky/_/husky.sh"), "# shim").unwrap();

    manager
        .remove_worker("husky-remove", false)
        .expect("husky artifact alone must not require force");

    assert!(!path.exists());
}

#[test]
fn remove_worker_modified_tracked_file_blocks_and_names_path() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("wip-remove").unwrap();
    let path = worktree.path.clone();

    std::fs::write(path.join("README.md"), "# real uncommitted work").unwrap();

    let err = manager
        .remove_worker("wip-remove", false)
        .expect_err("modified tracked file must still block without force");

    let message = err.to_string();
    assert!(
        message.contains("README.md"),
        "error must name the offending path: {message}"
    );
    assert!(path.exists(), "blocked removal must leave the worktree intact");
}

/// Supervisor review regression (cas-006c): removal DESTROYS anything git
/// never tracked — there is no blob, no index entry, no reflog for an
/// untracked file once its containing worktree directory is deleted. The
/// first cut of this fix made untracked-only dirt warning-only everywhere,
/// including on the removal path, which would have silently destroyed a
/// worker's uncommitted-but-not-yet-`git add`-ed file. `remove_worker` must
/// still refuse on a bare untracked non-Cassy file, and the file must survive
/// the refusal.
#[test]
fn remove_worker_untracked_non_cas_file_blocks_and_file_survives() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("untracked-remove").unwrap();
    let path = worktree.path.clone();
    let new_file = path.join("new_module.rs");

    // Real, uncommitted, never-`git add`-ed work — exists ONLY in this
    // worktree directory.
    std::fs::write(&new_file, "pub fn not_yet_committed() {}").unwrap();

    let err = manager
        .remove_worker("untracked-remove", false)
        .expect_err("an untracked non-Cassy file must still block removal — it would be destroyed");

    assert!(
        err.to_string().contains("new_module.rs"),
        "error must name the offending untracked path: {err}"
    );
    assert!(path.exists(), "worktree must survive the refusal");
    assert!(
        new_file.exists(),
        "the untracked file itself must survive — it cannot be recovered once removal destroys it"
    );
}

/// Same regression, exercised via `attempt_remove_worker` (the graceful
/// shutdown path `finalize_worker_worktree` actually calls in production —
/// see ui/factory/app/render_and_ops/epic_workers.rs).
#[test]
fn attempt_remove_worker_untracked_non_cas_file_defers_and_file_survives() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("untracked-defer").unwrap();
    let path = worktree.path.clone();
    let new_file = path.join("new_module.rs");
    std::fs::write(&new_file, "pub fn not_yet_committed() {}").unwrap();

    let outcome = manager.attempt_remove_worker("untracked-defer").unwrap();

    assert!(
        matches!(outcome, RemoveOutcome::DirtyDeferred(_)),
        "untracked-only worktrees must still defer, not silently remove: {outcome:?}"
    );
    assert!(path.exists());
    assert!(new_file.exists(), "the untracked file must survive");
}

/// Same regression via `merge_and_cleanup(cleanup=true)` — the merge
/// succeeds (the branch itself has nothing to lose), but the worktree
/// directory removal must still refuse while an untracked non-Cassy file
/// sits in it.
#[test]
fn merge_and_cleanup_untracked_non_cas_file_blocks_when_cleanup_true() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Untracked Cleanup").unwrap();
    let mut worktree = manager.create_for_worker("untracked-cleanup-worker").unwrap();
    let wt_path = worktree.path.clone();
    let new_file = wt_path.join("new_module.rs");
    std::fs::write(&new_file, "pub fn not_yet_committed() {}").unwrap();

    worktree.parent_branch = epic_branch;
    let err = manager
        .merge_and_cleanup(&mut worktree, false, true)
        .expect_err("cleanup=true must block on an untracked file it would destroy");

    assert!(
        err.to_string().contains("new_module.rs"),
        "error must name the offending untracked path: {err}"
    );
    assert!(wt_path.exists(), "worktree must survive the refusal");
    assert!(new_file.exists(), "the untracked file must survive");
}

/// Contrast case: the SAME untracked file must NOT block when the worktree
/// is preserved (cleanup=false) — nothing is destroyed by a merge that
/// leaves the directory in place, which is the intentional cas-006c
/// behavior this fix must not regress.
#[test]
fn merge_and_cleanup_untracked_non_cas_file_warns_not_blocks_when_cleanup_false() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Untracked Preserve").unwrap();
    let mut worktree = manager.create_for_worker("untracked-preserve-worker").unwrap();
    let wt_path = worktree.path.clone();
    let new_file = wt_path.join("new_module.rs");
    std::fs::write(&new_file, "pub fn not_yet_committed() {}").unwrap();

    worktree.parent_branch = epic_branch;
    manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect("cleanup=false must not block on untracked-only dirt — nothing is destroyed");

    assert!(wt_path.exists());
    assert!(new_file.exists());
}

/// Same regression via `abandon`, which — like remove_worker — always
/// deletes the worktree directory.
#[test]
fn abandon_untracked_non_cas_file_blocks_and_file_survives() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig {
        enabled: true,
        ..Default::default()
    };
    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let mut worktree = manager
        .create_for_epic("cas-epic-untracked-abandon", None)
        .unwrap();
    let wt_path = worktree.path.clone();
    let new_file = wt_path.join("new_module.rs");
    std::fs::write(&new_file, "pub fn not_yet_committed() {}").unwrap();

    let err = manager
        .abandon(&mut worktree, false)
        .expect_err("abandon must block on an untracked file it would destroy");

    assert!(
        err.to_string().contains("new_module.rs"),
        "error must name the offending untracked path: {err}"
    );
    assert!(wt_path.exists(), "worktree must survive the refusal");
    assert!(new_file.exists(), "the untracked file must survive");
}

// --- cas-df97: worktree removal must not destroy live external symlink targets ---

/// AC1/AC2 end-to-end: a real external symlink (outside the worktree,
/// resolved via a scoped `$HOME`) pointing into the worktree blocks
/// `remove_worker`, is surfaced through the existing `WorktreeError` type
/// (not a parallel mechanism), and the worktree — and the symlink's live
/// target — both survive the refusal.
#[test]
fn remove_worker_external_symlink_blocks_and_survives() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("symlink-remove").unwrap();
    let path = worktree.path.clone();
    let real_file = path.join("dotfile-target.txt");
    std::fs::write(&real_file, "live config").unwrap();

    crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
        let link = home.join(".dotfile-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();

        let err = manager
            .remove_worker("symlink-remove", false)
            .expect_err("a live external symlink into the worktree must block removal");

        assert!(
            matches!(err, WorktreeError::ExternalSymlinksDetected(_)),
            "must surface through the existing WorktreeError type: {err:?}"
        );
        assert!(
            err.to_string().contains(&link.display().to_string()),
            "error must name the offending link: {err}"
        );
        assert!(link.exists(), "the external symlink itself must still resolve");
    });

    assert!(path.exists(), "worktree must survive the refusal");
    assert!(real_file.exists(), "the symlink's live target must survive");
}

/// Same guard via `attempt_remove_worker` — the actual production path
/// `finalize_worker_worktree` calls on graceful worker shutdown (see
/// ui/factory/app/render_and_ops/epic_workers.rs), surfaced through
/// `RemoveOutcome` per AC2.
#[test]
fn attempt_remove_worker_external_symlink_blocks_and_survives() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("symlink-attempt").unwrap();
    let path = worktree.path.clone();
    let real_file = path.join("dotfile-target.txt");
    std::fs::write(&real_file, "live config").unwrap();

    crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
        let link = home.join(".dotfile-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();

        let outcome = manager.attempt_remove_worker("symlink-attempt").unwrap();

        match outcome {
            RemoveOutcome::ExternalSymlinksBlocked(warning) => {
                assert_eq!(warning.worker_name, "symlink-attempt");
                assert_eq!(warning.links.len(), 1);
                assert_eq!(warning.links[0].link, link);
            }
            other => panic!("expected ExternalSymlinksBlocked, got {other:?}"),
        }
        assert!(link.exists());
    });

    assert!(path.exists(), "worktree must survive the refusal");
    assert!(
        manager.get_worker("symlink-attempt").is_some(),
        "manager must keep tracking the blocked worker so it can be retried later"
    );
    assert!(real_file.exists());
}

/// Same guard via `cleanup_workers`, surfaced through
/// `CleanupReport::external_symlinks_blocked` per AC2 — and proven
/// independent of `force`, since force means "bypass git dirty-tree
/// protection", not "destroy my $HOME symlinks".
#[test]
fn cleanup_workers_external_symlink_blocks_even_with_force() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let worktree = manager.ensure_worker_worktree("symlink-cleanup").unwrap();
    let path = worktree.path.clone();
    let real_file = path.join("dotfile-target.txt");
    std::fs::write(&real_file, "live config").unwrap();

    crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
        let link = home.join(".dotfile-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();

        let report = manager.cleanup_workers(true).unwrap();

        assert!(report.cleaned.is_empty());
        assert_eq!(report.external_symlinks_blocked.len(), 1);
        assert_eq!(report.external_symlinks_blocked[0].worker_name, "symlink-cleanup");
        assert_eq!(report.external_symlinks_blocked[0].links[0].link, link);
        assert!(link.exists());
    });

    assert!(path.exists(), "worktree must survive even force=true cleanup");
    assert!(real_file.exists());
}

#[test]
fn test_create_epic_branch_without_config_still_defaults_to_detected_trunk() {
    // No .cas/config.toml at all — epic_base_branch must default to None,
    // falling back to detect_default_branch() exactly as before cas-b082.
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let manager = WorktreeManager::new(&repo_path, config).unwrap();

    let detected_trunk = manager.git().detect_default_branch();
    let trunk_sha = manager.git().ref_sha(&detected_trunk).unwrap();
    let branch = manager.create_epic_branch("Default Base").unwrap();
    let epic_sha = manager.git().ref_sha(&branch).unwrap();

    assert_eq!(epic_sha, trunk_sha);
}

// --- cas-e18f: conflicting worktree_merge must not leave the shared
// checkout mid-merge -------------------------------------------------------

fn commit_file(repo_or_worktree_path: &Path, name: &str, content: &str, message: &str) {
    std::fs::write(repo_or_worktree_path.join(name), content).unwrap();
    Command::new("git")
        .args(["add", name])
        .current_dir(repo_or_worktree_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(repo_or_worktree_path)
        .output()
        .unwrap();
}

/// AC1 + AC3: a genuinely conflicting merge is refused with the conflicting
/// path named, and leaves the shared checkout exactly as it was before the
/// attempt — no `MERGE_HEAD`, no staged conflict markers.
#[test]
fn merge_and_cleanup_conflict_leaves_checkout_clean_and_names_path() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    commit_file(&repo_path, "shared.txt", "base\n", "add shared.txt");

    let epic_branch = manager.create_epic_branch("Conflict Merge").unwrap();
    manager.git().checkout(&epic_branch).unwrap();

    let mut worktree = manager.create_for_worker("conflict-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "shared.txt", "worker-version\n", "worker edit");

    // Diverge the epic branch itself so the merge has real content to
    // reconcile (both sides touched the same line).
    commit_file(&repo_path, "shared.txt", "epic-version\n", "epic edit");

    let pre_head = manager.git().ref_sha(&epic_branch).unwrap();

    worktree.parent_branch = epic_branch.clone();
    let err = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect_err("conflicting content must fail the merge");

    match &err {
        WorktreeError::Git(GitError::MergeConflictPaths(paths)) => {
            assert!(
                paths.iter().any(|p| p == "shared.txt"),
                "conflict error must name shared.txt, got {paths:?}"
            );
        }
        other => panic!("expected MergeConflictPaths naming shared.txt, got {other:?}"),
    }

    // No trace of the failed merge: no MERGE_HEAD, no staged conflict, HEAD
    // unchanged, working tree clean.
    assert!(
        !manager.git().merge_in_progress(),
        "a failed merge must leave no MERGE_HEAD behind"
    );
    // Only tracked entries matter here — the worktree store/config under
    // `.cas/` is untracked scaffolding the manager itself creates and is
    // present regardless of merge outcome; the assertion is about the
    // *merge* leaving no trace (no staged conflict, no modified tracked
    // files), not about a pristine `git status` overall.
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let tracked_changes: Vec<String> = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line.to_string())
        .collect();
    assert!(
        tracked_changes.is_empty(),
        "shared checkout must have no tracked/staged changes after a failed merge, got: {tracked_changes:?}"
    );
    assert_eq!(
        manager.git().ref_sha(&epic_branch).unwrap(),
        pre_head,
        "HEAD of the target branch must be unchanged by a failed merge"
    );
}

/// AC2: an unrelated, non-conflicting merge must succeed immediately after a
/// conflicting one failed — the whole point of aborting on failure is that
/// it doesn't cascade into blocking every other merge behind it.
#[test]
fn merge_and_cleanup_unrelated_merge_succeeds_after_prior_conflict() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    commit_file(&repo_path, "shared.txt", "base\n", "add shared.txt");

    let epic_branch = manager.create_epic_branch("Cascade Merge").unwrap();
    manager.git().checkout(&epic_branch).unwrap();

    let mut conflicting = manager.create_for_worker("cascade-conflict-worker").unwrap();
    let conflict_path = conflicting.path.clone();
    commit_file(&conflict_path, "shared.txt", "worker-version\n", "worker edit");
    commit_file(&repo_path, "shared.txt", "epic-version\n", "epic edit");

    conflicting.parent_branch = epic_branch.clone();
    manager
        .merge_and_cleanup(&mut conflicting, false, false)
        .expect_err("first merge must conflict");

    // A second, unrelated worker touching a different file must merge
    // cleanly right away — no residual MERGE_HEAD blocking it.
    manager.git().checkout(&epic_branch).unwrap();
    let mut unrelated = manager.create_for_worker("cascade-unrelated-worker").unwrap();
    let unrelated_path = unrelated.path.clone();
    commit_file(&unrelated_path, "unrelated.txt", "fine\n", "unrelated work");

    unrelated.parent_branch = epic_branch.clone();
    let commit = manager
        .merge_and_cleanup(&mut unrelated, false, false)
        .expect("unrelated merge must succeed immediately after the prior conflict");
    assert!(commit.is_some());

    manager.git().checkout(&epic_branch).unwrap();
    assert!(repo_path.join("unrelated.txt").exists());
}

/// AC4: a `MERGE_HEAD` already present on entry (e.g. left by some other
/// process, or a bug that predates this fix) must be reported as its own
/// distinct error rather than surfacing as an opaque failure on whatever
/// unrelated merge happens to run next.
#[test]
fn merge_and_cleanup_detects_pre_existing_merge_in_progress() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    commit_file(&repo_path, "shared.txt", "base\n", "add shared.txt");

    let epic_branch = manager.create_epic_branch("Preexisting Merge").unwrap();
    manager.git().checkout(&epic_branch).unwrap();

    let mut worktree = manager.create_for_worker("preexisting-merge-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "unrelated.txt", "fine\n", "unrelated work");
    worktree.parent_branch = epic_branch.clone();

    // Simulate a merge left mid-flight by something other than
    // `merge_and_cleanup` itself: start a real conflicting merge directly
    // and leave it unresolved (no --abort).
    commit_file(&repo_path, "shared.txt", "epic-version\n", "epic edit");
    let stray_branch = "stray-conflicting-branch";
    Command::new("git")
        .args(["checkout", "-b", stray_branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    commit_file(&repo_path, "shared.txt", "stray-version\n", "stray edit");
    manager.git().checkout(&epic_branch).unwrap();
    // Diverge epic_branch too, past the common ancestor with stray_branch,
    // so the two sides actually conflict on the same line instead of one
    // being a fast-forward-able descendant of the other.
    commit_file(&repo_path, "shared.txt", "epic-version-2\n", "further epic edit");
    let merge_output = Command::new("git")
        .args(["merge", "--no-ff", stray_branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    assert!(!merge_output.status.success(), "setup merge must conflict");
    assert!(
        manager.git().merge_in_progress(),
        "setup must leave MERGE_HEAD in place (no abort) to simulate the pre-existing state"
    );

    let err = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect_err("entry must refuse when a merge is already in progress");

    assert!(
        matches!(err, WorktreeError::Git(GitError::MergeInProgress(_))),
        "expected MergeInProgress, got {err:?}"
    );
    // The pre-existing merge state must be left exactly as found — this
    // check does not itself abort or otherwise touch it.
    assert!(manager.git().merge_in_progress());
}

/// AC4: tracked target-checkout residue without a MERGE_HEAD must also fail
/// before checkout/merge, with the original staged path named.
#[test]
fn merge_and_cleanup_detects_pre_existing_dirty_target_index() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Dirty Target Index").unwrap();
    manager.git().checkout(&epic_branch).unwrap();

    let mut worktree = manager.create_for_worker("dirty-target-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "worker.txt", "worker\n", "worker work");
    worktree.parent_branch = epic_branch;

    // Residue on the exact path the merge brings in — this genuinely
    // collides and must still refuse.
    std::fs::write(repo_path.join("worker.txt"), "staged residue\n").unwrap();
    Command::new("git")
        .args(["add", "worker.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let pre_head = manager.git().ref_sha("HEAD").unwrap();

    let err = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect_err("a dirty target index must fail before merge");

    match err {
        WorktreeError::Git(GitError::MergeCheckoutDirty(details)) => {
            assert!(
                details.contains("worker.txt"),
                "dirty-index error must name the staged path: {details}"
            );
        }
        other => panic!("expected MergeCheckoutDirty, got {other:?}"),
    }
    assert_eq!(manager.git().ref_sha("HEAD").unwrap(), pre_head);
    assert!(!manager.git().merge_in_progress());
}

#[test]
fn merge_preserves_managed_and_mixed_staged_residue_cas_10ad() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();
    let epic = manager.create_epic_branch("Managed sync residue").unwrap();
    manager.git().checkout(&epic).unwrap();
    commit_file(&repo_path, ".gitignore", "project-output/\n", "project ignore");
    let mut worker = manager.create_for_worker("sync-residue-worker").unwrap();
    commit_file(&worker.path, ".gitignore", "project-output/\nworker-output/\n", "worker ignore");
    worker.parent_branch = epic;
    // This repo has no skill database, so the managed inventory has no skill directories.
    let paths = crate::builtins::ignored_paths_with_skill_dirs(
        &repo_path,
        &[cas_mux::SupervisorCli::Claude],
        Vec::new(),
    );
    let block = crate::builtins::render_builtin_gitignore_block(&paths);
    for mixed in [false, true] {
        let prefix = if mixed { "project-output/\nuser-change/\n" } else { "project-output/\n" };
        std::fs::write(repo_path.join(".gitignore"), format!("{prefix}\n{block}")).unwrap();
        assert!(Command::new("git").args(["add", ".gitignore"]).current_dir(&repo_path).status().unwrap().success());
        let before = manager.git().ref_sha("HEAD").unwrap();
        let worker_head = manager.git().ref_sha(&worker.branch).unwrap();
        let index = std::fs::read(repo_path.join(".git/index")).unwrap();
        let error = manager.merge_and_cleanup(&mut worker, false, false).unwrap_err();
        assert!(matches!(error, WorktreeError::Git(GitError::MergeCheckoutDirty(_))), "{error:?}");
        assert_eq!(std::fs::read(repo_path.join(".git/index")).unwrap(), index);
        assert_eq!(manager.git().ref_sha("HEAD").unwrap(), before);
        assert_eq!(manager.git().ref_sha(&worker.branch).unwrap(), worker_head);
        assert!(!manager.git().merge_in_progress());
    }
}

/// Current branch of a checkout, or "HEAD" when detached.
fn head_branch(path: &Path) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// cas-4702 / GH #73: the reported shape — the shared checkout sits on some
/// other branch carrying unrelated operator residue while a worker branch is
/// merged into the epic branch. The merge happens in an ephemeral worktree,
/// so the residue neither blocks it nor is disturbed by it.
#[test]
fn merge_proceeds_when_target_residue_is_disjoint_from_merge_paths() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Disjoint Residue").unwrap();

    let mut worktree = manager.create_for_worker("disjoint-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "worker.txt", "worker\n", "worker work");
    worktree.parent_branch = epic_branch.clone();

    // Operator residue unrelated to the merge (the GH #73 shape).
    std::fs::write(repo_path.join("operator-notes.txt"), "operator residue\n").unwrap();
    Command::new("git")
        .args(["add", "operator-notes.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let merged = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect("disjoint residue must not refuse the merge");
    assert!(merged.is_some(), "merge should have produced a commit");

    // The residue is still exactly where the operator left it.
    let status = manager.git().classify_dirty_status(&repo_path).unwrap();
    assert!(
        status
            .blocking
            .iter()
            .any(|entry| entry.path == "operator-notes.txt"),
        "operator residue must survive the merge untouched: {:?}",
        status.blocking
    );
    // The merge landed on the epic branch, not in the shared checkout.
    assert!(!repo_path.join("worker.txt").exists());
    assert!(
        manager
            .is_branch_merged(&worktree.branch, &epic_branch)
            .unwrap()
    );
}

/// cas-4702 / GH #73: when the shared checkout IS the merge target, residue on
/// a path the merge writes still refuses — but the refusal names that path.
#[test]
fn merge_refuses_when_shared_checkout_residue_intersects_merge_paths() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let epic_branch = manager.create_epic_branch("Intersecting Residue").unwrap();
    manager.git().checkout(&epic_branch).unwrap();

    let mut worktree = manager.create_for_worker("intersect-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "collide.txt", "worker\n", "worker work");
    worktree.parent_branch = epic_branch;

    std::fs::write(repo_path.join("collide.txt"), "operator edit\n").unwrap();
    Command::new("git")
        .args(["add", "collide.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let err = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect_err("residue on a merged path must refuse");

    match err {
        WorktreeError::Git(GitError::MergeCheckoutDirty(details)) => {
            assert!(
                details.contains("collide.txt"),
                "refusal must name the intersecting path: {details}"
            );
        }
        other => panic!("expected MergeCheckoutDirty, got {other:?}"),
    }
}

/// cas-8ac3: a proven landing candidate takes every check of a merge, measured
/// on all it brings. Operator residue on a path only the candidate's
/// regenerated output writes refuses it before publication, and so does an
/// untracked file its cleanup would destroy. Then the target fast-forwards to
/// the candidate itself.
#[test]
fn proven_candidate_takes_every_merge_check() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();
    let old = " old\tname.rs ";
    commit_file(&repo_path, old, "before\n", "tracked source");
    let epic_branch = manager.create_epic_branch("Proven Candidate").unwrap();
    manager.git().checkout(&epic_branch).unwrap();
    let mut worktree = manager.create_for_worker("candidate-worker").unwrap();
    let wt_path = worktree.path.clone();
    worktree.parent_branch = epic_branch.clone();
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    let target_tip = git(&repo_path, &["rev-parse", &epic_branch]);
    commit_file(&wt_path, "worker.txt", "worker\n", "worker work");
    let source = git(&wt_path, &["rev-parse", "HEAD"]);
    // The candidate: the delivery on the target's tip, with regenerated output.
    git(&wt_path, &["checkout", "-q", "--detach"]);
    git(&wt_path, &["mv", old, "new.rs"]);
    commit_file(&wt_path, "generated.txt", "generated\n", "regenerate");
    let candidate = git(&wt_path, &["rev-parse", "HEAD"]);
    git(&wt_path, &["checkout", "-q", &worktree.branch]);

    let published = std::cell::Cell::new(false);
    let mut publish = |head: &str, _: &str| -> Result<String, GitError> {
        published.set(true);
        Ok(head.to_string())
    };
    std::fs::write(repo_path.join("generated.txt"), "operator edit\n").unwrap();
    git(&repo_path, &["add", "generated.txt"]);
    let residue = manager
        .merge_preserving_worktree_at_with_publication(&mut worktree, false, false, &source, Some(&mut publish), Some(&candidate))
        .expect_err("residue on a path only the candidate writes must refuse");
    assert!(
        matches!(&residue, WorktreeError::Git(GitError::MergeCheckoutDirty(details)) if details.contains("generated.txt")),
        "{residue:?}"
    );
    git(&repo_path, &["rm", "-q", "-f", "--cached", "generated.txt"]);
    std::fs::remove_file(repo_path.join("generated.txt")).unwrap();

    for staged in [false, true] {
        if staged {
            git(&repo_path, &["mv", old, "operator.rs"]);
        } else {
            std::fs::write(repo_path.join(old), "operator edit\n").unwrap();
        }
        let conflict = manager
            .merge_preserving_worktree_at_with_publication(&mut worktree, false, false, &source, Some(&mut publish), Some(&candidate))
            .expect_err("both renames and edits at the incoming rename source must block publication");
        assert!(matches!(&conflict, WorktreeError::Git(GitError::MergeCheckoutDirty(_))), "{conflict:?}");
        assert!(!published.get());
        if staged {
            git(&repo_path, &["mv", "operator.rs", old]);
        } else {
            git(&repo_path, &["restore", "--", old]);
        }
    }

    let unsaved = wt_path.join("new_module.rs");
    std::fs::write(&unsaved, "pub fn not_yet_committed() {}").unwrap();
    let cleanup = manager
        .merge_preserving_worktree_at_with_publication(&mut worktree, false, true, &source, Some(&mut publish), Some(&candidate))
        .expect_err("cleanup must not destroy an untracked file");
    assert!(cleanup.to_string().contains("new_module.rs"), "{cleanup}");
    assert!(unsaved.exists() && !published.get(), "nothing was published or removed");
    assert_eq!(git(&repo_path, &["rev-parse", &epic_branch]), target_tip);

    let landed = manager
        .merge_preserving_worktree_at_with_publication(&mut worktree, false, false, &source, Some(&mut publish), Some(&candidate))
        .expect("a clean candidate lands");
    assert_eq!(landed.as_deref(), Some(candidate.as_str()), "the target takes the candidate itself, not a new merge");
    assert_eq!(git(&repo_path, &["rev-parse", &epic_branch]), candidate);
    assert!(published.get() && repo_path.join("generated.txt").exists() && unsaved.exists());
}

/// cas-4702 / GH #68: merging into a branch the main checkout is NOT on must
/// leave the main checkout's HEAD exactly where it was — the supervisor's
/// next commit still lands on their branch, not the epic branch.
#[test]
fn merge_never_moves_main_checkout_head() {
    let (_temp, repo_path) = create_test_repo();
    let mut config = WorktreeConfig::default();
    config.auto_merge = true;
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let trunk = head_branch(&repo_path);
    let epic_branch = manager.create_epic_branch("Head Preservation").unwrap();

    let mut worktree = manager.create_for_worker("head-worker").unwrap();
    let wt_path = worktree.path.clone();
    commit_file(&wt_path, "worker.txt", "worker\n", "worker work");
    worktree.parent_branch = epic_branch.clone();

    let trunk_tip_before = manager.git().ref_sha(&trunk).unwrap();

    let merged = manager
        .merge_and_cleanup(&mut worktree, false, false)
        .expect("merge into a non-checked-out branch must succeed");
    let merge_commit = merged.expect("merge should have produced a commit");

    // HEAD untouched: same branch, same tip, clean tree.
    assert_eq!(
        head_branch(&repo_path),
        trunk,
        "main checkout must still be on {trunk} after the merge"
    );
    assert_eq!(
        manager.git().ref_sha(&trunk).unwrap(),
        trunk_tip_before,
        "trunk tip must not move"
    );
    assert!(
        !repo_path.join("worker.txt").exists(),
        "merged content must not appear in the main checkout's working tree"
    );
    assert!(
        manager
            .git()
            .classify_dirty_status(&repo_path)
            .unwrap()
            .blocking
            .is_empty(),
        "main checkout must be left clean"
    );

    // The epic branch really did advance to the merge commit.
    assert_eq!(manager.git().ref_sha(&epic_branch).unwrap(), merge_commit);
    assert!(
        manager
            .is_branch_merged(&worktree.branch, &epic_branch)
            .unwrap(),
        "worker branch must be merged into the epic branch"
    );

    // And no ephemeral merge worktree is left behind.
    let worktrees = manager.list_git_worktrees().unwrap();
    assert!(
        !worktrees
            .iter()
            .any(|wt| wt.path.to_string_lossy().contains("cas-merge-")),
        "ephemeral merge worktree must be removed: {worktrees:?}"
    );
}

/// cas-4702 / GH #68: the epic-close path (merge every worker branch into the
/// epic branch) must not flip the main checkout onto the epic branch either.
#[test]
fn merge_workers_to_epic_leaves_main_checkout_head_untouched() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();
    let mut manager = WorktreeManager::new(&repo_path, config).unwrap();

    let trunk = head_branch(&repo_path);
    let epic_branch = manager.create_epic_branch("Epic Close Head").unwrap();

    let worktree = manager.create_for_worker("epic-close-worker").unwrap();
    commit_file(&worktree.path, "worker-file.txt", "worker\n", "worker work");

    let results = manager.merge_workers_to_epic(&epic_branch).unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].1, "merge should succeed: {:?}", results[0].2);

    assert_eq!(
        head_branch(&repo_path),
        trunk,
        "epic close must leave the main checkout on {trunk}"
    );
    assert!(
        !repo_path.join("worker-file.txt").exists(),
        "epic content must not land in the main checkout's working tree"
    );
    assert!(
        manager
            .is_branch_merged(&worktree.branch, &epic_branch)
            .unwrap(),
        "worker branch must be merged into the epic branch"
    );
}

#[test]
fn merge_venue_is_shared_checkout_only_when_head_is_on_the_target() {
    assert_eq!(
        decide_merge_venue(Some("epic/x"), "epic/x"),
        MergeVenue::SharedCheckout
    );
    assert_eq!(
        decide_merge_venue(Some("staging"), "epic/x"),
        MergeVenue::TempWorktree
    );
    // Detached / unresolvable HEAD is never the shared-checkout venue.
    assert_eq!(decide_merge_venue(None, "epic/x"), MergeVenue::TempWorktree);
}

#[test]
fn residue_overlap_is_scoped_to_merge_touched_paths() {
    use crate::worktree::git::PorcelainEntry;

    let entry = |path: &str| PorcelainEntry {
        status: "A ".to_string(),
        path: path.to_string(),
    };
    let residue = vec![
        entry(".claude/skills/foo.md"),
        entry("scripts/deploy.sh"),
        entry("soundwave-config/tmp-watch/a.json"),
    ];
    let merge_paths = vec![
        "soundwave-config/tmp-watch/a.json".to_string(),
        "src/lib.rs".to_string(),
    ];

    let overlap = residue_overlapping_merge(&residue, &merge_paths);
    assert_eq!(overlap.len(), 1);
    assert_eq!(overlap[0].path, "soundwave-config/tmp-watch/a.json");

    // Nothing in common => nothing blocks.
    assert!(residue_overlapping_merge(&residue, &["src/lib.rs".to_string()]).is_empty());

    // Directory containment counts in both directions.
    assert_eq!(
        residue_overlapping_merge(&[entry(".claude/")], &[".claude/skills/foo.md".to_string()])
            .len(),
        1
    );
    assert_eq!(
        residue_overlapping_merge(&[entry(".claude/skills/foo.md")], &[".claude".to_string()])
            .len(),
        1
    );
}

/// cas-a85e (GH #99): the reported failure — a follow-on epic created while
/// the checkout sits on the previous epic branch was cut from trunk, which was
/// 36 commits behind, so the new epic started empty.
#[test]
fn test_create_epic_branch_continues_the_active_epic_branch_instead_of_stranding_it() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let trunk = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let trunk = String::from_utf8_lossy(&trunk.stdout).trim().to_string();

    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/first-cas-aaaa"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("deliverable.txt"), "prior epic work").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "prior epic work"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let prior_tip = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let prior_tip = String::from_utf8_lossy(&prior_tip.stdout).trim().to_string();

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let branch = manager.create_epic_branch("Follow On Epic").unwrap();

    let new_tip = Command::new("git")
        .args(["rev-parse", &branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let new_tip = String::from_utf8_lossy(&new_tip.stdout).trim().to_string();
    assert_eq!(
        new_tip, prior_tip,
        "the follow-on epic must continue epic/first-cas-aaaa, not restart from {trunk}"
    );

    // The prior epic's deliverable is reachable from the new branch.
    let files = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", &branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let files = String::from_utf8_lossy(&files.stdout);
    assert!(
        files.contains("deliverable.txt"),
        "prior epic work must be present on the new epic branch: {files}"
    );
}

/// cas-a85e (GH #99): the other half of the decision — when the checkout's
/// epic branch has diverged from trunk, stacking would silently drop the
/// trunk-only commits, so trunk stays the base.
#[test]
fn test_create_epic_branch_keeps_trunk_when_active_epic_branch_has_diverged() {
    let (_temp, repo_path) = create_test_repo();
    let config = WorktreeConfig::default();

    let trunk = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let trunk = String::from_utf8_lossy(&trunk.stdout).trim().to_string();

    let commit = |file: &str, msg: &str| {
        std::fs::write(repo_path.join(file), msg).unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", msg])
            .current_dir(&repo_path)
            .output()
            .unwrap();
    };
    let checkout = |branch: &str, create: bool| {
        let mut args = vec!["checkout", "-q"];
        if create {
            args.push("-b");
        }
        args.push(branch);
        Command::new("git")
            .args(&args)
            .current_dir(&repo_path)
            .output()
            .unwrap();
    };

    checkout("epic/first-cas-aaaa", true);
    commit("epic-only.txt", "epic only");
    checkout(&trunk, false);
    commit("trunk-only.txt", "trunk only");
    let trunk_sha = Command::new("git")
        .args(["rev-parse", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let trunk_sha = String::from_utf8_lossy(&trunk_sha.stdout).trim().to_string();
    checkout("epic/first-cas-aaaa", false);

    let manager = WorktreeManager::new(&repo_path, config).unwrap();
    let branch = manager.create_epic_branch("Diverged Follow On").unwrap();

    let new_tip = Command::new("git")
        .args(["rev-parse", &branch])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let new_tip = String::from_utf8_lossy(&new_tip.stdout).trim().to_string();
    assert_eq!(
        new_tip, trunk_sha,
        "a diverged epic branch must not become the base — the trunk-only commit would be lost"
    );
}

/// cas-38e7: merge admission no longer runs the lane fast rows. A lane that
/// ships a failing `scripts/check-lane-fast-rows.py` merges on the existing
/// conflict and dirt checks alone; CI state is the admission authority.
#[test]
fn merge_admission_ignores_lane_fast_rows_scripts_cas_38e7() {
    for shared_checkout in [false, true] {
        let (_temp, repo_path) = create_test_repo();
        let config = WorktreeConfig {
            auto_merge: true,
            ..Default::default()
        };
        let mut manager = WorktreeManager::new(&repo_path, config).unwrap();
        let epic = manager.create_epic_branch("Fast rows").unwrap();
        let mut worktree = manager.create_for_worker("fast-row-worker").unwrap();
        worktree.parent_branch = epic.clone();
        let scripts = worktree.path.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("check-lane-fast-rows.py"),
            "import sys\nprint('FAIL test-targets: unwired suite')\nsys.exit(1)\n",
        )
        .unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(&worktree.path)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "lane with a failing fast-rows script"])
            .current_dir(&worktree.path)
            .output()
            .unwrap();
        if shared_checkout {
            manager.git.checkout(&epic).unwrap();
        }
        let source = manager.git.resolve_commit(&worktree.branch).unwrap();
        manager
            .merge_and_cleanup(&mut worktree, true, false)
            .expect("admission does not run the lane fast rows");
        let merged = manager.git.resolve_commit(&epic).unwrap();
        let contains = Command::new("git")
            .args(["merge-base", "--is-ancestor", &source, &merged])
            .current_dir(&repo_path)
            .status()
            .unwrap();
        assert!(contains.success(), "the lane landed on {epic}");
        assert!(!manager.git.merge_in_progress());
    }
}
