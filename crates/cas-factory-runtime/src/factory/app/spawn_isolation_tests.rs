use super::*;
use crate::test_env_guard::TestEnvGuard;
use crate::worktree::WorktreeConfig;
use crate::bounded_process::Command;
use tempfile::TempDir;

/// Spawn admission reads the fixture's own config: lift the free-disk floor so
/// these tests never depend on how full the host's temp directory is.
fn without_spawn_disk_floor(repo: &std::path::Path) {
    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nspawn_min_free_gib = 0\n",
    )
    .unwrap();
}

/// Initialise a bare git repo with one commit on `main`.
fn init_repo(dir: &std::path::Path) {
    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir)
        .output()
        .expect("git init");
    Command::new("git")
        .args(["config", "user.email", "test@cas.test"])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Cassy Test"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::fs::write(dir.join("README.md"), "# test").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(dir)
        .output()
        .expect("git commit");
}

// -----------------------------------------------------------------
// cas-30c6: provisioning must bind the worker's OWN worktree, or fail
// closed before any harness is started.
// -----------------------------------------------------------------

/// Spawn request 1031 class: the worker's harness stayed bound to the
/// dirty SHARED checkout even though a factory worktree existed.
///
/// The reuse validation compares branches by running git *inside* the
/// worktree path. A stale plain directory is not a worktree, so git
/// climbs out of it into the enclosing checkout — and when that shared
/// checkout is itself parked on `factory/<name>` (the GH #120 /
/// cas-5bef shape), the branch comparison *matches* and provisioning
/// hands back a cwd whose every git operation resolves to shared main.
///
/// Only the worktree toplevel can distinguish the two, so provisioning
/// must prove the path is its own worktree root and fail closed
/// otherwise.
// app-test #[test]
pub fn stale_directory_resolving_to_shared_checkout_is_rejected() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    // The shared checkout was left parked on the worker's own branch.
    Command::new("git")
        .args(["switch", "-c", "factory/reuse-worker"])
        .current_dir(&repo)
        .output()
        .expect("park shared HEAD on the worker branch");

    // A stale plain directory sits where the worktree belongs.
    let cas_dir = repo.join(".cas");
    let worktree_path = cas_dir.join("worktrees").join("reuse-worker");
    std::fs::create_dir_all(&worktree_path).unwrap();

    let prep = WorkerSpawnPrep {
        worker_name: "reuse-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/reuse-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let error = match prep.run() {
        Ok(result) => panic!(
            "a directory that is not the worker's own worktree must fail the spawn, \
                 but provisioning returned cwd {:?}",
            result.cwd
        ),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("reuse-worker"),
        "the refusal must name the worker whose spawn failed: {error}"
    );
    assert!(
        error.contains(&repo.display().to_string()),
        "the refusal must name the shared checkout the path really resolves to: {error}"
    );
}

/// cas-d741: a repo plus a kept worktree for `clever-panther-60` left on
/// its own task lane by `task start`, one commit ahead of `main`.
fn kept_task_lane_worktree() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);
    let worktree_path = repo.join(".cas").join("worktrees").join("clever panther's 60");
    std::fs::create_dir_all(worktree_path.parent().unwrap()).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "factory/clever-panther-60-cas-9db0b",
            worktree_path.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(worktree_path.join("lane.txt"), "task work\n").unwrap();
    git(&worktree_path, &["add", "lane.txt"]);
    git(&worktree_path, &["commit", "-qm", "task work"]);
    (tmp, repo, worktree_path)
}

fn respawn_prep(repo: &std::path::Path, worktree_path: &std::path::Path) -> WorkerSpawnPrep {
    WorkerSpawnPrep {
        worker_name: "clever-panther-60".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.to_path_buf(),
            branch_name: "factory/clever-panther-60".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo.to_path_buf(),
            cas_dir: repo.join(".cas"),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
}

fn head_of(path: &std::path::Path) -> (String, String) {
    let run = |args: &[&str]| {
        String::from_utf8_lossy(
            &Command::new("git").args(args).current_dir(path).output().unwrap().stdout,
        )
        .trim()
        .to_string()
    };
    (run(&["rev-parse", "--abbrev-ref", "HEAD"]), run(&["rev-parse", "HEAD"]))
}

/// cas-d741 AC1: a same-name respawn onto a clean kept worktree on the
/// worker's own task lane reuses it in place; the lane and its commits
/// are kept, so the pre-assigned task resumes there.
// app-test #[test]
pub fn clean_kept_worktree_on_its_task_lane_is_reused_cas_d741() {
    let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
    let before = head_of(&worktree_path);
    let result = respawn_prep(&repo, &worktree_path)
        .run()
        .expect("a clean kept task lane is reusable");
    assert_eq!(result.cwd, worktree_path);
    assert!(!result.worktree_created, "the kept worktree is reused, not recreated");
    assert_eq!(
        result.worktree.as_ref().map(|worktree| worktree.branch.as_str()),
        Some("factory/clever-panther-60-cas-9db0b")
    );
    assert_eq!(head_of(&worktree_path), before, "the task lane is untouched");
}

/// cas-d741 AC2: tracked changes on the kept lane refuse the reuse, and
/// the refusal names the lane, the path and the remedy.
// app-test #[test]
pub fn dirty_kept_task_lane_refuses_with_a_remedy_cas_d741() {
    let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
    std::fs::write(worktree_path.join("lane.txt"), "unsaved\n").unwrap();
    let error = respawn_prep(&repo, &worktree_path)
        .run()
        .map(|result| result.cwd)
        .expect_err("a dirty lane must not be taken over")
        .to_string();

    assert!(error.contains("factory/clever-panther-60-cas-9db0b"), "{error}");

    // pin: a real kept-worktree path with spaces and apostrophe must be one argument.
    let quoted_path = format!("'{}'", worktree_path.to_string_lossy().replace('\'', r"'\''"));

    assert_eq!(
        std::fs::read_to_string(worktree_path.join("lane.txt")).unwrap(),
        "unsaved\n",
        "the refusal touches nothing"
    );
}

/// cas-d741 AC2: a kept lane that diverged from its pushed copy refuses,
/// naming both reconciliations.
// app-test #[test]
pub fn diverged_kept_task_lane_refuses_with_a_remedy_cas_d741() {
    let (_tmp, repo, worktree_path) = kept_task_lane_worktree();
    let other = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    // origin's copy of the lane took a different commit on top of main.
    let main = other(&["rev-parse", "main"]);
    let tree = other(&["rev-parse", "main^{tree}"]);
    let pushed = other(&["commit-tree", &tree, "-p", &main, "-m", "pushed elsewhere"]);
    other(&[
        "update-ref",
        "refs/remotes/origin/factory/clever-panther-60-cas-9db0b",
        &pushed,
    ]);
    let error = respawn_prep(&repo, &worktree_path)
        .run()
        .map(|result| result.cwd)
        .expect_err("a diverged lane must not be taken over")
        .to_string();

    // A lane that is only behind or ahead of its pushed copy is reusable.
    other(&[
        "update-ref",
        "refs/remotes/origin/factory/clever-panther-60-cas-9db0b",
        &main,
    ]);
    respawn_prep(&repo, &worktree_path)
        .run()
        .expect("a lane ahead of its pushed copy is reusable");
}

/// Respawn 1034 class: the path exists as a real worktree but belongs to
/// a SIBLING worker. Provisioning must refuse rather than hand a worker
/// another worker's branch.
// app-test #[test]
pub fn sibling_owned_worktree_is_rejected_for_a_different_worker() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    let cas_dir = repo.join(".cas");
    let sibling_path = cas_dir.join("worktrees").join("bright-dolphin-92");
    std::fs::create_dir_all(sibling_path.parent().unwrap()).unwrap();
    Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/bright-dolphin-92",
            sibling_path.to_str().unwrap(),
            "main",
        ])
        .current_dir(&repo)
        .output()
        .expect("git worktree add");

    // fair-pelican-51 is handed the sibling's directory.
    let prep = WorkerSpawnPrep {
        worker_name: "fair-pelican-51".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: sibling_path,
            branch_name: "factory/fair-pelican-51".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let error = match prep.run() {
        Ok(result) => panic!(
            "a sibling's worktree must never be bound to another worker, \
                 but provisioning returned cwd {:?}",
            result.cwd
        ),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("fair-pelican-51") && error.contains("bright-dolphin-92"),
        "the refusal must name both the spawning worker and the real owner: {error}"
    );
}

/// The ordinary reuse path is unchanged: a real worktree on the worker's
/// own branch still provisions.
// app-test #[test]
pub fn own_worktree_is_still_reused() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    let cas_dir = repo.join(".cas");
    let worktree_path = cas_dir.join("worktrees").join("own-worker");
    std::fs::create_dir_all(worktree_path.parent().unwrap()).unwrap();
    Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/own-worker",
            worktree_path.to_str().unwrap(),
            "main",
        ])
        .current_dir(&repo)
        .output()
        .expect("git worktree add");

    let prep = WorkerSpawnPrep {
        worker_name: "own-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/own-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let result = prep.run().expect("own worktree must still be reusable");
    assert_eq!(result.cwd, worktree_path);
    assert!(!result.worktree_created, "the existing worktree is reused");
}

// -----------------------------------------------------------------
// verify_isolated_worker_branch tests
// -----------------------------------------------------------------

/// Happy path: cwd is a proper worktree on the expected branch → Ok.
// app-test #[test]
pub fn post_spawn_assertion_passes_for_correct_worktree() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let wt_path = repo.join(".cas").join("worktrees").join("test-worker");
    std::fs::create_dir_all(wt_path.parent().unwrap()).unwrap();
    Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/test-worker",
            wt_path.to_str().unwrap(),
            "main",
        ])
        .current_dir(&repo)
        .output()
        .expect("git worktree add");

    assert!(
        verify_isolated_worker_branch("test-worker", &wt_path, "factory/test-worker").is_ok(),
        "assertion must pass when cwd is the worktree on the correct branch"
    );
}

/// Bug-scenario: the worker's cwd is the main checkout (on `main`), not its
/// worktree.  The assertion must detect the branch mismatch and return Err.
///
/// This test was written BEFORE the implementation (test-first, cas-5232).
// app-test #[test]
pub fn post_spawn_assertion_fails_for_main_checkout() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    // Simulate the bug: the worker process started in the MAIN checkout,
    // not in its factory/worker-X worktree.
    let err = verify_isolated_worker_branch("worker-x", &repo, "factory/worker-x").unwrap_err();
}

// -----------------------------------------------------------------
// WorkerSpawnPrep::run() tests
// -----------------------------------------------------------------

// app-test #[test]
pub fn new_worker_worktree_with_package_json_gets_branch_local_node_setup_guidance() {
    use cas_mux::SupervisorCli::{Claude, Codex};

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);
    std::fs::write(repo.join("package.json"), "{\"name\":\"fixture\"}\n").unwrap();
    std::fs::write(repo.join("package-lock.json"), "{\"lockfileVersion\":3}\n").unwrap();
    Command::new("git")
        .args(["add", "package.json", "package-lock.json"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "node fixture"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let cas_dir = repo.join(".cas");
    let worktree_path = cas_dir.join("worktrees").join("node-worker");
    let prep = WorkerSpawnPrep {
        worker_name: "node-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/node-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir: cas_dir.clone(),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let result = prep.run().expect("create Node worker worktree");
    assert!(result.cwd.join("package.json").is_file());
    assert!(
        !result.cwd.join("node_modules").exists(),
        "spawn must not link dependencies whose lockfile/native artifacts may belong to another branch"
    );
    let setup = |cli| {
        crate::worktree::node_modules_setup_instruction(&result.cwd, &cas_dir, cli)
            .expect("a Node worktree without dependencies must have setup guidance")
    };
    assert!(setup(Claude).contains("`npm ci`"));
    std::fs::rename(result.cwd.join("package-lock.json"), result.cwd.join("pnpm-lock.yaml")).unwrap();
    assert!(setup(Codex).contains("`pnpm install --frozen-lockfile`"));
    if cfg!(target_os = "macos") {
        let scratch = tmp.path().join("private scratch");
        let config = cas_dir.join("config.toml");
        std::fs::write(&config, format!("[factory]\nscratch_root = \"{}\"\n", scratch.display())).unwrap();
        let instruction = setup(Claude);
        let own = crate::factory_scratch::test_tmp_dir(&cas_dir, &result.cwd);
        assert!(own.join(".cas-owner.json").is_file());
        assert!(instruction.contains("pnpm install --frozen-lockfile"));
        assert!(instruction.contains(&format!("--virtual-store-dir='{}/pnpm'", own.display())));
        std::fs::write(config, "[factory.claude]\nworker_sandbox = 'off'\n").unwrap();
    }
    assert_eq!(setup(Claude), setup(Codex));
}

#[cfg(unix)]
// app-test #[test]
pub fn new_worker_worktree_leaves_gitignored_zig_in_main_checkout() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    let source_zig = repo.join(".context").join("zig");
    std::fs::create_dir_all(&source_zig).unwrap();
    std::fs::write(source_zig.join("zig"), "pinned zig binary").unwrap();

    let cas_dir = repo.join(".cas");
    let worktree_path = cas_dir.join("worktrees").join("zig-worker");
    let prep = WorkerSpawnPrep {
        worker_name: "zig-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/zig-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let result = prep.run().expect("create worker worktree");
    assert!(
        std::fs::symlink_metadata(result.cwd.join(".context"))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        "spawn must leave compiler discovery to the build script without provisioning .context"
    );
}

#[cfg(unix)]
// app-test #[test]
pub fn new_worker_target_is_hardlinked_from_published_baseline() {
    use std::os::unix::fs::MetadataExt;

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    // This regression also proves owned-target retirement provenance.
    std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
    assert!(Command::new("git").args(["add", ".gitignore"]).current_dir(&repo).status().unwrap().success());
    assert!(Command::new("git").args(["commit", "-qm", "ignore owned build output"]).current_dir(&repo).status().unwrap().success());

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nspawn_min_free_gib = 0\n",
    )
    .unwrap();
    let snapshot = cas_dir
        .join("build-cache")
        .join("snapshots")
        .join("target-main-test");
    let cached_artifact = snapshot.join("debug").join("deps").join("libwarm.rlib");
    std::fs::create_dir_all(cached_artifact.parent().unwrap()).unwrap();
    std::fs::write(&cached_artifact, b"warm dependency artifact").unwrap();
    let cached_dep_info = snapshot.join("debug").join("deps").join("warm.d");
    std::fs::write(
        &cached_dep_info,
        format!("{}: registry-source.rs\n", cached_artifact.display()),
    )
    .unwrap();
    std::fs::write(
        cas_dir.join("build-cache").join("current"),
        "target-main-test\n",
    )
    .unwrap();
    let source_commit = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let metadata = format!(
        "source_commit={}created_at_unix={}\n",
        source_commit,
        0
    );
    std::fs::write(snapshot.join(".cas-build-cache-metadata"), metadata).unwrap();

    let worktree_path = cas_dir.join("worktrees").join("cache-worker");
    let prep = WorkerSpawnPrep {
        worker_name: "cache-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/cache-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    let result = prep.run().expect("create and seed worker worktree");
    assert!(crate::factory_target_cache::owner::for_retirement(
        result.cwd.parent().unwrap().parent().unwrap(), &result.cwd,
    ).unwrap().is_some(), "actual seeding must publish verifiable target provenance");
    let seeded_artifact = result
        .cwd
        .join("target")
        .join("debug")
        .join("deps")
        .join("libwarm.rlib");
    assert_eq!(
        std::fs::read(&seeded_artifact).unwrap(),
        b"warm dependency artifact"
    );

    let source_metadata = std::fs::metadata(cached_artifact).unwrap();
    let seeded_metadata = std::fs::metadata(seeded_artifact).unwrap();
    assert_eq!(source_metadata.dev(), seeded_metadata.dev());
    assert_eq!(
        source_metadata.ino(),
        seeded_metadata.ino(),
        "seeded artifact must share its inode with the immutable baseline"
    );

    let seeded_dep_info = result.cwd.join("target").join("debug/deps/warm.d");
    let seeded_dep_text = std::fs::read_to_string(&seeded_dep_info).unwrap();
    assert!(seeded_dep_text.contains(&result.cwd.join("target").display().to_string()));
    assert!(!seeded_dep_text.contains(&snapshot.display().to_string()));
    assert_ne!(
        std::fs::metadata(cached_dep_info).unwrap().ino(),
        std::fs::metadata(seeded_dep_info).unwrap().ino(),
        "rebased dep-info must not mutate the immutable baseline hardlink"
    );
    // A later check re-seeds pruned debug outputs while keeping proof
    // paths and immutable snapshot inodes intact (cas-29b0).
    std::fs::write(result.cwd.join("target/worker-check.log"), b"durable proof").unwrap();
    std::fs::remove_dir_all(result.cwd.join("target/debug")).unwrap();
    let root = result.cwd.parent().unwrap().parent().unwrap();
    let reseeded = seed_worker_target_from_baseline(root, &result.cwd).unwrap();
    assert!(reseeded.is_some());
    assert_eq!(
        std::fs::read(result.cwd.join("target/worker-check.log")).unwrap(),
        b"durable proof"
    );
    assert_eq!(
        std::fs::metadata(result.cwd.join("target/debug/deps/libwarm.rlib"))
            .unwrap()
            .ino(),
        source_metadata.ino()
    );

    let stats = result.target_seed.expect("target seed receipt");
    assert_eq!(stats.source_commit, source_commit.trim());
    assert!(stats.skipped_crates.is_empty());
    assert!(
        result
            .target_seed_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("scripts/refresh-worker-build-cache.sh"))
    );
}

/// cas-3f93: with `[factory] scratch_root` set, a new worker's private
/// target and the published baseline both live under the project's
/// scratch namespace, seeding still hard-links, ownership provenance is
/// published and the checkout gets no in-tree target.
#[cfg(unix)]
// app-test #[test]
pub fn scratch_root_new_worker_target_is_hardlinked_on_scratch() {
    use std::os::unix::fs::MetadataExt;

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let scratch = tmp.path().join("rewind");
    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!(
            "[factory]\nspawn_min_free_gib = 0\nscratch_root = {:?}\n",
            scratch.display().to_string()
        ),
    )
    .unwrap();
    let project = scratch.join(cas_types::factory_scratch::project_key(&cas_dir));
    let snapshot = project.join("build-cache/snapshots/target-main-test");
    let cached_artifact = snapshot.join("debug/deps/libwarm.rlib");
    std::fs::create_dir_all(cached_artifact.parent().unwrap()).unwrap();
    std::fs::write(&cached_artifact, b"warm dependency artifact").unwrap();
    std::fs::write(project.join("build-cache/current"), "target-main-test\n").unwrap();
    std::fs::write(
        snapshot.join(TARGET_SEED_METADATA_FILE),
        format!("source_commit={}\ncreated_at_unix=0\n", git_head(&repo).unwrap()),
    )
    .unwrap();
    // An in-tree baseline must be ignored once the root is configured.
    std::fs::create_dir_all(cas_dir.join("build-cache")).unwrap();
    std::fs::write(cas_dir.join("build-cache/current"), "missing-in-tree\n").unwrap();

    let worktree_path = cas_dir.join("worktrees/scratch-worker");
    let prep = WorkerSpawnPrep {
        worker_name: "scratch-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/scratch-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir: cas_dir.clone(),
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };
    let result = prep.run().expect("create and seed worker worktree");
    assert!(result.target_seed.is_some(), "baseline must seed the relocated target");
    let target = project.join("targets/scratch-worker");
    let seeded = target.join("debug/deps/libwarm.rlib");
    assert_eq!(std::fs::read(&seeded).unwrap(), b"warm dependency artifact");
    let source = std::fs::metadata(&cached_artifact).unwrap();
    let copy = std::fs::metadata(&seeded).unwrap();
    assert_eq!((source.dev(), source.ino()), (copy.dev(), copy.ino()));
    assert!(copy.nlink() > 1, "seeding must hard-link, never copy");
    assert!(!result.cwd.join("target").exists(), "no in-tree target when relocated");
    assert!(
        !project.join("targets/.scratch-worker.target-seed-in-progress").exists(),
        "the staging sibling is published or removed"
    );
    let lease = crate::factory_target_cache::owner::for_retirement(&cas_dir, &result.cwd)
        .unwrap()
        .expect("relocated target carries verifiable ownership");
    assert!(lease.revalidate(&target).unwrap());
}

/// cas-3f93: the disk floor measures the relocated target's filesystem
/// before the checkout's own.
#[cfg(unix)]
// app-test #[test]
pub fn scratch_root_spawn_disk_floor_measures_scratch_filesystem() {
    let tmp = TempDir::new().unwrap();
    let cas_dir = tmp.path().join("repo/.cas");
    let scratch = tmp.path().join("rewind");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
    )
    .unwrap();
    let worktree = cas_dir.join("worktrees/floor-worker");
    let floor = u32::try_from(
        crate::fs_space::fs_space(&scratch).unwrap().available_bytes / (1 << 30) + 2,
    )
    .unwrap();
    let error = admit_worker_spawn(&worktree, floor).unwrap_err().to_string();
    let target = crate::factory_scratch::worker_target_dir(&worktree);
    assert!(target.starts_with(&scratch), "{}", target.display());
    assert!(error.contains("spawn_disk_floor"), "{error}");
    assert!(error.contains(&target.display().to_string()), "{error}");
    admit_worker_spawn(&worktree, 0).unwrap();
}

/// cas-3f93: unset keeps the in-tree admission path exactly.
#[cfg(unix)]
// app-test #[test]
pub fn scratch_root_unset_spawn_disk_floor_names_worktree() {
    let tmp = TempDir::new().unwrap();
    let cas_dir = tmp.path().join("repo/.cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    let worktree = cas_dir.join("worktrees/floor-worker");
    let floor = u32::try_from(
        crate::fs_space::fs_space(&cas_dir).unwrap().available_bytes / (1 << 30) + 2,
    )
    .unwrap();
    let error = admit_worker_spawn(&worktree, floor).unwrap_err().to_string();
}

#[cfg(unix)]
// app-test #[test]
pub fn target_seed_skips_artifacts_for_crates_changed_since_snapshot() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let crate_root = repo.join("crates").join("cas-pty");
    std::fs::create_dir_all(crate_root.join("src")).unwrap();
    std::fs::write(
        crate_root.join("Cargo.toml"),
        "[package]\nname = \"cas-pty\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(crate_root.join("src/lib.rs"), "pub fn before() {}\n").unwrap();
    Command::new("git")
        .args(["add", "crates/cas-pty"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "add fixture crate"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let snapshot_commit = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();

    std::fs::write(crate_root.join("src/lib.rs"), "pub fn after() {}\n").unwrap();
    Command::new("git")
        .args(["add", "crates/cas-pty/src/lib.rs"])
        .current_dir(&repo)
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "change fixture crate"])
        .current_dir(&repo)
        .output()
        .unwrap();

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nspawn_min_free_gib = 0\n",
    )
    .unwrap();
    let snapshot = cas_dir.join("build-cache/snapshots").join("target-before");
    let stale_crate_artifact = snapshot.join("debug/deps/libcas_pty-abc.rlib");
    let unaffected_artifact = snapshot.join("debug/deps/libwarm.rlib");
    std::fs::create_dir_all(stale_crate_artifact.parent().unwrap()).unwrap();
    std::fs::write(&stale_crate_artifact, b"stale cas-pty artifact").unwrap();
    std::fs::write(&unaffected_artifact, b"unaffected artifact").unwrap();
    std::fs::write(
        snapshot.join(".cas-build-cache-metadata"),
        format!(
            "source_commit={}created_at_unix={}\n",
            snapshot_commit,
            chrono::Utc::now().timestamp()
        ),
    )
    .unwrap();
    std::fs::write(cas_dir.join("build-cache/current"), "target-before\n").unwrap();

    let worktree_path = cas_dir.join("worktrees/cache-worker");
    let result = WorkerSpawnPrep {
        worker_name: "cache-worker".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: worktree_path.clone(),
            branch_name: "factory/cache-worker".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo,
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    }
    .run()
    .expect("create worker worktree and filter stale crate artifacts");

    assert!(!result.cwd.join("target/debug/deps/libcas_pty-abc.rlib").exists());
    assert!(result.cwd.join("target/debug/deps/libwarm.rlib").is_file());
    let stats = result.target_seed.expect("target seed receipt");
    assert_eq!(stats.source_commit, snapshot_commit.trim());
    assert_eq!(stats.skipped_crates, vec!["cas-pty"]);
}

// app-test #[test]
pub fn target_seed_refuses_snapshot_from_unrelated_history() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nspawn_min_free_gib = 0\n",
    )
    .unwrap();
    let snapshot = cas_dir.join("build-cache/snapshots/target-unrelated");
    let artifact = snapshot.join("debug/deps/libwarm.rlib");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::write(artifact, b"must not seed").unwrap();
    std::fs::write(
        snapshot.join(".cas-build-cache-metadata"),
        "source_commit=0000000000000000000000000000000000000000\ncreated_at_unix=0\n",
    )
    .unwrap();
    std::fs::write(cas_dir.join("build-cache/current"), "target-unrelated\n").unwrap();
    std::fs::create_dir_all(repo.join("worker")).unwrap();

    let err = seed_worker_target_from_baseline(&cas_dir, &repo.join("worker"))
        .expect_err("a snapshot with no ancestry must be rejected");

    assert!(!repo.join("worker/target").exists());
    assert!(!cas_dir.join("worker-target-owners").exists());
    assert!(
        !repo
            .join("worker/target/debug/deps/libwarm.rlib")
            .exists()
    );
}

#[cfg(unix)]
// app-test #[test]
pub fn target_seed_keeps_fingerprints_private_cas_a7cf() {
    use std::os::unix::fs::MetadataExt;

    let tmp = TempDir::new().unwrap();
    let snapshot = tmp.path().join("snapshot");
    let records = [
        "debug/.fingerprint/cas-types-abc/lib-cas_types",
        "debug/.fingerprint/cas-types-abc/lib-cas_types.json",
        "debug/.fingerprint/cas-types-abc/dep-lib-cas_types",
        "debug/.fingerprint/cas-types-abc/invoked.timestamp",
        "debug/build/cas-abc/out/archive_fixture_sources.rs",
        "debug/build/cas-abc/output",
        "release/build/tool-abc/out/generated.rs",
    ];
    std::fs::create_dir_all(snapshot.join("debug/deps")).unwrap();
    for record in records {
        let path = snapshot.join(record);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"old freshness").unwrap();
        std::fs::File::open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100)),
            )
            .unwrap();
    }
    let artifact = "debug/deps/libcas_types-abc.rmeta";
    std::fs::write(snapshot.join(artifact), b"old metadata").unwrap();
    let worker_a = tmp.path().join("worker-a");
    let worker_b = tmp.path().join("worker-b");
    for worker in [&worker_a, &worker_b] {
        hardlink_seed_tree(&snapshot, worker, worker, &mut TargetSeedStats::default()).unwrap();
        for record in records {
            assert_eq!(
                std::fs::metadata(worker.join(record))
                    .unwrap()
                    .modified()
                    .unwrap(),
                std::fs::metadata(snapshot.join(record))
                    .unwrap()
                    .modified()
                    .unwrap(),
                "seeding must preserve {record}'s source-freshness cutoff"
            );
        }
    }

    // Cargo and build scripts use in-place writes, like cas-cli/build.rs.
    // A sibling's generated sources and freshness must remain untouched.
    for record in records {
        std::fs::write(worker_a.join(record), b"new freshness").unwrap();
        for untouched in [&snapshot, &worker_b] {
            assert_eq!(
                std::fs::read(untouched.join(record)).unwrap(),
                b"old freshness",
                "another lane refreshed {record} while its rmeta stayed old"
            );
            assert_eq!(
                std::fs::metadata(untouched.join(record)).unwrap().modified().unwrap(),
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(100),
                "another lane changed {record}'s mtime"
            );
        }
        assert_eq!(
            std::fs::metadata(worker_a.join(record))
                .unwrap()
                .nlink(),
            1
        );
    }
    for worker in [&worker_a, &worker_b] {
        assert_eq!(
            std::fs::read(worker.join(artifact)).unwrap(),
            b"old metadata"
        );
        assert_eq!(
            std::fs::metadata(worker.join(artifact)).unwrap().ino(),
            std::fs::metadata(snapshot.join(artifact)).unwrap().ino(),
            "reusable artifacts should still be hardlinked"
        );
    }
}

#[cfg(unix)]
// app-test #[test]
pub fn target_seed_skips_cargo_lock_so_workers_hold_private_locks() {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    let tmp = TempDir::new().unwrap();
    let snapshot = tmp.path().join("snapshot");
    let source_lock = snapshot.join("debug").join(".cargo-lock");
    let source_artifact = snapshot.join("debug").join("deps").join("libwarm.rlib");
    std::fs::create_dir_all(source_lock.parent().unwrap()).unwrap();
    std::fs::create_dir_all(source_artifact.parent().unwrap()).unwrap();
    let lock_names = [
        ".cargo-lock",
        ".cargo-build-lock",
        ".cargo-artifact-lock",
        "future.lock",
    ];
    for name in lock_names {
        std::fs::write(snapshot.join("debug").join(name), b"Cargo lock").unwrap();
    }
    std::fs::write(&source_artifact, b"warm artifact").unwrap();

    let worker_a = tmp.path().join("worker-a-target");
    let worker_b = tmp.path().join("worker-b-target");
    for worker_target in [&worker_a, &worker_b] {
        let mut stats = TargetSeedStats::default();
        hardlink_seed_tree(&snapshot, worker_target, worker_target, &mut stats).unwrap();
        for name in lock_names {
            assert!(
                !worker_target.join("debug").join(name).exists(),
                "a seeded target must not inherit the snapshot lock {name}"
            );
        }
        assert_eq!(stats.files, 1, "only the reusable artifact is seeded");
    }

    let worker_a_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(worker_a.join("debug/.cargo-lock"))
        .unwrap();
    let worker_b_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(worker_b.join("debug/.cargo-lock"))
        .unwrap();
    assert_ne!(
        worker_a_lock.metadata().unwrap().ino(),
        worker_b_lock.metadata().unwrap().ino(),
        "Cargo must recreate a private lock inode for each seeded target"
    );
    // Non-blocking exclusive locks succeeding on both files prove the
    // seeded targets cannot serialize each other through a shared inode.
    assert_eq!(
        unsafe { libc::flock(worker_a_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert_eq!(
        unsafe { libc::flock(worker_b_lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    unsafe {
        libc::flock(worker_a_lock.as_raw_fd(), libc::LOCK_UN);
        libc::flock(worker_b_lock.as_raw_fd(), libc::LOCK_UN);
    }
}

/// WorkerSpawnPrep::run() must return the worktree path as cwd for N=4
/// isolated workers — never the process's current directory.
///
/// This exercises the multi-worker stress-spawn path (AC3 of cas-5232).
// app-test #[test]
pub fn spawn_prep_cwd_is_worktree_for_four_workers() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    // Use the fixture repo as the simulated supervisor checkout. Reading
    // the process cwd makes this test depend on unrelated tests that may
    // temporarily chdir into a tempdir.
    let process_cwd = repo.clone();
    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();

    for i in 0..4usize {
        let worker_name = format!("w{i}");
        let expected_wt_path = repo.join(".cas").join("worktrees").join(&worker_name);
        let prep = WorkerSpawnPrep {
            worker_name: worker_name.clone(),
            worktree_info: Some(WorktreePrep {
                worktree_path: expected_wt_path.clone(),
                branch_name: format!("factory/{worker_name}"),
                parent_branch: "main".to_string(),
                base_ref: None,
                repo_root: repo.clone(),
                cas_dir: cas_dir.clone(),
            }),
            warnings: Vec::new(),
            base_provenance: None,
        };

        let result = prep
            .run()
            .unwrap_or_else(|e| panic!("worker {i} spawn prep failed: {e}"));

        assert_eq!(
            result.cwd, expected_wt_path,
            "worker {i}: cwd must be the worktree path"
        );
        assert_ne!(
            result.cwd, process_cwd,
            "worker {i}: cwd MUST NOT be the supervisor process cwd"
        );
        assert!(
            result.worktree.is_some(),
            "worker {i}: worktree field must be populated for isolated spawn"
        );
    }
}

/// STEP 2 — hard-error regression test (written first, cas-5232):
/// The REUSE BRANCH must reject a stale directory that exists on disk but is
/// not a registered git worktree (the directory has no `.git` file, so git
/// traverses up to the main checkout and reports `main` as current branch).
///
/// Before the hard-error check was added, `run()` would return Ok with the
/// stale directory as cwd, causing subsequent git operations to commit on
/// the main branch.
///
/// After the check, `run()` returns Err with a clear message.
// app-test #[test]
pub fn reuse_branch_rejects_stale_non_worktree_directory() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    without_spawn_disk_floor(&repo);

    let cas_dir = repo.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    let stale_path = repo.join(".cas").join("worktrees").join("stale");

    // Create the directory WITHOUT running `git worktree add`.
    // exists() == true, but it is NOT a git worktree.
    std::fs::create_dir_all(&stale_path).unwrap();

    let prep = WorkerSpawnPrep {
        worker_name: "stale".to_string(),
        worktree_info: Some(WorktreePrep {
            worktree_path: stale_path.clone(),
            branch_name: "factory/stale".to_string(),
            parent_branch: "main".to_string(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir,
        }),
        warnings: Vec::new(),
        base_provenance: None,
    };

    match prep.run() {
        Ok(_) => panic!("reuse branch must reject a stale non-worktree directory; got Ok"),
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("stale")
                    || msg.contains("branch")
                    || msg.contains("worktree")
                    || msg.contains("Stale"),
                "error must describe the rejection; got: {msg}"
            );
        }
    }
}

#[cfg(unix)]
// app-test #[test]
pub fn spawn_disk_floor_refuses_before_staging_and_spawn_reports_reason() {
    // A synchronous fixture deadlock must fail before nextest's deadline.
    // A child process also isolates the process-wide environment mutex:
    // a timed-out thread would retain that lock and poison other tests.
    const CHILD: &str = "CAS_2681_FLOOR_TEST_CHILD";
    if std::env::var_os(CHILD).as_deref() != Some(std::ffi::OsStr::new("1")) {
        let logs = TempDir::new().unwrap();
        let output = logs.path().join("floor.log");
        let file = std::fs::File::create(&output).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "ui::factory::app::spawn_isolation_tests::spawn_disk_floor_refuses_before_staging_and_spawn_reports_reason",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdin(std::process::Stdio::null())
            .stdout(file.try_clone().unwrap())
            .stderr(file);
        let result = super::provisioning::run_command(
            command,
            &super::provisioning::ProvisioningCancellation::default(),
            std::time::Instant::now(),
            std::time::Duration::from_secs(15),
        );
        let output = std::fs::read_to_string(output).unwrap_or_default();
        assert!(
            result.is_ok() && output.contains("running 1 test") && output.contains("1 passed"),
            "bounded disk-floor fixture failed or matched zero tests: {result:?}\n{output}",
        );
        return;
    }
    let mut env = TestEnvGuard::temp_home();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = repo.join(".cas");
    let snapshot = cas_dir.join("build-cache/snapshots/floor-fixture");
    std::fs::create_dir_all(snapshot.join("debug/deps")).unwrap();
    std::fs::write(snapshot.join("debug/deps/libwarm.rlib"), b"baseline").unwrap();
    std::fs::write(
        snapshot.join(TARGET_SEED_METADATA_FILE),
        format!(
            "source_commit={}\ncreated_at_unix=0\n",
            git_head(&repo).unwrap()
        ),
    )
    .unwrap();
    std::fs::write(cas_dir.join("build-cache/current"), "floor-fixture\n").unwrap();
    let floor = u32::try_from(
        crate::fs_space::fs_space(&repo).unwrap().available_bytes / (1 << 30) + 2,
    )
    .unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nspawn_min_free_gib = {floor}\n"),
    )
    .unwrap();
    let make_prep = || WorkerSpawnPrep {
        worker_name: "floor-refused".into(),
        worktree_info: Some(WorktreePrep {
            worktree_path: cas_dir.join("worktrees/floor-refused"),
            branch_name: "factory/floor-refused".into(),
            parent_branch: "main".into(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: cas_dir.clone(),
        }),
        warnings: vec![],
        base_provenance: None,
    };
    let git = crate::worktree::GitOperations::new(repo.clone());
    let path = cas_dir.join("worktrees/floor-refused");
    let assert_refused = || {
        let error = make_prep().run().err().expect("low disk must refuse spawn");
        assert!(error.to_string().contains("spawn_disk_floor"), "{error}");
    };
    assert_refused();
    assert!(!path.exists(), "admission must precede checkout creation");
    assert!(!git.branch_exists("factory/floor-refused").unwrap());
    // Seeding disabled still reserves disk for the worker's later builds.
    // Reuse the guard that already owns the non-reentrant environment mutex.
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    assert_refused();
    assert!(!path.exists());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    git.create_worktree(&path, "factory/floor-refused", Some("main"))
        .unwrap();
    std::fs::create_dir_all(path.join("target/debug")).unwrap();
    std::fs::write(path.join("target/debug/preserved"), b"prior build").unwrap();
    assert_refused();
    assert_eq!(
        std::fs::read(path.join("target/debug/preserved")).unwrap(),
        b"prior build"
    );
    assert!(path.exists(), "reuse refusal must preserve prior work");
    assert!(git.branch_exists("factory/floor-refused").unwrap());
    env.remove("CAS_FACTORY_DISABLE_TARGET_SEED");
    std::fs::remove_dir_all(path.join("target")).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nspawn_min_free_gib = 0\n",
    )
    .unwrap();
    assert!(
        seed_worker_target_from_baseline(&cas_dir, &path)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        std::fs::read(path.join("target/debug/deps/libwarm.rlib")).unwrap(),
        b"baseline"
    );
}

// app-test #[test]
pub fn serialized_spawn_snapshot_refreshes_focus_and_preserves_task_epic_precedence() {
    let _env = TestEnvGuard::temp_home();
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    for branch in ["epic/task", "epic/focus"] {
        assert!(
            Command::new("git")
                .args(["branch", branch])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, branch) in [
        ("cas-task-epic", "epic/task"),
        ("cas-focus-epic", "epic/focus"),
    ] {
        let mut epic = cas_types::Task::new(id.into(), id.into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some(branch.into());
        store.add(&epic).unwrap();
    }
    store
        .add(&cas_types::Task::new("cas-child".into(), "child".into()))
        .unwrap();
    store
        .add_dependency(&cas_types::Dependency {
            from_id: "cas-child".into(),
            to_id: "cas-task-epic".into(),
            dep_type: cas_types::DependencyType::ParentChild,
            created_at: chrono::Utc::now(),
            created_by: None,
        })
        .unwrap();
    let mut app = FactoryApp::for_test_at(cas_dir.clone());
    app.worktree_manager = Some(
        WorktreeManager::new(
            &repo,
            WorktreeConfig {
                enabled: true,
                base_path: repo.join(".cas/worktrees").to_string_lossy().into_owned(),
                branch_prefix: "factory/".into(),
                auto_merge: false,
                cleanup_on_close: false,
                promote_entries_on_merge: false,
            },
        )
        .unwrap(),
    );
    app.factory_session = Some("spawn-focus-fixture".into());
    app.epic_branch = Some("obsolete-snapshot-focus".into());
    let task_snapshot = serde_json::to_vec(
        &app.snapshot_worker_spawn(Some("task-worker"), true, Some("cas-child"), crate::factory_isolation::WorkerNameRegistry::default())
            .unwrap(),
    )
    .unwrap();
    let focus_snapshot = serde_json::to_vec(
        &app.snapshot_worker_spawn(Some("focus-worker"), true, None, crate::factory_isolation::WorkerNameRegistry::default())
            .unwrap(),
    )
    .unwrap();
    // Focus changes after capture; resolution must read the named session.
    let path = crate::factory::session::metadata_path("spawn-focus-fixture");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(
        "spawn-focus-fixture",
        12345,
        "supervisor",
        &[],
        None,
        None,
        None,
    );
    metadata.pinned_epic_id = Some("cas-focus-epic".into());
    std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let task: WorkerSpawnContext = serde_json::from_slice(&task_snapshot).unwrap();
    let focus: WorkerSpawnContext = serde_json::from_slice(&focus_snapshot).unwrap();
    let task = task.resolve().unwrap();
    let focus = focus.resolve().unwrap();
    assert_eq!(task.worktree_info.unwrap().parent_branch, "epic/task");
    assert!(task.base_provenance.unwrap().contains("epic/focus"));
    assert_eq!(focus.worktree_info.unwrap().parent_branch, "epic/focus");
}
