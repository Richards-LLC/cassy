use crate::worktree::git::*;
use tempfile::TempDir;

fn create_test_repo() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();

    // Initialize git repo. cas-db28: name the branch, and pin the repo-local
    // init.defaultBranch that default_branch reads, so fixtures that
    // check out `master` do not depend on the host's init.defaultBranch.
    Command::new("git")
        .args(["init", "-b", "master"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "init.defaultBranch", "master"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    // Configure git user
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

    // Create initial commit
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
fn test_git_available() {
    // Git should be available in test environment
    assert!(GitOperations::is_git_available());
}

/// cas-38e7: merges no longer require a lane-compile receipt. A Rust lane in a
/// tree that still ships the retired lane policy scripts merges in both venues
/// with no `.git/lane-compile` receipt; the merge queue is the compile proof.
#[test]
fn rust_lane_merges_without_a_lane_compile_receipt_cas_38e7() {
    for (shared, rust_path) in [(false, "lib.rs"), (true, "lib.rs"), (true, "lib\té.rs")] {
        let (_temp, repo) = create_test_repo();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        std::fs::create_dir_all(repo.join("scripts")).unwrap();
        std::fs::write(repo.join("scripts/check-lane-fast-rows.py"), "# compile opt-in\n").unwrap();
        std::fs::write(
            repo.join("scripts/check-lane-compile.py"),
            "import sys\nprint('LANE COMPILE REQUIRED')\nsys.exit(1)\n",
        )
        .unwrap();
        std::fs::write(repo.join(rust_path), "fn original() {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "retired lane admission policy"]);
        run(&["branch", "epic/compile"]);
        run(&["checkout", "-b", "factory/compile"]);
        std::fs::write(repo.join(rust_path), "fn changed() {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "Rust lane"]);
        let source = run(&["rev-parse", "HEAD"]);
        if shared {
            run(&["checkout", "epic/compile"]);
        }
        let git = GitOperations::new(repo.clone());
        let merged = if shared {
            git.merge_branch("epic/compile", "factory/compile", true)
        } else {
            git.merge_branch_via_temp_worktree("epic/compile", "factory/compile", true)
        }
        .expect("no lane-compile receipt is required")
        .expect("the merge produced a commit");
        assert_eq!(run(&["rev-parse", "epic/compile"]), merged);
        run(&["merge-base", "--is-ancestor", &source, &merged]);
        assert!(!repo.join(".git/lane-compile").exists());
        assert!(!git.merge_in_progress());
    }
}

#[test]
fn test_detect_repo_root() {
    let (_temp, repo_path) = create_test_repo();

    let detected = GitOperations::detect_repo_root(&repo_path).unwrap();
    // Canonicalize both paths to handle macOS /var -> /private/var symlinks
    let detected_canon = detected.canonicalize().unwrap_or(detected);
    let repo_canon = repo_path.canonicalize().unwrap_or(repo_path.clone());
    assert_eq!(detected_canon, repo_canon);

    // cas-bfa4: a Git child that never exits cannot hold the caller.
    let mut hung = Command::new("sh");
    hung.args(["-c", "sleep 30", "git"]);
    let started = std::time::Instant::now();
    let timeout = std::time::Duration::from_millis(200);
    let error = super::toplevel_within(hung, &repo_path, timeout).unwrap_err();
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(matches!(error, GitError::CommandFailed(_)), "{error:?}");
}

#[test]
fn test_current_branch() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path);

    let branch = git.current_branch().unwrap();
    // Default branch is usually "main" or "master"
    assert!(branch == "main" || branch == "master");
}

#[test]
fn create_branch_from_resolves_start_point_and_verifies_exact_ref_cas_42a4() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    let expected = git.resolve_commit("HEAD").unwrap();

    assert!(git.create_branch_from("epic/verified", "HEAD").unwrap());
    assert_eq!(
        git.resolve_commit("refs/heads/epic/verified").as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(repo_path.join(".git/refs/heads/epic/verified"))
            .unwrap()
            .trim(),
        expected,
        "the loose ref must contain the resolved object ID, never the start-point name"
    );
}

#[test]
fn create_branch_from_rejects_unresolvable_start_without_writing_ref_cas_42a4() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Reproduce the observed corruption shape: a loose branch ref contains
    // its own branch name instead of an object ID.
    let corrupt_ref = repo_path.join(".git/refs/heads/epic/corrupt-base");
    std::fs::create_dir_all(corrupt_ref.parent().unwrap()).unwrap();
    std::fs::write(&corrupt_ref, "epic/corrupt-base\n").unwrap();

    let error = git
        .create_branch_from("epic/must-not-exist", "epic/corrupt-base")
        .expect_err("a corrupt start point must fail before branch creation");

    assert!(
        !repo_path
            .join(".git/refs/heads/epic/must-not-exist")
            .exists(),
        "failure must not leave a loose branch ref"
    );
    assert!(
        git.resolve_commit("refs/heads/epic/must-not-exist")
            .is_none(),
        "failure must not create any resolvable branch ref"
    );
}

#[test]
fn create_worktree_rejects_unresolvable_start_without_writing_ref_cas_42a4() {
    let (temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    let worktree_path = temp.path().join("must-not-exist");

    let corrupt_ref = repo_path.join(".git/refs/heads/epic/corrupt-worktree-base");
    std::fs::create_dir_all(corrupt_ref.parent().unwrap()).unwrap();
    std::fs::write(&corrupt_ref, "epic/corrupt-worktree-base\n").unwrap();

    let error = git
        .create_worktree(
            &worktree_path,
            "factory/must-not-exist",
            Some("epic/corrupt-worktree-base"),
        )
        .expect_err("a corrupt worktree start point must fail before ref creation");

    assert!(!worktree_path.exists(), "failure must not create a worktree");
    assert!(
        !repo_path
            .join(".git/refs/heads/factory/must-not-exist")
            .exists(),
        "failure must not create the worktree branch ref"
    );
}

/// cas-9415: `git merge` commits to implicit HEAD. If another supervisor
/// parks the shared checkout on a foreign branch after the target was
/// resolved, the merge helper must refuse before changing any ref or file.
#[test]
fn merge_refuses_when_checkout_head_differs_from_resolved_target_cas_9415() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    let trunk = git.current_branch().unwrap();

    Command::new("git")
        .args(["branch", "epic/assembly"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", "-b", "factory/worker"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    std::fs::write(repo_path.join("worker.txt"), "worker change\n").unwrap();
    Command::new("git")
        .args(["add", "worker.txt"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "worker change"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["checkout", "-q", "-b", "scratch/foreign", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let epic_before = git.ref_sha("epic/assembly").unwrap();
    let scratch_before = git.ref_sha("scratch/foreign").unwrap();
    let error = git
        .merge_branch("epic/assembly", "factory/worker", true)
        .expect_err("a foreign checkout branch must abort the merge");

    match error {
        GitError::MergeTargetMismatch {
            expected, actual, ..
        } => {
            assert_eq!(expected, "epic/assembly");
            assert_eq!(actual, "scratch/foreign");
        }
        other => panic!("expected target mismatch, got {other:?}"),
    }
    assert_eq!(git.current_branch().unwrap(), "scratch/foreign");
    assert_eq!(git.ref_sha("epic/assembly").unwrap(), epic_before);
    assert_eq!(git.ref_sha("scratch/foreign").unwrap(), scratch_before);
    assert!(!repo_path.join("worker.txt").exists());
    assert!(!git.merge_in_progress());
}

#[test]
fn test_default_branch_ignores_current_feature_head() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    let trunk = git.current_branch().unwrap();

    Command::new("git")
        .args(["checkout", "-q", "-b", "feature/supervisor-head"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    assert_eq!(
        git.default_branch().unwrap(),
        trunk,
        "default branch detection must prefer the existing trunk ref over incidental supervisor HEAD"
    );
}

/// cas-7412: `init.defaultBranch` describes new repositories. It answers only
/// when nothing in this one does, and only with a branch that exists.
#[test]
fn default_branch_names_an_existing_branch_or_the_command_that_sets_it() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    let run = |args: &[&str]| {
        assert!(Command::new("git").args(args).current_dir(&repo_path).status().unwrap().success(), "{args:?}");
    };
    run(&["config", "init.defaultBranch", "main"]);
    assert_eq!(git.default_branch().unwrap(), "master");

    run(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/gone"]);
    assert_eq!(git.default_branch().unwrap(), "master", "a dangling origin/HEAD names no branch");

    run(&["branch", "-m", "production"]);
    let error = git.default_branch().unwrap_err().to_string();
    assert!(error.contains("git config init.defaultBranch <branch>"), "{error}");
    run(&["config", "init.defaultBranch", "production"]);
    assert_eq!(git.default_branch().unwrap(), "production");
}

#[test]
fn test_create_and_remove_worktree() {
    let (temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path);

    let worktree_path = temp.path().join("feature-branch");

    // Create worktree
    git.create_worktree(&worktree_path, "feature-branch", None)
        .unwrap();
    assert!(worktree_path.exists());

    // List worktrees
    let worktrees = git.list_worktrees().unwrap();
    assert!(worktrees.len() >= 2); // Main + new worktree

    // Remove worktree
    git.remove_worktree(&worktree_path, false).unwrap();
    assert!(!worktree_path.exists());
}

#[test]
fn test_branch_exists() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path);

    let current = git.current_branch().unwrap();
    assert!(git.branch_exists(&current).unwrap());
    assert!(!git.branch_exists("nonexistent-branch").unwrap());
}

#[test]
fn test_get_context() {
    let (_temp, repo_path) = create_test_repo();

    let context = GitOperations::get_context(&repo_path).unwrap();
    assert!(context.branch.is_some());
    assert!(!context.is_worktree); // Main checkout is not a worktree
}

#[test]
fn test_init_submodules_no_submodules() {
    // Test that init_submodules succeeds when there are no submodules
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Should succeed silently when no .gitmodules exists
    let result = git.init_submodules(&repo_path);
    assert!(result.is_ok());
}

#[test]
fn test_init_submodules_with_gitmodules() {
    // Test that init_submodules runs when .gitmodules exists
    let (temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Create a .gitmodules file (simulating a repo with submodules)
    std::fs::write(
        repo_path.join(".gitmodules"),
        "[submodule \"vendor/test\"]\n\tpath = vendor/test\n\turl = https://example.com/test.git\n",
    )
    .unwrap();

    // Create a worktree
    let worktree_path = temp.path().join("test-worktree");
    git.create_worktree(&worktree_path, "test-branch", None)
        .unwrap();

    // The worktree should exist (submodule init may fail due to network,
    // but the worktree creation should still succeed)
    assert!(worktree_path.exists());
}

#[test]
fn test_worktree_with_submodule_init() {
    // Test that create_worktree calls init_submodules
    let (temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    let worktree_path = temp.path().join("sub-test");

    // Create worktree (should also init submodules if any)
    git.create_worktree(&worktree_path, "sub-test-branch", None)
        .unwrap();

    assert!(worktree_path.exists());

    // Verify we can manually call init_submodules again (idempotent)
    let result = git.init_submodules(&worktree_path);
    assert!(result.is_ok());
}

#[test]
fn test_get_submodule_paths() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // No .gitmodules - should return empty vec
    assert!(git.get_submodule_paths().unwrap().is_empty());

    // Create .gitmodules with submodule paths
    std::fs::write(
            repo_path.join(".gitmodules"),
            "[submodule \"vendor/ghostty\"]\n\tpath = vendor/ghostty\n\turl = https://example.com/ghostty.git\n\
             [submodule \"vendor/other\"]\n\tpath = vendor/other\n\turl = https://example.com/other.git\n",
        )
        .unwrap();

    let paths = git.get_submodule_paths().unwrap();
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0], std::path::PathBuf::from("vendor/ghostty"));
    assert_eq!(paths[1], std::path::PathBuf::from("vendor/other"));
}

#[test]
fn test_mark_config_skip_worktree() {
    let (temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Create .claude directory with tracked files
    std::fs::create_dir_all(repo_path.join(".claude/rules")).unwrap();
    std::fs::write(repo_path.join(".claude/rules/test.md"), "test rule").unwrap();
    std::fs::write(repo_path.join(".claude/CODEMAP.md"), "tracked navigation").unwrap();
    std::fs::write(repo_path.join("CLAUDE.md"), "# Claude").unwrap();

    Command::new("git")
        .args(["add", ".claude/", "CLAUDE.md"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "Add config files"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    // Create a worktree
    let worktree_path = temp.path().join("test-skip-wt");
    git.create_worktree(&worktree_path, "test-skip-branch", None)
        .unwrap();

    // Mark skip-worktree
    git.mark_config_skip_worktree(&worktree_path).unwrap();
    let flags = Command::new("git")
        .args(["ls-files", "-v", ".claude/CODEMAP.md"])
        .current_dir(&worktree_path).output().unwrap();
    assert_eq!(flags.stdout, b"H .claude/CODEMAP.md\n");

    // Modify a tracked file in the worktree
    std::fs::write(
        worktree_path.join(".claude/rules/test.md"),
        "modified rule content",
    )
    .unwrap();

    // The modification should NOT show up in git status
    let output = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&worktree_path)
        .output()
        .unwrap();

    let status = String::from_utf8_lossy(&output.stdout);
    assert!(
        !status.contains(".claude/rules/test.md"),
        "skip-worktree file should not appear in git status, got: {status}"
    );
}

#[test]
fn test_mark_config_skip_worktree_no_files() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // No .claude files tracked - should succeed silently
    let result = git.mark_config_skip_worktree(&repo_path);
    assert!(result.is_ok());
}

/// GH #1784: identical bytes with stale stat metadata and a legacy S bit
/// must not strand queued branches or an ordinary fast-forward. Real edits
/// must still refuse, with their bytes and index intact.
#[test]
fn clean_codemap_metadata_allows_updates_but_preserves_edits_cas_e0d8() {
    for checkout in [false, true] {
        for dirty in [false, true] {
            let (_temp, repo) = create_test_repo();
            let git = GitOperations::new(repo.clone());
            let run = |args: &[&str]| {
                let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
                assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
                output.stdout
            };
            std::fs::create_dir(repo.join(".claude")).unwrap();
            let path = repo.join(".claude/CODEMAP.md");
            std::fs::write(&path, b"before\n").unwrap();
            run(&["add", ".claude/CODEMAP.md"]);
            run(&["commit", "-qm", "navigation base"]);
            run(&["checkout", "-qb", "incoming"]);
            std::fs::write(&path, b"after\n").unwrap();
            run(&["commit", "-qam", "navigation update"]);
            run(&["checkout", "-q", "master"]);
            run(&["update-index", "--skip-worktree", ".claude/CODEMAP.md"]);
            let local = if dirty { b"unsaved\n".as_slice() } else { b"before\n".as_slice() };
            std::fs::write(&path, local).unwrap();
            filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(1_000_000_000, 0)).unwrap();
            assert!(run(&["status", "--porcelain"]).is_empty());
            let succeeded = if checkout {
                // The queued task start uses this seam without reprovisioning.
                git.checkout("incoming").is_ok()
            } else {
                git.mark_config_skip_worktree(&repo).unwrap();
                Command::new("git").args(["merge", "--ff-only", "incoming"])
                    .current_dir(&repo).output().unwrap().status.success()
            };
            assert_eq!(succeeded, !dirty, "checkout={checkout}, dirty={dirty}");
            assert_eq!(std::fs::read(&path).unwrap(), if dirty { local } else { b"after\n" });
            assert_eq!(run(&["show", ":.claude/CODEMAP.md"]), if dirty { b"before\n".as_slice() } else { b"after\n".as_slice() });
        }
    }
}

#[test]
fn test_fix_symlinked_submodules() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Create .gitmodules
    std::fs::write(
        repo_path.join(".gitmodules"),
        "[submodule \"vendor/test\"]\n\tpath = vendor/test\n\turl = https://example.com/test.git\n",
    )
    .unwrap();

    // Create vendor directory
    std::fs::create_dir_all(repo_path.join("vendor")).unwrap();

    // Create a symlink for the submodule (simulating the legacy mitigation)
    let symlink_path = repo_path.join("vendor/test");
    let target = repo_path.join(".git"); // Just point to something that exists
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &symlink_path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&target, &symlink_path).unwrap();

    assert!(symlink_path.is_symlink());

    // Fix should remove the symlink
    git.fix_symlinked_submodules(&repo_path).unwrap();

    // Symlink should be gone (submodule init may or may not succeed, but symlink is removed)
    assert!(!symlink_path.is_symlink());
}

// --- cas-b082: resolve_fresh_base / fetch_branch / commits_behind ---------

/// Bare "origin" repo plus a local clone tracking it — a real git remote
/// setup (`create_test_repo` above is local-only). Returns
/// (tempdir, origin bare path, local clone path); both branches are named
/// "main" explicitly so tests don't depend on this system's
/// `init.defaultBranch`.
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
/// simulating upstream moving ahead while a different clone never fetches.
fn advance_origin_main(temp: &TempDir, origin_path: &Path, count: usize) {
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
fn test_resolve_fresh_base_no_remote_falls_back_to_local() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path);
    let trunk = git.default_branch().unwrap();

    let resolved = git.resolve_fresh_base(&trunk).unwrap();

    assert!(
        !resolved.used_remote,
        "local-only repo (no origin) must fall back to the local base"
    );
    assert_eq!(resolved.branch_ref, trunk);
    assert_eq!(resolved.behind_count, 0);
}

#[test]
fn test_resolve_fresh_base_up_to_date_remote() {
    let (_temp, _origin_path, local_path) = create_repo_with_origin();
    let git = GitOperations::new(local_path);

    let resolved = git.resolve_fresh_base("main").unwrap();

    assert!(resolved.used_remote);
    assert_eq!(resolved.branch_ref, "origin/main");
    assert_eq!(resolved.behind_count, 0);
    assert!(!resolved.sha.is_empty());
}

#[test]
fn test_resolve_fresh_base_reports_behind_count_and_uses_remote_tip() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    // origin/main gains 3 commits that local_path has never fetched — the
    // live BUG-epic-branch-stale-local-base-2026-07-08 scenario.
    advance_origin_main(&temp, &origin_path, 3);

    let git = GitOperations::new(local_path.clone());
    let stale_local_sha = git.ref_sha("main").unwrap();

    let resolved = git.resolve_fresh_base("main").unwrap();

    assert!(
        resolved.used_remote,
        "should resolve against the freshly fetched remote tracking branch"
    );
    assert_eq!(resolved.branch_ref, "origin/main");
    assert_eq!(
        resolved.behind_count, 3,
        "local base was exactly 3 commits behind origin/main"
    );
    assert_ne!(
        resolved.sha, stale_local_sha,
        "resolved sha must be the fetched remote tip, not the stale local head"
    );

    // Branching from the resolved ref must actually carry the 3 commits the
    // stale local `main` was missing — proves the fix, not just the report.
    Command::new("git")
        .args(["branch", "epic/test", &resolved.branch_ref])
        .current_dir(&local_path)
        .output()
        .unwrap();
    assert_eq!(git.ref_sha("epic/test").unwrap(), resolved.sha);
}

#[test]
fn test_commits_behind_counts_one_sided_divergence() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    advance_origin_main(&temp, &origin_path, 2);

    let git = GitOperations::new(local_path);
    // Parked-delivery callers supply their own exact tracking destination.
    git.fetch_branch("+refs/heads/main:refs/remotes/origin/main").unwrap();

    assert_eq!(git.commits_behind("main", "origin/main").unwrap(), 2);
    // Local has nothing origin/main lacks — behind count the other way is 0.
    assert_eq!(git.commits_behind("origin/main", "main").unwrap(), 0);
}

// --- cas-0938: resolve_fresh_base must not silently drop local-ahead ------
// commits by unconditionally preferring origin/<base> whenever it exists.

#[test]
fn test_resolve_fresh_base_prefers_local_when_strictly_ahead_of_origin() {
    let (_temp, _origin_path, local_path) = create_repo_with_origin();

    // Add a local-only commit that is never pushed — origin/main stays at
    // the original tip while local main moves ahead.
    std::fs::write(local_path.join("unpushed.txt"), "local work").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&local_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "local-only commit"])
        .current_dir(&local_path)
        .output()
        .unwrap();

    let git = GitOperations::new(local_path.clone());
    let local_ahead_sha = git.ref_sha("main").unwrap();

    let resolved = git.resolve_fresh_base("main").unwrap();

    assert!(
        !resolved.used_remote,
        "local is strictly ahead of origin/main — origin is the stale ref here, \
         resolve_fresh_base must not take it and silently drop the local-only commit"
    );
    assert_eq!(resolved.branch_ref, "main");
    assert_eq!(resolved.sha, local_ahead_sha);
    assert_eq!(resolved.ahead_count, 1);
    assert_eq!(resolved.behind_count, 0);

    // Branching from the resolved ref must carry the local-only commit.
    Command::new("git")
        .args(["branch", "epic/test", &resolved.branch_ref])
        .current_dir(&local_path)
        .output()
        .unwrap();
    let tree = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", "epic/test"])
        .current_dir(&local_path)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&tree.stdout).contains("unpushed.txt"),
        "epic branch must contain the local-only commit's file"
    );
}

#[test]
fn test_resolve_fresh_base_true_divergence_prefers_local_and_reports_both_counts() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    // origin/main gains 2 commits local never fetched...
    advance_origin_main(&temp, &origin_path, 2);
    // ...while local ALSO gains 1 commit of its own, never pushed. Local
    // has not fetched yet, so at resolution time this is genuine two-way
    // divergence once the fetch inside resolve_fresh_base runs.
    std::fs::write(local_path.join("local-only.txt"), "local work").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&local_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "local-only commit"])
        .current_dir(&local_path)
        .output()
        .unwrap();

    let git = GitOperations::new(local_path.clone());
    let local_sha = git.ref_sha("main").unwrap();

    let resolved = git.resolve_fresh_base("main").unwrap();

    assert!(
        !resolved.used_remote,
        "on true divergence the local ref must be preferred — never silently \
         drop the caller's own local-only commit by taking origin's tip"
    );
    assert_eq!(resolved.branch_ref, "main");
    assert_eq!(resolved.sha, local_sha);
    assert_eq!(resolved.ahead_count, 1, "local has exactly 1 commit origin lacks");
    assert_eq!(
        resolved.behind_count, 2,
        "origin has exactly 2 commits local lacks — still reported even though \
         local was preferred, so the caller can see what's missing"
    );
}

#[test]
fn test_resolve_fresh_base_no_divergence_still_prefers_remote_tip() {
    // Regression guard: the ahead-count fix must not disturb the original
    // cas-b082 behavior when local is ONLY behind (never ahead).
    let (temp, origin_path, local_path) = create_repo_with_origin();
    advance_origin_main(&temp, &origin_path, 1);

    let git = GitOperations::new(local_path);
    let resolved = git.resolve_fresh_base("main").unwrap();

    assert!(resolved.used_remote);
    assert_eq!(resolved.branch_ref, "origin/main");
    assert_eq!(resolved.ahead_count, 0);
    assert_eq!(resolved.behind_count, 1);
}

// --- cas-0938: fetch must be bounded, not block indefinitely on an -------
// unreachable remote. Tested via the generic process-bounding mechanism
// (not a real network hang, which would be slow/unreliable in CI) with a
// `sleep` child standing in for a hung `git fetch`.

#[test]
fn test_run_command_bounded_kills_hung_process_and_returns_promptly() {
    let mut cmd = Command::new("sleep");
    cmd.arg("5");

    let start = std::time::Instant::now();
    let result = GitOperations::run_command_bounded(cmd, std::time::Duration::from_millis(100));
    let elapsed = start.elapsed();

    assert!(
        result.is_err(),
        "a process that outlives the timeout must be reported as an error"
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "must return promptly after the timeout fires, not wait out the full 5s hang; took {elapsed:?}"
    );
}

#[test]
fn test_run_command_bounded_drains_large_output() {
    // Both pipes exceed their capacity: waiting for exit or draining them
    // sequentially can deadlock the producer (cas-a7369).
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "head -c 8388608 /dev/zero; head -c 8388608 /dev/zero >&2"]);

    let output =
        GitOperations::run_command_bounded(cmd, std::time::Duration::from_secs(5)).unwrap();

    assert!(output.status.success());
    assert_eq!(output.stdout, vec![0; 8388608]);
    assert_eq!(output.stderr, vec![0; 8388608]);
}

#[test]
fn test_fetch_branch_bounded_times_out_fast_on_hung_remote() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    // Point origin at a non-routable, non-responding address so the fetch
    // hangs rather than fails fast — this is the scenario the timeout must
    // catch (a dead SSH host or a VPN that's down doesn't reject the
    // connection, it just never answers).
    Command::new("git")
        .args(["remote", "add", "origin", "git://10.255.255.1/nowhere.git"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let start = std::time::Instant::now();
    let result = git.fetch_branch_bounded("main", std::time::Duration::from_millis(200));
    let elapsed = start.elapsed();

    assert!(result.is_err(), "an unreachable remote must not silently succeed");
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "fetch_branch must not block for git's full TCP connect/retry window; took {elapsed:?}"
    );
}

// --- cas-006c: classify_dirty_status (blocking vs warning vs Cassy-excluded) --

#[test]
fn test_classify_dirty_status_clean_repo_is_empty() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    let status = git.classify_dirty_status(&repo_path).unwrap();

    assert!(status.blocking.is_empty());
    assert!(status.warnings.is_empty());
    assert!(!status.is_blocked());
}

/// Commit a tracked `.husky/pre-commit` placeholder so `.husky/` itself is
/// already known to git — matching real repos where husky's tracked hook
/// scripts are committed. Only the `_` runner subdir is left untracked,
/// which is why git reports it individually (`?? .husky/_/`) instead of
/// collapsing the whole `.husky/` directory into one untracked entry.
fn commit_tracked_husky_dir(repo_path: &Path) {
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

#[test]
fn test_classify_dirty_status_husky_underscore_artifact_is_excluded_entirely() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    commit_tracked_husky_dir(&repo_path);

    // The exact false-positive from the bug report: an untracked `.husky/_/`
    // directory the worker startup hook creates itself.
    std::fs::create_dir_all(repo_path.join(".husky/_")).unwrap();
    std::fs::write(repo_path.join(".husky/_/husky.sh"), "# shim").unwrap();

    let status = git.classify_dirty_status(&repo_path).unwrap();

    assert!(
        status.blocking.is_empty(),
        "husky artifact must never block: {:?}",
        status.blocking
    );
    assert!(
        status.warnings.is_empty(),
        "husky artifact must not even warn — it's Cassy's own droppings: {:?}",
        status.warnings
    );
    assert!(!status.is_blocked());
}

#[test]
fn test_classify_dirty_status_modified_tracked_file_blocks_and_is_named() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    std::fs::write(repo_path.join("README.md"), "# Modified").unwrap();

    let status = git.classify_dirty_status(&repo_path).unwrap();

    assert!(status.is_blocked());
    assert_eq!(status.blocking.len(), 1);
    assert_eq!(status.blocking[0].path, "README.md");
    assert!(status.warnings.is_empty());
    assert!(status.describe_blocking().contains("README.md"));
}

#[test]
fn test_classify_dirty_status_untracked_non_cas_path_warns_not_blocks() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());

    std::fs::write(repo_path.join("scratch.txt"), "draft").unwrap();

    let status = git.classify_dirty_status(&repo_path).unwrap();

    assert!(
        !status.is_blocked(),
        "untracked non-Cassy paths must not block a merge/removal"
    );
    assert_eq!(status.warnings.len(), 1);
    assert_eq!(status.warnings[0].path, "scratch.txt");
    assert!(status.describe_warnings().contains("scratch.txt"));
}

#[test]
fn test_classify_dirty_status_mixed_only_tracked_change_blocks() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path.clone());
    commit_tracked_husky_dir(&repo_path);

    // Real modified work, an unrelated untracked scratch file, AND the Cassy
    // husky artifact all at once — only the modified file should block.
    std::fs::write(repo_path.join("README.md"), "# Modified").unwrap();
    std::fs::write(repo_path.join("scratch.txt"), "draft").unwrap();
    std::fs::create_dir_all(repo_path.join(".husky/_")).unwrap();
    std::fs::write(repo_path.join(".husky/_/husky.sh"), "# shim").unwrap();

    let status = git.classify_dirty_status(&repo_path).unwrap();

    assert!(status.is_blocked());
    assert_eq!(status.blocking.len(), 1);
    assert_eq!(status.blocking[0].path, "README.md");
    assert_eq!(status.warnings.len(), 1);
    assert_eq!(status.warnings[0].path, "scratch.txt");
}

// ---------------------------------------------------------------------------
// cas-a85e (GH #99): choosing the base for a NEW epic branch when the checkout
// is already sitting on a prior epic branch. Trunk stays the default anchor
// (cas-dc28); the previous-epic case must not be silent.
// ---------------------------------------------------------------------------

fn commit_on(repo: &std::path::Path, file: &str, contents: &str) {
    std::fs::write(repo.join(file), contents).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", contents])
        .current_dir(repo)
        .output()
        .unwrap();
}

fn checkout_new(repo: &std::path::Path, branch: &str) {
    Command::new("git")
        .args(["checkout", "-q", "-b", branch])
        .current_dir(repo)
        .output()
        .unwrap();
}

fn trunk_of(repo: &std::path::Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn epic_base_prefers_the_active_epic_branch_when_head_is_ahead_of_trunk() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/first-cas-aaaa");
    commit_on(&repo_path, "one.txt", "epic work 1");
    commit_on(&repo_path, "two.txt", "epic work 2");

    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(choice.used_head, "a prior epic branch must win over trunk");
    assert_eq!(choice.base_ref, "epic/first-cas-aaaa");
    assert_eq!(choice.head_ahead, 2, "commit count must be exact");
    assert_eq!(choice.head_behind, 0);
    let notice = choice.notice.expect("the decision must be stated");
    assert!(
        notice.contains("epic/first-cas-aaaa") && notice.contains('2'),
        "notice must name the branch and the commit count: {notice}"
    );
}

#[test]
fn epic_base_keeps_trunk_and_warns_with_both_counts_when_epic_head_diverged() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/first-cas-aaaa");
    commit_on(&repo_path, "one.txt", "epic only");

    // Trunk moves on independently — now the two have genuinely diverged.
    Command::new("git")
        .args(["checkout", "-q", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    commit_on(&repo_path, "trunk.txt", "trunk only");
    Command::new("git")
        .args(["checkout", "-q", "epic/first-cas-aaaa"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(
        !choice.used_head,
        "auto-stacking a diverged epic would silently drop the trunk-only commit"
    );
    assert_eq!(choice.base_ref, trunk);
    assert_eq!(choice.head_ahead, 1);
    assert_eq!(choice.head_behind, 1);
    let notice = choice.notice.expect("divergence must be surfaced");
    assert!(
        notice.contains("DIVERGED") && notice.contains("epic/first-cas-aaaa"),
        "diverged notice must be explicit: {notice}"
    );
}

#[test]
fn epic_base_stays_on_trunk_for_a_non_epic_head_but_still_reports_the_gap() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "feature/supervisor-head");
    commit_on(&repo_path, "feature.txt", "feature only");

    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(
        !choice.used_head,
        "an incidental feature HEAD must never seed an epic branch (cas-dc28)"
    );
    assert_eq!(choice.base_ref, trunk);
    assert_eq!(choice.head_ahead, 1);
    let notice = choice.notice.expect("a silent gap is the bug");
    assert!(
        notice.contains("feature/supervisor-head") && notice.contains("NOT included"),
        "note must name the excluded branch: {notice}"
    );
}

#[test]
fn epic_base_is_silent_when_head_is_trunk_or_not_ahead() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);

    let git = GitOperations::new(repo_path.clone());
    let on_trunk = git.resolve_epic_base(&trunk);
    assert_eq!(on_trunk.base_ref, trunk);
    assert!(on_trunk.notice.is_none(), "no divergence, no noise");
    assert_eq!(on_trunk.head_ahead, 0);

    // A branch that carries no commits of its own is equally uninteresting.
    checkout_new(&repo_path, "epic/empty-cas-bbbb");
    let no_commits = git.resolve_epic_base(&trunk);
    assert!(!no_commits.used_head);
    assert_eq!(no_commits.base_ref, trunk);
    assert!(no_commits.notice.is_none());
}

#[test]
fn epic_base_degrades_to_trunk_on_detached_head() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/first-cas-aaaa");
    commit_on(&repo_path, "one.txt", "epic only");
    let sha = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&sha.stdout).trim().to_string();
    Command::new("git")
        .args(["checkout", "-q", "--detach", &sha])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(!choice.used_head, "a detached HEAD names no epic to continue");
    assert_eq!(choice.base_ref, trunk);
    assert!(choice.notice.is_none());
}

#[test]
fn epic_base_states_the_merge_order_consequence_when_it_stacks() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/first-cas-aaaa");
    commit_on(&repo_path, "one.txt", "epic work");

    let git = GitOperations::new(repo_path);
    let notice = git
        .resolve_epic_base(&trunk)
        .notice
        .expect("stacking must be explained");

    assert!(
        notice.contains("CONTAINS") && notice.contains("epic/first-cas-aaaa"),
        "stacking carries the base epic's commits — the operator must be told: {notice}"
    );
}

#[test]
fn epic_base_degrades_to_trunk_when_git_cannot_answer() {
    // Not a git repository at all: every probe fails, and epic creation must
    // still get a usable base rather than an error.
    let temp = TempDir::new().unwrap();
    let git = GitOperations::new(temp.path().to_path_buf());

    let choice = git.resolve_epic_base("main");

    assert_eq!(choice.base_ref, "main");
    assert!(!choice.used_head);
    assert!(choice.notice.is_none());
    assert_eq!(choice.head_ahead, 0);
}

// ---------------------------------------------------------------------------
// cas-aae6 (GH #110): a stack deeper than one level. C on B on A used to
// present as "C is based on B" — the A → B → C landing order was invisible.
// ---------------------------------------------------------------------------

/// main → epic/a → epic/b → epic/c, each carrying one commit, none landed.
fn three_deep_stack() -> (TempDir, PathBuf, String) {
    let (temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/a");
    commit_on(&repo_path, "a.txt", "epic a work");
    checkout_new(&repo_path, "epic/b");
    commit_on(&repo_path, "b.txt", "epic b work");
    checkout_new(&repo_path, "epic/c");
    commit_on(&repo_path, "c.txt", "epic c work");
    (temp, repo_path, trunk)
}

#[test]
fn unlanded_epic_ancestry_reports_the_whole_chain_trunk_first() {
    let (_temp, repo_path, trunk) = three_deep_stack();
    let git = GitOperations::new(repo_path);

    assert_eq!(
        git.unlanded_epic_ancestry("epic/c", &trunk),
        vec!["epic/a".to_string(), "epic/b".to_string()],
        "the chain must be complete and ordered by the sequence they must land in"
    );
    assert_eq!(
        git.unlanded_epic_ancestry("epic/b", &trunk),
        vec!["epic/a".to_string()],
        "the middle of the stack sees only what is below it"
    );
    assert!(
        git.unlanded_epic_ancestry("epic/a", &trunk).is_empty(),
        "the bottom of the stack is stacked on nothing"
    );
}

#[test]
fn landed_epics_drop_out_of_the_chain() {
    let (_temp, repo_path, trunk) = three_deep_stack();
    // epic/a lands on trunk; it now constrains nothing.
    Command::new("git")
        .args(["checkout", "-q", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    Command::new("git")
        .args(["merge", "-q", "--no-ff", "epic/a", "-m", "land epic/a"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let git = GitOperations::new(repo_path);
    assert_eq!(
        git.unlanded_epic_ancestry("epic/c", &trunk),
        vec!["epic/b".to_string()],
        "a landed epic must not keep appearing as a blocker"
    );
}

/// cas-3afc (GH #299): staging promotions legitimately leave `main` behind.
/// Landing truth is relative to the epic's declared target, so an epic already
/// reachable from staging must not be shown as an unlanded stack dependency.
#[test]
fn epic_already_ancestor_of_declared_staging_target_is_not_unlanded_cas_3afc() {
    let (_temp, repo_path) = create_test_repo();
    let staging = "staging";
    Command::new("git")
        .args(["checkout", "-q", "-b", staging])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    commit_on(&repo_path, "promoted.txt", "promotion on staging");
    Command::new("git")
        .args(["branch", "epic/landed-on-staging"])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    commit_on(&repo_path, "more-staging.txt", "later staging work");

    let git = GitOperations::new(repo_path);
    assert!(
        git.unlanded_epic_ancestry(staging, staging).is_empty(),
        "an epic ancestor of its declared target must not appear stacked/unlanded"
    );
}

#[test]
fn sibling_epics_are_not_part_of_the_chain() {
    let (_temp, repo_path, trunk) = three_deep_stack();
    // An unrelated epic off trunk: unlanded, but not contained in epic/c.
    Command::new("git")
        .args(["checkout", "-q", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    checkout_new(&repo_path, "epic/unrelated");
    commit_on(&repo_path, "u.txt", "unrelated epic work");

    let git = GitOperations::new(repo_path);
    let chain = git.unlanded_epic_ancestry("epic/c", &trunk);
    assert_eq!(chain, vec!["epic/a".to_string(), "epic/b".to_string()]);
    assert!(
        !chain.contains(&"epic/unrelated".to_string()),
        "only branches actually contained in the base constrain it: {chain:?}"
    );
}

#[test]
fn epic_base_notice_names_the_full_stack_not_just_the_parent() {
    let (_temp, repo_path, trunk) = three_deep_stack();
    // Sitting on epic/c, create a fourth epic.
    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(choice.used_head);
    assert_eq!(choice.base_ref, "epic/c");
    assert_eq!(
        choice.stacked_on,
        vec!["epic/a".to_string(), "epic/b".to_string()],
        "the choice must carry the whole chain, not one level"
    );
    let notice = choice.notice.expect("stacking must be explained");

    assert!(
        notice.contains("'epic/a' → 'epic/b'")
            && notice.contains("'epic/a' → 'epic/b' → 'epic/c'"),
        "the notice must name the ancestry AND the landing order: {notice}"
    );
}

#[test]
fn single_level_stack_does_not_claim_a_chain() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/only");
    commit_on(&repo_path, "o.txt", "epic work");

    let git = GitOperations::new(repo_path);
    let choice = git.resolve_epic_base(&trunk);

    assert!(choice.used_head);
    assert!(
        choice.stacked_on.is_empty(),
        "one level is not a stack: {:?}",
        choice.stacked_on
    );
    let notice = choice.notice.expect("notice");
    assert!(
        !notice.contains("STACK DEPTH"),
        "no chain language when there is no chain: {notice}"
    );
}

#[test]
fn ancestry_is_empty_when_git_cannot_answer() {
    let temp = TempDir::new().unwrap();
    let git = GitOperations::new(temp.path().to_path_buf());
    assert!(
        git.unlanded_epic_ancestry("epic/c", "main").is_empty(),
        "an advisory display must never fail epic creation"
    );
}

/// An epic branch can MERGE two independent unlanded epics rather than stack on
/// one. Both are then ancestors while neither contains the other, so the report
/// must not claim a containment order between them — only that this epic
/// contains them all.
#[test]
fn independent_merged_epics_are_both_reported_without_claiming_a_chain_between_them() {
    let (_temp, repo_path) = create_test_repo();
    let trunk = trunk_of(&repo_path);
    checkout_new(&repo_path, "epic/x");
    commit_on(&repo_path, "x.txt", "epic x work");
    Command::new("git")
        .args(["checkout", "-q", &trunk])
        .current_dir(&repo_path)
        .output()
        .unwrap();
    checkout_new(&repo_path, "epic/y");
    commit_on(&repo_path, "y.txt", "epic y work");
    checkout_new(&repo_path, "epic/z");
    Command::new("git")
        .args(["merge", "-q", "--no-ff", "epic/x", "-m", "z merges x"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let git = GitOperations::new(repo_path);
    let chain = git.unlanded_epic_ancestry("epic/z", &trunk);
    assert!(
        chain.contains(&"epic/x".to_string()) && chain.contains(&"epic/y".to_string()),
        "both unlanded epics ride along and must be named: {chain:?}"
    );

    // Neither contains the other, so wording implying a required sequence
    // between them would be false. Assert on what the notice ACTUALLY says —
    // an earlier version of this test asserted a phrase that appears nowhere in
    // the source, so it passed no matter how misleading the text became.
    let choice = git.resolve_epic_base(&trunk);
    let notice = choice
        .notice
        .as_deref()
        .expect("stacking on epic/z must be explained");

    assert!(
        !notice.contains("merge order is"),
        "'merge order' reads as an instruction to merge each in turn, which is \
         false for independent siblings: {notice}"
    );
}

/// A rename that left the old branch name behind is one rung, not two.
#[test]
fn duplicate_branch_names_for_one_commit_do_not_inflate_the_stack() {
    let (_temp, repo_path, trunk) = three_deep_stack();
    Command::new("git")
        .args(["branch", "epic/a-old-name", "epic/a"])
        .current_dir(&repo_path)
        .output()
        .unwrap();

    let git = GitOperations::new(repo_path);
    let chain = git.unlanded_epic_ancestry("epic/c", &trunk);

    assert_eq!(
        chain.len(),
        2,
        "two names for the same commit must count once: {chain:?}"
    );
    assert!(
        chain.contains(&"epic/b".to_string()),
        "the genuine second rung must survive dedupe: {chain:?}"
    );
}

// ---------------------------------------------------------------------------
// cas-5ee0 (GH #137): worktree_merge receipt tells the truth about push state.
//
// A merge that moves only the LOCAL target ref is invisible to every other
// checkout and to the task-close merge-state guard, which measures ancestry
// against BOTH `<parent>` and `origin/<parent>`. Before this, worktree_merge
// returned a bare "Merged ..." success with no push-state information at all,
// so the merge receipt and the close guard could disagree about which ref was
// authoritative — a guaranteed close-rejection loop that only a manual
// `git push origin <target>` could break.
// ---------------------------------------------------------------------------

/// Commit a file on the currently checked-out branch of `repo`.
fn commit_file(repo: &Path, name: &str, body: &str) {
    std::fs::write(repo.join(name), body).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", name])
        .current_dir(repo)
        .output()
        .unwrap();
}

/// Reproduce the exact defect shape: a factory branch merged into LOCAL `main`
/// while `origin/main` stays at the pre-merge tip.
///
/// Returns (temp, origin bare path, local clone path, merge commit sha).
fn merged_locally_with_origin_behind() -> (TempDir, PathBuf, PathBuf, String) {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    let pre_merge_origin_tip = GitOperations::new(local_path.clone())
        .resolve_commit("origin/main")
        .unwrap();

    Command::new("git")
        .args(["checkout", "-q", "-b", "factory/kind-newt-49"])
        .current_dir(&local_path)
        .output()
        .unwrap();
    commit_file(&local_path, "worker.txt", "worker work\n");

    Command::new("git")
        .args(["checkout", "-q", "main"])
        .current_dir(&local_path)
        .output()
        .unwrap();
    Command::new("git")
        .args([
            "merge",
            "--no-ff",
            "-q",
            "-m",
            "merge worker",
            "factory/kind-newt-49",
        ])
        .current_dir(&local_path)
        .output()
        .unwrap();

    let git = GitOperations::new(local_path.clone());
    let merge_sha = git.resolve_commit("main").unwrap();
    assert_ne!(
        merge_sha, pre_merge_origin_tip,
        "fixture must actually advance local main"
    );
    assert_eq!(
        git.resolve_commit("origin/main").as_deref(),
        Some(pre_merge_origin_tip.as_str()),
        "fixture must leave origin/main at the PRE-merge tip — that is the defect"
    );

    (temp, origin_path, local_path, merge_sha)
}

#[test]
fn publish_branch_to_origin_reports_no_remote_for_local_only_repo() {
    let (_temp, repo_path) = create_test_repo();
    let git = GitOperations::new(repo_path);
    let trunk = git.default_branch().unwrap();

    // No `origin` at all: nothing downstream can consult a remote ref either,
    // so this must NOT read as "you forgot to push".
    assert_eq!(
        git.publish_branch_to_origin(&trunk),
        TargetPushOutcome::NoRemote
    );
    assert!(git.publish_branch_to_origin(&trunk).is_published());
}

#[test]
fn publish_branch_to_origin_never_creates_an_absent_remote_branch() {
    let (_temp, origin_path, local_path) = create_repo_with_origin();
    let git = GitOperations::new(local_path.clone());

    Command::new("git")
        .args(["checkout", "-q", "-b", "epic/local-only"])
        .current_dir(&local_path)
        .output()
        .unwrap();
    commit_file(&local_path, "epic.txt", "epic work\n");

    assert_eq!(
        git.publish_branch_to_origin("epic/local-only"),
        TargetPushOutcome::RemoteBranchAbsent,
        "a branch that was never published must not be created by a merge side effect"
    );

    // Prove the remote really is untouched.
    let refs = Command::new("git")
        .args([
            "--git-dir",
            origin_path.to_str().unwrap(),
            "branch",
            "--list",
        ])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&refs.stdout).contains("epic/local-only"),
        "origin must not have gained the branch"
    );

    // cas-3937 review: a missing tracking ref is not proof that origin lacks
    // the branch. With origin unreachable it is unconfirmed, so the target is
    // not a confirmed local-only one and the merge is not published.
    Command::new("git")
        .args(["remote", "set-url", "origin", origin_path.with_extension("gone").to_str().unwrap()])
        .current_dir(&local_path)
        .output()
        .unwrap();
    let unreachable = git.publish_branch_to_origin("epic/local-only");
    assert!(!unreachable.is_published(), "{unreachable:?}");
}

#[test]
fn publish_branch_to_origin_is_already_current_when_nothing_to_push() {
    for state in ["unchanged", "moved", "deleted", "offline"] {
        let (_temp, origin, local) = create_repo_with_origin();
        let git = GitOperations::new(local.clone());
        let old = git.resolve_commit("main").unwrap();
        commit_file(&local, "new.txt", "new work\n");
        assert!(Command::new("git").args(["push", "origin", "main"])
            .current_dir(&local).output().unwrap().status.success());
        let sha = git.resolve_commit("main").unwrap();
        assert_eq!(git.resolve_commit("origin/main"), Some(sha.clone()));
        let change = match state {
            "moved" => Command::new("git").args(["--git-dir", origin.to_str().unwrap(),
                "update-ref", "refs/heads/main", &old]).output().unwrap(),
            "deleted" => Command::new("git").args(["--git-dir", origin.to_str().unwrap(),
                "update-ref", "-d", "refs/heads/main"]).output().unwrap(),
            "offline" => Command::new("git").args(["remote", "set-url", "origin",
                origin.with_extension("gone").to_str().unwrap()]).current_dir(&local).output().unwrap(),
            _ => Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&local).output().unwrap(),
        };
        assert!(change.status.success());
        let outcome = git.publish_branch_to_origin("main");
        match state {
            "unchanged" => assert_eq!(outcome, TargetPushOutcome::AlreadyCurrent { sha }),
            "moved" => assert_eq!(outcome, TargetPushOutcome::Pushed { sha }),
            "deleted" => assert_eq!(outcome, TargetPushOutcome::RemoteBranchAbsent),
            "offline" => assert!(!outcome.is_published(),
                "a stale equal tracking ref cannot prove origin publication: {outcome:?}"),
            _ => unreachable!(),
        }
    }
}

/// AC1 + AC2: the merged-locally-but-origin-behind case is repaired by the
/// merge itself, so the receipt's target ref and the close guard's
/// `origin/<parent>` view agree without a manual push step.
#[test]
fn publish_branch_to_origin_pushes_a_locally_merged_target() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_PROVEN_MERGE_HEAD", "inherited-head");
    env.set("CAS_PROVEN_MERGE_BASE", "inherited-base");
    let (temp, origin_path, local_path, merge_sha) = merged_locally_with_origin_behind();
    let git = GitOperations::new(local_path.clone());
    let integration_base = git.resolve_commit("origin/main").unwrap();
    let marker = temp.path().join("push-marker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = local_path.join(".git/hooks/pre-push");
        std::fs::write(&hook, format!(
            "#!/bin/sh\nprintf '%s\\n' \"${{CAS_PROVEN_MERGE_HEAD:-}}\" \"${{CAS_PROVEN_MERGE_BASE:-}}\" > '{}'\n",
            marker.display(),
        )).unwrap();
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    assert_eq!(
        git.publish_branch_to_origin("main"),
        TargetPushOutcome::Pushed {
            sha: merge_sha.clone()
        }
    );
    assert_eq!(
        git.resolve_commit("origin/main").as_deref(),
        Some(merge_sha.as_str()),
        "origin/main must now carry the merge"
    );
    #[cfg(unix)]
    {
        // Ordinary publications cannot inherit the engine exemption.
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "\n\n");
        let created = Command::new("git")
            .args(["update-ref", "refs/heads/epic/proven", &integration_base])
            .current_dir(&origin_path).output().unwrap();
        assert!(created.status.success());
        assert_eq!(git.publish_merge_candidate("epic/proven", &merge_sha, false, None),
                   TargetPushOutcome::Pushed { sha: merge_sha.clone() });
        assert_eq!(std::fs::read_to_string(marker).unwrap(),
                   format!("{merge_sha}\n{integration_base}\n"));
    }
}

/// cas-8a0b: a repository pre-push hook runs installed workspace tools in the
/// pinned push checkout. The node_modules family comes from one donor, the
/// delivery's checkout first; tracked, existing and unignored paths are never
/// shadowed, links out of a donor are refused, Git-quoted names still link,
/// an invalid pinned tree is still refused (GH #1386), and donors survive
/// checkout cleanup.
#[cfg(unix)]
#[test]
fn merge_publication_hook_runs_donor_dependencies_against_the_pinned_tree_cas_8a0b() {
    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }
    // Shaped like pnpm: the workspace shim resolves into the same donor's root store.
    fn install(root: &Path, works: bool) {
        let store = root.join("node_modules/.pnpm/eslint@1/node_modules/eslint/bin");
        std::fs::create_dir_all(&store).unwrap();
        crate::test_paths::warm_stub(
            &store.join("eslint.sh"),
            if works { "#!/bin/sh\necho eslint-ran\n" } else { "#!/bin/sh\nexit 1\n" },
        );
        let bin = root.join("apps/backend/node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(
            "../../../../node_modules/.pnpm/eslint@1/node_modules/eslint/bin/eslint.sh",
            bin.join("eslint"),
        )
        .unwrap();
        std::fs::write(root.join("vendor/node_modules/donor-only.txt"), "donor\n").unwrap();
        std::fs::create_dir_all(root.join("venv/bin")).unwrap();
        // Git quotes this name; a link to another checkout's install is refused.
        std::fs::create_dir_all(root.join("apps/web\"v2/node_modules")).unwrap();
        let foreign = root.with_extension("foreign");
        std::fs::create_dir_all(&foreign).unwrap();
        std::os::unix::fs::symlink(&foreign, root.join("apps/api/node_modules")).unwrap();
    }
    for (worker_installs, valid) in [(true, true), (false, true), (true, false)] {
        let (temp, origin, local) = create_repo_with_origin();
        let git = GitOperations::new(local.clone());
        for dir in ["apps/backend", "apps/api", "apps/web\"v2", "vendor/node_modules"] {
            std::fs::create_dir_all(local.join(dir)).unwrap();
            std::fs::write(local.join(dir).join("package.json"), "{}\n").unwrap();
        }
        std::fs::write(local.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(local.join("vendor/node_modules/tracked.txt"), "tracked\n").unwrap();
        std::fs::write(local.join("push-input.txt"), "valid\n").unwrap();
        git_in(&local, &["add", "-f", "."]);
        git_in(&local, &["commit", "-q", "-m", "monorepo"]);
        let worker = temp.path().join("worker");
        git_in(&local, &["worktree", "add", "-q", "-b", "factory/worker", worker.to_str().unwrap()]);
        if !valid {
            commit_file(&local, "push-input.txt", "invalid\n");
        }
        // The fallback root's install is broken whenever the worker has one.
        if worker_installs {
            install(&worker, true);
        }
        install(&local, !worker_installs);
        let log = temp.path().join("eslint.log");
        crate::test_paths::warm_stub(&local.join(".git/hooks/pre-push"), &format!(
            "#!/bin/sh\ntest \"$(cat push-input.txt)\" = valid || exit 1\n\
             test -f vendor/node_modules/tracked.txt || exit 2\n\
             test ! -e vendor/node_modules/donor-only.txt || exit 3\n\
             test ! -e venv || exit 4\ntest -d 'apps/web\"v2/node_modules' || exit 6\n\
             test ! -e apps/api/node_modules || exit 7\n\
             apps/backend/node_modules/.bin/eslint > '{}' || exit 5\n",
            log.display(),
        ));
        let before = git_in(&origin, &["rev-parse", "main"]);
        let head = git.resolve_commit("main").unwrap();

        let outcome = git.publish_merge_candidate("main", &head, false, Some(worker.as_path()));

        let case = format!("worker_installs={worker_installs} valid={valid}: {outcome:?}");
        if valid {
            assert_eq!(outcome, TargetPushOutcome::Pushed { sha: head.clone() }, "{case}");
            assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "eslint-ran", "{case}");
            assert_eq!(git_in(&origin, &["rev-parse", "main"]), head, "{case}");
        } else {
            assert!(!outcome.is_published(), "{case}");
            assert!(!log.exists(), "{case}");
            assert_eq!(git_in(&origin, &["rev-parse", "main"]), before, "{case}");
        }
        let donors = if worker_installs { vec![&worker, &local] } else { vec![&local] };
        for donor in donors {
            assert!(donor.join("apps/backend/node_modules/.bin/eslint").is_file(), "{case}");
            assert!(donor.join("vendor/node_modules/donor-only.txt").is_file(), "{case}");
        }
        let checkouts = std::fs::read_dir(local.join(".git/cas-merge")).unwrap().count();
        assert_eq!(checkouts, 0, "{case}");
    }
}

/// AC3: the close guard's measurement — which is what rejected the worker
/// with "N commit(s) from this task not on main" — flips from stranded to
/// merged once the target is published, and nothing else changes.
#[test]
fn close_guard_origin_view_only_sees_the_merge_after_the_target_is_published() {
    let (_temp, _origin_path, local_path, merge_sha) = merged_locally_with_origin_behind();
    let git = GitOperations::new(local_path.clone());

    // A checkout that only ever sees origin (the shape of any other worker's
    // repo, and of the close guard after it fetches) still calls this work
    // stranded while the merge is local-only.
    let origin_only = Command::new("git")
        .args([
            "rev-list",
            "--count",
            "factory/kind-newt-49",
            "--not",
            "origin/main",
        ])
        .current_dir(&local_path)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&origin_only.stdout).trim(),
        "1",
        "pre-push, origin/main must not contain the worker commit"
    );

    assert!(matches!(
        git.publish_branch_to_origin("main"),
        TargetPushOutcome::Pushed { .. }
    ));

    // Post-push both refs agree, so the guard proceeds. This is the close
    // guard's count: commits on neither the local nor the origin target.
    let stranded = Command::new("git")
        .args([
            "rev-list",
            "--count",
            "main..factory/kind-newt-49",
            "--not",
            "origin/main",
        ])
        .current_dir(&local_path)
        .output()
        .unwrap();
    assert!(stranded.status.success());
    assert_eq!(
        String::from_utf8_lossy(&stranded.stdout).trim(),
        "0",
        "after publishing, the merge-state guard must see zero stranded commits"
    );
    assert_eq!(
        git.resolve_commit("origin/main").as_deref(),
        Some(merge_sha.as_str())
    );
}

/// A diverged remote must be reported, never force-pushed over.
#[test]
fn publish_branch_to_origin_reports_non_fast_forward_on_diverged_remote() {
    let (temp, origin_path, local_path, merge_sha) = merged_locally_with_origin_behind();
    advance_origin_main(&temp, &origin_path, 1);

    let git = GitOperations::new(local_path.clone());
    let origin_tip_before = {
        // Read the remote's real tip, not this clone's stale tracking ref.
        let out = Command::new("git")
            .args([
                "--git-dir",
                origin_path.to_str().unwrap(),
                "rev-parse",
                "main",
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    let outcome = git.publish_branch_to_origin("main");
    // cas-42e1: this end-to-end rejection is now classified precisely rather
    // than collapsed into the generic failure, because the remedy differs in
    // kind — repeating the push cannot work.
    match &outcome {
        TargetPushOutcome::NonFastForward { sha, reason, .. } => {
            assert_eq!(sha, &merge_sha);
            assert!(!reason.is_empty(), "the failure must carry a reason");
        }
        other => panic!("diverged remote must report NonFastForward, got {other:?}"),
    }
    assert!(!outcome.is_published());

    let out = Command::new("git")
        .args([
            "--git-dir",
            origin_path.to_str().unwrap(),
            "rev-parse",
            "main",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        origin_tip_before,
        "a non-fast-forward must never be clobbered"
    );
}

#[test]
fn publish_branch_to_origin_bounds_its_wall_clock() {
    let (_temp, _origin_path, local_path, _sha) = merged_locally_with_origin_behind();
    let git = GitOperations::new(local_path);

    // A zero timeout kills the push before it can finish; the point is that a
    // hung remote degrades to a loud NotPushed instead of blocking the MCP
    // handler forever.
    let outcome = git.publish_branch_to_origin_bounded("main", std::time::Duration::from_millis(0));
    assert!(
        matches!(outcome, TargetPushOutcome::NotPushed { .. }),
        "a timed-out push must report NotPushed, got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// cas-42e1 (GH #703 "Also observed"): worktree_merge against a target whose
// origin has moved.
//
// The reported failure: another supervisor's PR landed, so `origin/<target>`
// was AHEAD; the merge ran against the stale local target, the push was
// rejected non-fast-forward, and the receipt announced "origin/<target> ... is
// BEHIND" with `git push origin <target>` as the required next step — the
// inverse of the real condition, and a command that cannot succeed.
// ---------------------------------------------------------------------------

#[test]
fn a_target_behind_origin_is_fast_forwarded_before_the_merge() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    let old_tip = GitOperations::new(local_path.clone())
        .resolve_commit("main")
        .unwrap();
    advance_origin_main(&temp, &origin_path, 1);
    let new_tip = {
        let git = GitOperations::new(local_path.clone());
        git.fetch_branch("main").unwrap();
        git.resolve_commit("origin/main").unwrap()
    };

    let git = GitOperations::new(local_path.clone());
    let outcome = git.reconcile_target_with_origin("main");

    match outcome {
        TargetReconcile::FastForwarded {
            from,
            to,
            commits_gained,
        } => {
            assert_eq!(from, old_tip);
            assert_eq!(to, new_tip);
            assert_eq!(commits_gained, 1);
        }
        other => panic!("a strictly-behind target must fast-forward, got {other:?}"),
    }
    assert_eq!(
        git.resolve_commit("main").unwrap(),
        new_tip,
        "the local target must actually move, not merely be reported as moved"
    );
}

#[test]
fn a_diverged_target_is_refused_and_left_untouched() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    advance_origin_main(&temp, &origin_path, 1);
    // A local-only commit on main makes this a true divergence rather than a
    // fast-forward: both sides now hold work the other lacks.
    commit_file(&local_path, "local-only.txt", "supervisor's own commit\n");
    let local_tip = GitOperations::new(local_path.clone())
        .resolve_commit("main")
        .unwrap();

    let git = GitOperations::new(local_path.clone());
    match git.reconcile_target_with_origin("main") {
        TargetReconcile::Diverged {
            local,
            remote,
            ahead,
            behind,
        } => {
            assert_eq!(local, local_tip);
            assert_ne!(remote, local_tip);
            assert_eq!(ahead, 1, "one local-only commit");
            assert_eq!(behind, 1, "one commit only on origin");
        }
        other => panic!("divergence must be refused, got {other:?}"),
    }
    assert_eq!(
        git.resolve_commit("main").unwrap(),
        local_tip,
        "a refusal must not move the operator's local target"
    );
}

/// cas-26c7. A target that is ahead of origin and behind it by nothing is
/// unpublished, not diverged. Reporting it as divergence sent the operator a
/// `git merge origin/<target>` recipe that is a no-op in this state: running it
/// changed nothing, the retry produced the identical refusal, and every exit
/// left involved bypassing the tool. Origin has not moved here, so there is
/// nothing to reconcile and nothing to refuse.
#[test]
fn a_target_only_ahead_of_origin_is_not_diverged() {
    let (_temp, _origin_path, local_path) = create_repo_with_origin();
    commit_file(&local_path, "unpublished.txt", "landed locally, not pushed\n");
    let git = GitOperations::new(local_path.clone());
    let local_tip = git.resolve_commit("main").unwrap();

    match git.reconcile_target_with_origin("main") {
        TargetReconcile::AheadOfRemote {
            local,
            remote,
            ahead,
        } => {
            assert_eq!(local, local_tip);
            assert_ne!(remote, local_tip, "origin must still be at the older tip");
            assert_eq!(ahead, 1, "one unpublished commit");
        }
        other => panic!("an ahead-only target must not be reported as diverged, got {other:?}"),
    }
    assert_eq!(
        git.resolve_commit("main").unwrap(),
        local_tip,
        "classifying an unpublished target must not move it"
    );
}

/// The same state, several commits deep: the count must be the real number of
/// unpublished commits, because the operator reads it to decide what to push.
#[test]
fn an_ahead_only_target_reports_every_unpublished_commit() {
    let (_temp, _origin_path, local_path) = create_repo_with_origin();
    for i in 0..3 {
        commit_file(&local_path, &format!("unpublished-{i}.txt"), "local\n");
    }

    let git = GitOperations::new(local_path);
    match git.reconcile_target_with_origin("main") {
        TargetReconcile::AheadOfRemote { ahead, .. } => assert_eq!(ahead, 3),
        other => panic!("expected an ahead-only classification, got {other:?}"),
    }
}

#[test]
fn an_unreachable_origin_degrades_explicitly_instead_of_blocking_the_merge() {
    let (_temp, origin_path, local_path) = create_repo_with_origin();
    // Delete the remote out from under the clone: fetch now fails the way an
    // offline or auth-broken remote does.
    std::fs::remove_dir_all(&origin_path).unwrap();

    let git = GitOperations::new(local_path.clone());
    let local_tip = git.resolve_commit("main").unwrap();
    match git.reconcile_target_with_origin("main") {
        TargetReconcile::FetchFailed { local, reason } => {
            assert_eq!(local.as_deref(), Some(local_tip.as_str()));
            assert!(!reason.is_empty(), "the failure must carry a diagnostic");
        }
        other => panic!("an unreachable origin must degrade, not block, got {other:?}"),
    }
    assert_eq!(
        git.resolve_commit("main").unwrap(),
        local_tip,
        "a failed fetch must leave the target exactly where it was"
    );
}

#[test]
fn a_target_already_current_with_origin_reports_no_work() {
    let (_temp, _origin_path, local_path) = create_repo_with_origin();
    let git = GitOperations::new(local_path);
    assert!(
        matches!(
            git.reconcile_target_with_origin("main"),
            TargetReconcile::AlreadyCurrent { .. }
        ),
        "an in-sync target needs no reconciliation"
    );
}

#[test]
fn a_non_fast_forward_rejection_is_classified_as_such() {
    let rejections = [
        // git's own rejection text, verbatim from a push whose remote moved.
        " ! [rejected]        main -> main (fetch first)\n\
         error: failed to push some refs to '/tmp/origin.git'\n\
         hint: Updates were rejected because the remote contains work that you do\n\
         hint: not have locally.",
        // cas-d8ab: receive-pack's compare-and-swap rejections, when a peer
        // moved the ref while this push's pre-push hook ran.
        " ! [remote rejected] main -> main (incorrect old value provided)\n\
         error: failed to push some refs to '/tmp/origin.git'",
        " ! [remote rejected] main -> main (cannot lock ref 'refs/heads/main': is at \
         1111111111111111111111111111111111111111 but expected \
         2222222222222222222222222222222222222222)\n\
         error: failed to push some refs to '/tmp/origin.git'",
    ];
    for stderr in rejections {
        let outcome = crate::worktree::git::branch_ops::classify_push_rejection(
            "main",
            "main",
            "aaaaaaaaaaaa".to_string(),
            Some("bbbbbbbbbbbb".to_string()),
            stderr,
        );
        match outcome {
            TargetPushOutcome::NonFastForward {
                sha,
                remote_sha,
                reason,
            } => {
                assert_eq!(sha, "aaaaaaaaaaaa");
                assert_eq!(remote_sha.as_deref(), Some("bbbbbbbbbbbb"));
                assert!(reason.contains("rejected"), "{reason}");
            }
            other => panic!("a non-fast-forward push must be classified, got {other:?} for {stderr}"),
        }
    }
}

#[test]
fn an_ordinary_push_failure_is_still_a_plain_not_pushed() {
    // Guard against the new arms swallowing unrelated failures: an auth
    // failure, and a ref lock held by another process (no compare-and-swap).
    let failures = [
        "fatal: could not read Username for 'https://github.com': No such device",
        " ! [remote rejected] main -> main (cannot lock ref 'refs/heads/main': Unable to \
         create '/srv/origin.git/refs/heads/main.lock': File exists.)\n\
         error: failed to push some refs to '/srv/origin.git'",
    ];
    for stderr in failures {
        let outcome = crate::worktree::git::branch_ops::classify_push_rejection(
            "main",
            "main",
            "aaaaaaaaaaaa".to_string(),
            None,
            stderr,
        );
        assert!(
            matches!(outcome, TargetPushOutcome::NotPushed { .. }),
            "not a non-fast-forward: {stderr}"
        );
    }
}

/// cas-d8ab: a peer published a commit that conflicts with the local
/// delivery. The single automatic fetch/merge retry refuses, and neither the
/// local target nor origin moves.
#[test]
fn a_conflicting_peer_update_refuses_the_publication_retry_cas_d8ab() {
    let (temp, origin_path, local_path) = create_repo_with_origin();
    let peer = temp.path().join("peer");
    Command::new("git")
        .args(["clone", origin_path.to_str().unwrap(), peer.to_str().unwrap()])
        .output()
        .unwrap();
    for (key, value) in [("user.email", "peer@test.com"), ("user.name", "Peer")] {
        Command::new("git").args(["config", key, value]).current_dir(&peer).output().unwrap();
    }
    commit_file(&peer, "README.md", "# Peer delivery\n");
    Command::new("git").args(["push", "-q", "origin", "main"]).current_dir(&peer).output().unwrap();
    commit_file(&local_path, "README.md", "# Local delivery\n");
    let origin_tip = || {
        let out = Command::new("git").args(["rev-parse", "main"]).current_dir(&origin_path).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let peer_tip = origin_tip();
    let git = GitOperations::new(local_path.clone());
    let local_tip = git.resolve_commit("main").unwrap();

    match git.publish_merge_target_with_retry("main") {
        TargetPushOutcome::NonFastForward { sha, reason, .. } => {
            assert_eq!(sha, local_tip);
            // pin: and that a merge conflict is why (cas-590a).
            assert!(reason.contains("Merge conflict"), "{reason}");
        }
        other => panic!("a conflicting peer update must refuse the retry, got {other:?}"),
    }
    assert_eq!(git.resolve_commit("main").unwrap(), local_tip, "the local target stays put");
    assert_eq!(origin_tip(), peer_tip, "origin keeps the peer's tip");
    let worktrees = Command::new("git").args(["worktree", "list", "--porcelain"]).current_dir(&local_path).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&worktrees.stdout).lines().filter(|line| line.starts_with("worktree ")).count(),
        1,
        "the retry's temporary merge worktree is removed"
    );
}

/// cas-0f04 characterization. Builds the exact shape that stranded the epic
/// integration checkout: the target branch is checked out in a SECOND linked
/// worktree while a canonical merge advances the branch ref from elsewhere.
///
/// Returns (temp, sibling_guard, repo_root, sibling_worktree_path, target_branch).
fn repo_with_target_checked_out_in_a_second_worktree() -> (TempDir, TempDir, PathBuf, PathBuf, String) {
    let (temp, repo_path) = create_test_repo();
    let git = |args: &[&str], dir: &PathBuf| {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // The integration branch, and a second linked worktree that has it out —
    // the dedicated merge checkout in the real incident.
    git(&["branch", "epic/target"], &repo_path);
    // Keep this linked checkout outside the repository tree so fixture
    // scaffolding never appears in `git status`, but let tempfile allocate a
    // fresh path for every test invocation. A PID-only name is shared by all
    // Rust test threads in this process; concurrent callers used to remove or
    // dirty one another's checkout.
    let sibling_guard = tempfile::Builder::new()
        .prefix("cas-0f04-epic-checkout-")
        .tempdir_in(temp.path().parent().unwrap())
        .expect("sibling worktree tempdir");
    let sibling = sibling_guard.path().to_path_buf();
    git(
        &[
            "worktree",
            "add",
            sibling.to_str().unwrap(),
            "epic/target",
        ],
        &repo_path,
    );

    // A worker branch with real content to merge in. It also rewrites
    // README.md, so the two trees genuinely differ on a pre-existing path —
    // without that, an edit to README.md in a sibling checkout is not at risk
    // and git has nothing to refuse.
    git(&["checkout", "-q", "-b", "factory/worker"], &repo_path);
    std::fs::write(repo_path.join("delivered.txt"), "worker delivery\n").unwrap();
    std::fs::write(repo_path.join("README.md"), "# Test\nworker edit\n").unwrap();
    git(&["add", "."], &repo_path);
    git(&["commit", "-q", "-m", "worker delivery"], &repo_path);
    // Leave the primary checkout somewhere else entirely, as a supervisor's
    // shell would be.
    git(&["checkout", "-q", "master"], &repo_path);

    (
        temp,
        sibling_guard,
        repo_path,
        sibling,
        "epic/target".to_string(),
    )
}

fn worktree_status(dir: &PathBuf) -> String {
    let out = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// cas-0f04. A canonical merge advanced the epic ref 35 commits while the
/// dedicated integration checkout stayed at an ancestor, so `git status` there
/// showed phantom staged reverse diffs and every merge attempt refused. Git
/// forbids checking one branch out in two worktrees, but `update-ref` — which
/// merge_branch_via_temp_worktree uses to advance the target — bypasses that
/// protection and notifies no one.
///
/// A clean sibling checkout has nothing to preserve, so the merge must leave
/// it consistent rather than stranded.
#[test]
fn merging_updates_a_clean_linked_checkout_of_the_target() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path);

    let new_tip = git
        .merge_branch_via_temp_worktree(&target, "factory/worker", true)
        .expect("merge must succeed")
        .expect("merge must produce a tip");

    assert_eq!(
        worktree_status(&sibling),
        "",
        "the sibling checkout must not be left with phantom reverse diffs"
    );
    assert!(
        sibling.join("delivered.txt").exists(),
        "the merged file must be present in the refreshed checkout"
    );
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        new_tip,
        "the sibling checkout must sit at the new tip"
    );
}

/// cas-0f04. The refusal half of the contract: a sibling checkout that holds
/// real uncommitted work must stop the merge BEFORE the ref moves, and must
/// leave that work byte-for-byte intact. Advancing first and apologising later
/// is what stranded the integration checkout.
#[test]
fn merging_refuses_when_a_linked_checkout_of_the_target_is_dirty() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path);
    let tip_before = git.resolve_commit(&target).unwrap();

    let precious = sibling.join("in-progress.txt");
    std::fs::write(&precious, "supervisor's uncommitted work\n").unwrap();

    let error = git
        .merge_branch_via_temp_worktree(&target, "factory/worker", true)
        .expect_err("a dirty checkout of the target must refuse");

    match &error {
        GitError::TargetCheckedOutDirty {
            branch, checkout, ..
        } => {
            assert_eq!(branch, &target);
            assert_eq!(checkout, &sibling.canonicalize().unwrap());
        }
        other => panic!("expected TargetCheckedOutDirty, got {other:?}"),
    }
    let text = error.to_string();
    assert!(text.contains("NO MERGE WAS ATTEMPTED"), "{text}");
    assert!(text.contains("commit or stash it"), "{text}");
    assert!(
        text.contains("do NOT reset or check it out over"),
        "the refusal must never suggest resetting over the operator's work: {text}"
    );
    assert!(
        !text.to_lowercase().contains("read-tree"),
        "the refusal must not hand over a recovery that erases edits: {text}"
    );

    assert_eq!(
        git.resolve_commit(&target).unwrap(),
        tip_before,
        "a refusal must not move the target ref"
    );
    assert_eq!(
        std::fs::read_to_string(&precious).unwrap(),
        "supervisor's uncommitted work\n",
        "the uncommitted work must be untouched"
    );
    let _ = std::fs::remove_dir_all(&sibling);
}

/// The pre-existing protection must survive: with no other checkout holding
/// the target, the merge still runs in the ephemeral worktree and still leaves
/// the primary checkout's HEAD exactly where the operator left it (cas-4702,
/// GH #68/#73).
#[test]
fn merging_still_leaves_the_primary_checkout_untouched_when_no_sibling_holds_the_target() {
    let (temp, repo_path) = create_test_repo();
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo_path).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["branch", "epic/target"]);
    run(&["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(repo_path.join("delivered.txt"), "worker delivery\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "worker delivery"]);
    run(&["checkout", "-q", "master"]);
    // Residue unrelated to the merge: GH #73 established this must not block.
    std::fs::write(repo_path.join("unrelated.txt"), "supervisor scratch\n").unwrap();

    let git = GitOperations::new(repo_path.clone());
    let head_before = git.current_branch().unwrap();
    git.merge_branch_via_temp_worktree("epic/target", "factory/worker", true)
        .expect("an unrelated-residue merge must still succeed")
        .expect("the merge must produce a tip");

    assert_eq!(
        git.current_branch().unwrap(),
        head_before,
        "the primary checkout's branch must not move"
    );
    assert_eq!(
        std::fs::read_to_string(repo_path.join("unrelated.txt")).unwrap(),
        "supervisor scratch\n",
        "unrelated residue must survive the merge"
    );
    assert!(
        !repo_path.join("delivered.txt").exists(),
        "the merge must not check its result out into the primary checkout"
    );
    drop(temp);
}

/// cas-0f04, review follow-up. The gap between "this checkout was clean" and
/// the refresh that runs after the compare-and-swap is real: someone can edit
/// the checkout in that window. A `--reset` justified by the earlier
/// observation would erase those edits silently, so the refresh must be
/// evaluated by git at the moment it writes.
///
/// This drives the exact function the merge calls post-CAS, with an edit
/// injected into that window.
#[test]
fn a_refresh_refuses_to_overwrite_an_edit_made_after_the_cleanliness_check() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let old_tip = git.resolve_commit(&target).unwrap();

    // Publish a new tip the way the merge does, without touching the sibling.
    let new_tip = {
        let out = Command::new("git")
            .args(["rev-parse", "factory/worker"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git.compare_and_swap_ref(&target, &new_tip, &old_tip).unwrap();

    // The injected edit: it appears AFTER the pre-merge cleanliness check and
    // BEFORE the refresh, exactly the window the review named.
    let precious = sibling.join("README.md");
    std::fs::write(&precious, "edited during the merge window\n").unwrap();

    let outcome = git.refresh_linked_checkout(&sibling, &target, &old_tip, &new_tip);

    match outcome {
        CheckoutRefresh::LeftStale { reason } => {
            assert!(!reason.is_empty(), "the refusal must carry git's reason");
        }
        CheckoutRefresh::Updated => {
            panic!("the refresh overwrote an edit made after the cleanliness check")
        }
    }
    assert_eq!(
        std::fs::read_to_string(&precious).unwrap(),
        "edited during the merge window\n",
        "the edit made inside the window must survive untouched"
    );
    let _ = std::fs::remove_dir_all(&sibling);
}

/// The same function on a checkout that really is untouched: it advances, so
/// the guard above is not simply refusing everything.
#[test]
fn a_refresh_advances_a_checkout_that_is_still_clean() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let old_tip = git.resolve_commit(&target).unwrap();
    let new_tip = {
        let out = Command::new("git")
            .args(["rev-parse", "factory/worker"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git.compare_and_swap_ref(&target, &new_tip, &old_tip).unwrap();

    assert_eq!(
        git.refresh_linked_checkout(&sibling, &target, &old_tip, &new_tip),
        CheckoutRefresh::Updated
    );
    assert_eq!(worktree_status(&sibling), "");
    assert!(sibling.join("delivered.txt").exists());
    let _ = std::fs::remove_dir_all(&sibling);
}

/// cas-0f04, review follow-up. The injected edit can also be STAGED — a user
/// who ran `git add` in that checkout during the window has work that lives
/// only in the index. A guard that only noticed unstaged modifications would
/// destroy exactly that. Staged and unstaged are asserted separately because
/// they are separate failure modes.
#[test]
fn a_refresh_preserves_a_staged_edit_made_after_the_cleanliness_check() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let old_tip = git.resolve_commit(&target).unwrap();
    let new_tip = {
        let out = Command::new("git")
            .args(["rev-parse", "factory/worker"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git.compare_and_swap_ref(&target, &new_tip, &old_tip).unwrap();

    // Staged, not merely written: the content exists only in that index.
    let precious = sibling.join("README.md");
    std::fs::write(&precious, "staged during the merge window\n").unwrap();
    let add = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert!(add.status.success());

    let outcome = git.refresh_linked_checkout(&sibling, &target, &old_tip, &new_tip);

    assert!(
        matches!(outcome, CheckoutRefresh::LeftStale { .. }),
        "a staged edit made inside the window must not be overwritten, got {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&precious).unwrap(),
        "staged during the merge window\n",
        "the staged content must survive byte-for-byte"
    );
    let staged = Command::new("git")
        .args(["diff", "--cached", "--name-only"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&staged.stdout).contains("README.md"),
        "the staged entry itself must still be staged"
    );
    let _ = std::fs::remove_dir_all(&sibling);
}

/// cas-0f04, review follow-up. A tracing warning is not delivery: the MCP
/// caller reads a receipt, not this process's log. A merge that leaves a
/// checkout stranded must say so in the operator-visible text, or it is the
/// same silent-state defect one layer up.
#[test]
fn a_stale_checkout_is_reported_to_the_caller_not_only_logged() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let old_tip = git.resolve_commit(&target).unwrap();
    let new_tip = {
        let out = Command::new("git")
            .args(["rev-parse", "factory/worker"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git.compare_and_swap_ref(&target, &new_tip, &old_tip).unwrap();

    // Work appears in the window, so the refresh must decline.
    std::fs::write(sibling.join("README.md"), "edited in the window\n").unwrap();
    assert!(matches!(
        git.refresh_linked_checkout(&sibling, &target, &old_tip, &new_tip),
        CheckoutRefresh::LeftStale { .. }
    ));
    git.record_stale_checkout_for_test(&target, &sibling, &old_tip, &new_tip, "not uptodate");

    let notes = git.take_stale_checkout_notes();
    assert_eq!(notes.len(), 1, "the caller must receive exactly one note");
    let note = &notes[0];
    assert!(note.contains(&sibling.display().to_string()), "{note}");
    assert!(note.contains(&old_tip[..12]), "{note}");
    assert!(note.contains(&new_tip[..12]), "{note}");
    assert!(note.contains("Nothing there was overwritten"), "{note}");
    assert!(
        !note.contains("still describe"),
        "the note must not claim what the checkout now contains — it may have been \
         edited, staged into, or switched branches: {note}"
    );
    assert!(note.contains("commit or stash"), "{note}");
    assert!(
        !note.to_lowercase().contains("read-tree") && !note.to_lowercase().contains("reset"),
        "the note must not hand over a recovery that erases the work: {note}"
    );

    // Draining is one-shot: a later merge must not re-report a stale checkout
    // that has since been dealt with.
    assert!(git.take_stale_checkout_notes().is_empty());
    let _ = std::fs::remove_dir_all(&sibling);
}

/// A checkout that switched to a different branch inside the window must not
/// be advanced to the old target's tip — that would be a silent checkout of a
/// branch nobody asked for.
#[test]
fn a_checkout_switched_to_another_branch_is_not_refreshed_as_the_target() {
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let old_tip = git.resolve_commit(&target).unwrap();
    let new_tip = {
        let out = Command::new("git")
            .args(["rev-parse", "factory/worker"])
            .current_dir(&repo_path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git.compare_and_swap_ref(&target, &new_tip, &old_tip).unwrap();

    // The operator moved that checkout onto their own branch in the window.
    let switched = Command::new("git")
        .args(["checkout", "-q", "-b", "operator/elsewhere"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert!(switched.status.success());

    match git.refresh_linked_checkout(&sibling, &target, &old_tip, &new_tip) {
        CheckoutRefresh::LeftStale { reason } => {
            assert!(
                reason.contains("operator/elsewhere"),
                "the refusal must name the branch it found: {reason}"
            );
        }
        CheckoutRefresh::Updated => {
            panic!("a checkout on another branch must never be advanced to the target's tip")
        }
    }
    assert!(
        !sibling.join("delivered.txt").exists(),
        "the target's content must not appear on the operator's branch"
    );
    let _ = std::fs::remove_dir_all(&sibling);
}

/// cas-0f04, review follow-up. If git cannot say which worktrees hold the
/// target, there is no basis for claiming the advance is safe for them. An
/// empty inventory used to mean "nobody holds it", so a failed enumeration
/// silently authorised the ref move — the same fail-open shape as the bug
/// itself. It must refuse, and refuse before anything is written.
#[test]
fn an_unreadable_checkout_inventory_refuses_before_touching_anything() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, _sibling_guard, repo_path, sibling, target) =
        repo_with_target_checked_out_in_a_second_worktree();
    let git = GitOperations::new(repo_path.clone());
    let tip_before = git.resolve_commit(&target).unwrap();
    let sibling_head_before = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    let sibling_status_before = worktree_status(&sibling);

    env.set("CAS_TEST_FAIL_WORKTREE_LIST", "1");
    let error = git
        .merge_branch_via_temp_worktree(&target, "factory/worker", true)
        .expect_err("an unknown inventory must refuse the merge");

    match &error {
        GitError::CheckoutInventoryUnavailable { branch, .. } => assert_eq!(branch, &target),
        other => panic!("expected CheckoutInventoryUnavailable, got {other:?}"),
    }

    // Nothing moved: not the ref, not the sibling's HEAD, not its files.
    assert_eq!(git.resolve_commit(&target).unwrap(), tip_before);
    let sibling_head_after = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert_eq!(sibling_head_before.stdout, sibling_head_after.stdout);
    assert_eq!(worktree_status(&sibling), sibling_status_before);
    assert!(!sibling.join("delivered.txt").exists());
    let _ = std::fs::remove_dir_all(&sibling);
}

/// cas-0c988: two parallel lanes each rebuilt a committed output file from
/// their own source change. Merging both into the epic used to conflict on
/// that file. Now the output merges without a conflict (the `cas-generated`
/// driver keeps the epic's copy) and the repository's regeneration script
/// rebuilds it from the merged source.
#[test]
fn parallel_lanes_merge_generated_output_without_conflict_and_regenerate_it_cas_0c988() {
    let (_temp, repo) = create_test_repo();
    let git_ops = GitOperations::new(repo.clone());
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let write = |path: &str, body: &str| {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, body).unwrap();
    };
    let regenerate = |repo: &std::path::Path| {
        let a = std::fs::read_to_string(repo.join("src/a.txt")).unwrap();
        let b = std::fs::read_to_string(repo.join("src/b.txt")).unwrap();
        std::fs::write(repo.join("gen/out.txt"), format!("{a}{b}")).unwrap();
    };
    write(".gitattributes", "gen/** merge=cas-generated\n");
    write("src/a.txt", "a0\n");
    write("src/b.txt", "b0\n");
    write("gen/out.txt", "a0\nb0\n");
    write(
        "scripts/regenerate-generated-artifacts.sh",
        "#!/usr/bin/env bash\nset -euo pipefail\n\
         git diff --quiet \"$1\" \"$2\" -- src && exit 0\n\
         cat src/a.txt src/b.txt > gen/out.txt\n\
         if [ -n \"$(git status --porcelain -- gen)\" ]; then\n\
           git add gen && git commit -q -m 'build: regenerate gen from merged sources'\n\
         fi\n",
    );
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "generated output and its source"]);
    run(&["branch", "epic/ui"]);
    for (lane, file, body) in [("factory/one", "src/a.txt", "a1\n"), ("factory/two", "src/b.txt", "b1\n")] {
        run(&["checkout", "-q", "-b", lane, "epic/ui"]);
        write(file, body);
        regenerate(&repo);
        run(&["commit", "-q", "-am", lane]);
    }
    run(&["checkout", "-q", "epic/ui"]);

    git_ops.merge_branch("epic/ui", "factory/one", true).expect("first lane merges");
    git_ops
        .merge_branch("epic/ui", "factory/two", true)
        .expect("the second lane merges without a conflict on the generated file");

    assert_eq!(std::fs::read_to_string(repo.join("gen/out.txt")).unwrap(), "a1\nb1\n");
    assert_eq!(run(&["status", "--porcelain"]), "", "the regenerated output is committed");
    assert!(
        run(&["log", "-1", "--format=%s"]).contains("regenerate"),
        "the regeneration is its own commit on the epic"
    );
    assert_eq!(run(&["config", "--get", "merge.cas-generated.driver"]), "true");
    run(&["checkout", "-q", "-b", "factory/failed", "epic/ui"]);
    write("scripts/regenerate-generated-artifacts.sh", "#!/usr/bin/env bash\necho fixture-build-failed >&2\nexit 3\n");
    run(&["commit", "-q", "-am", "failing regeneration fixture"]);
    run(&["checkout", "-q", "epic/ui"]);
    git_ops.merge_branch("epic/ui", "factory/failed", true)
        .expect("regeneration failure retains the completed merge");
    let notes = git_ops.take_stale_checkout_notes().join("\n");
    assert!(notes.contains("fixture-build-failed"), "{notes}");
    // pin: manual recovery must install merged dependencies before building.
    assert!(notes.contains("cd hub-web && npm ci && npm run build"), "{notes}");
}

/// cas-7aa5: worktree_merge of two lanes that each add a `###` section under
/// `## [Unreleased]` keeps both sections, in merge order, without a conflict;
/// an edit to a released section still conflicts.
#[test]
fn worktree_merge_unions_unreleased_changelog_sections_cas_7aa5() {
    let (_temp, repo) = create_test_repo();
    let git_ops = GitOperations::new(repo.clone());
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let base = "# Changelog\n\n## [Unreleased]\n\n## [1.2.3] - 2026-10-10\n\n- shipped\n";
    std::fs::write(repo.join(".gitattributes"), "CHANGELOG.md merge=cas-changelog\n").unwrap();
    std::fs::write(repo.join("CHANGELOG.md"), base).unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "changelog"]);
    run(&["branch", "epic/train"]);
    for (lane, body) in [
        ("factory/one", base.replace("## [Unreleased]\n\n", "## [Unreleased]\n\n### One\n\n- one\n\n")),
        ("factory/two", base.replace("## [Unreleased]\n\n", "## [Unreleased]\n\n### Two\n\n- two\n\n")),
        ("factory/edit-a", base.replace("- shipped", "- shipped, reworded")),
        ("factory/edit-b", base.replace("- shipped", "- shipped, corrected")),
    ] {
        run(&["checkout", "-q", "-b", lane, "epic/train"]);
        std::fs::write(repo.join("CHANGELOG.md"), body).unwrap();
        run(&["commit", "-q", "-am", lane]);
    }
    run(&["checkout", "-q", "epic/train"]);
    git_ops.merge_branch("epic/train", "factory/one", true).expect("first lane");
    git_ops
        .merge_branch("epic/train", "factory/two", true)
        .expect("the second [Unreleased] section merges without a conflict");
    let changelog = std::fs::read_to_string(repo.join("CHANGELOG.md")).unwrap();
    let (one, two, released) = (
        changelog.find("### One").expect("first kept"),
        changelog.find("### Two").expect("second kept"),
        changelog.find("## [1.2.3]").unwrap(),
    );
    assert!(one < two && two < released, "{changelog}");
    assert!(!changelog.contains("<<<<<<<"), "{changelog}");

    git_ops.merge_branch("epic/train", "factory/edit-a", true).expect("first edit");
    let conflict = git_ops
        .merge_branch("epic/train", "factory/edit-b", true)
        .expect_err("a second edit to a released line still conflicts");
    assert!(matches!(conflict, GitError::MergeConflictPaths(ref paths) if paths.iter().any(|p| p == "CHANGELOG.md")), "{conflict:?}");
}
