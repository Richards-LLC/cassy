//! Integration tests for the sweep module.
//!
//! Each test builds a temp git repo with `.cas/worktrees/<name>` children
//! that are real `git worktree add` products (or plain dirs for negative
//! cases), then exercises `sweep_one_repo` and asserts on the Disposition.

use std::fs;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use cas_types::{Agent, AgentRole, AgentStatus};
use tempfile::TempDir;

use crate::worktree::sweep::{Disposition, RepoSweepReport, SweepOptions, sweep_one_repo};

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} in {}: {e}", dir.display()))
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn bootstrap_repo(temp: &TempDir) -> PathBuf {
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.email", "t@t.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);
    repo
}

/// Create a factory-style worktree under `<repo>/.cas/worktrees/<name>` on a
/// new branch forked from main. Returns its path.
fn add_worktree(repo: &Path, name: &str) -> PathBuf {
    let path = repo.join(".cas").join("worktrees").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    git_ok(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &format!("factory/{name}"),
            path.to_str().unwrap(),
            "main",
        ],
    );
    // Make sure we have an identity inside the worktree for test commits.
    git_ok(&path, &["config", "user.email", "t@t.com"]);
    git_ok(&path, &["config", "user.name", "Test"]);
    git_ok(&path, &["config", "commit.gpgsign", "false"]);
    path
}

#[test]
fn sweep_clean_merged_worktree_removes_it() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let wt = add_worktree(&repo, "worker1");
    // The origin advances after the local fetch; local main stays stale.
    let origin = temp.path().join("origin");
    fs::create_dir_all(&origin).unwrap();
    git_ok(&origin, &["init", "--bare", "-q", "-b", "main"]);
    git_ok(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git_ok(&repo, &["push", "-q", "origin", "main"]);
    git_ok(&repo, &["fetch", "-q", "origin"]);
    fs::write(wt.join("merged.txt"), "merged upstream").unwrap();
    git_ok(&wt, &["add", "merged.txt"]);
    git_ok(&wt, &["commit", "-q", "-m", "merged upstream"]);
    // Push from an independent clone so this repo's origin/main is stale too.
    let publisher = temp.path().join("publisher");
    git_ok(
        temp.path(),
        &[
            "clone",
            "-q",
            repo.to_str().unwrap(),
            publisher.to_str().unwrap(),
        ],
    );
    git_ok(
        &publisher,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "origin/factory/worker1:refs/heads/main",
        ],
    );
    let merged_commit = String::from_utf8(git(&wt, &["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_string();

    let report = sweep_one_repo(&repo, SweepOptions::default());

    assert_eq!(report.worktrees.len(), 1);
    assert!(matches!(
        report.worktrees[0].disposition,
        Disposition::Removed
    ));
    assert!(!wt.exists(), "worktree dir must be gone");
    assert!(report.prune_ran, "prune must run when worktrees existed");
    assert_eq!(
        report.comparison,
        Some(("origin/main".into(), merged_commit))
    );
    // Failed fetches must preserve worktrees and name the failure, never
    // silently fall back to the stale local main.
    let retained = add_worktree(&repo, "fetch-failed");
    git_ok(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            temp.path().join("missing-origin").to_str().unwrap(),
        ],
    );
    let failed = sweep_one_repo(&repo, SweepOptions::default());
    assert!(failed.repo_error.unwrap().contains("origin fetch failed"));
    assert!(failed.worktrees.is_empty());
    assert!(retained.exists());
}

/// GH #529: pnpm's package entries are symlinks. If the primary checkout has
/// been repointed into an otherwise clean worker's virtual store, the sweep
/// must preserve the worktree rather than creating a quiet module-resolution
/// failure after successful-looking tests.
#[cfg(unix)]
#[test]
fn sweep_refuses_worktree_with_primary_node_modules_link_into_it() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    git_ok(&repo, &["add", ".gitignore"]);
    git_ok(&repo, &["commit", "-q", "-m", "ignore dependency trees"]);
    std::fs::write(repo.join("package.json"), "{}").unwrap();
    let wt = add_worktree(&repo, "pnpm-store");
    let package = wt.join("node_modules/.pnpm/pkg@1/node_modules/pkg");
    fs::create_dir_all(&package).unwrap();
    let link = repo.join("node_modules/pkg");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&package, &link).unwrap();

    let report = sweep_one_repo(&repo, SweepOptions::default());
    match &report.worktrees[0].disposition {
        Disposition::SkippedExternalSymlinks { links } => {
            assert_eq!(links.len(), 1, "links: {links:?}");
            assert_eq!(links[0].link, link);
        }
        other => panic!("expected inbound-link refusal, got {other:?}"),
    }
    assert!(wt.exists(), "worktree must survive the refusal");
    assert!(link.exists(), "primary checkout link must remain live");
}

#[test]
fn sweep_dirty_worktree_is_never_removed() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let wt = add_worktree(&repo, "worker2");
    fs::write(wt.join("dirty.txt"), "wip\n").unwrap();

    let report = sweep_one_repo(&repo, SweepOptions::default());

    assert_eq!(report.worktrees.len(), 1);
    assert!(
        matches!(
            report.worktrees[0].disposition,
            Disposition::SkippedDirty { modified_files: 1 }
        ),
        "got {:?}",
        report.worktrees[0].disposition,
    );
    assert!(wt.exists(), "dirty worktree must NOT be removed");
}

#[test]
fn sweep_unmerged_worktree_is_skipped() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let wt = add_worktree(&repo, "worker4");
    // Commit something on the worktree branch so it has unmerged commits vs main.
    fs::write(wt.join("feat.txt"), "feature\n").unwrap();
    git_ok(&wt, &["add", "."]);
    git_ok(&wt, &["commit", "-q", "-m", "feature commit"]);

    let report = sweep_one_repo(&repo, SweepOptions::default());
    match &report.worktrees[0].disposition {
        Disposition::SkippedUnmerged { unmerged_commits } => {
            assert_eq!(*unmerged_commits, 1);
        }
        other => panic!("expected SkippedUnmerged, got {other:?}"),
    }
    assert!(wt.exists(), "unmerged worktree MUST NOT be removed");
}

#[test]
fn sweep_dirty_and_unmerged_is_skipped() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let wt = add_worktree(&repo, "worker5");
    // Commit + dirty working tree.
    fs::write(wt.join("feat.txt"), "feature\n").unwrap();
    git_ok(&wt, &["add", "."]);
    git_ok(&wt, &["commit", "-q", "-m", "feature commit"]);
    fs::write(wt.join("dirty.txt"), "extra wip\n").unwrap();

    let report = sweep_one_repo(&repo, SweepOptions::default());
    match &report.worktrees[0].disposition {
        Disposition::SkippedDirtyUnmerged {
            modified_files,
            unmerged_commits,
        } => {
            assert_eq!(*modified_files, 1);
            assert_eq!(*unmerged_commits, 1);
        }
        other => panic!("expected SkippedDirtyUnmerged, got {other:?}"),
    }
    assert!(wt.exists(), "unmerged+dirty must not be removed");
}

#[test]
fn dry_run_makes_no_filesystem_changes() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let clean = add_worktree(&repo, "clean");
    let dirty = add_worktree(&repo, "dirty");
    fs::write(dirty.join("x.txt"), "wip\n").unwrap();

    let report = sweep_one_repo(&repo, SweepOptions { dry_run: true });

    assert!(clean.exists(), "dry run must not remove clean worktree");
    assert!(dirty.exists(), "dry run must not remove dirty worktree");
    assert!(!report.prune_ran, "dry run must not invoke git prune");
    let kinds: Vec<_> = report
        .worktrees
        .iter()
        .map(|w| std::mem::discriminant(&w.disposition))
        .collect();
    assert_eq!(kinds.len(), 2);
}

#[test]
fn repo_with_no_worktrees_dir_returns_empty_report() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    // Deliberately no .cas/worktrees/.
    let report = sweep_one_repo(&repo, SweepOptions::default());
    assert!(report.worktrees.is_empty());
    assert!(report.repo_error.is_none());
    assert!(!report.prune_ran, "no worktrees → no prune");
}

#[test]
fn sweep_multiple_worktrees_per_repo() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let _a = add_worktree(&repo, "a");
    let b = add_worktree(&repo, "b");
    let _c = add_worktree(&repo, "c");
    fs::write(b.join("wip.txt"), "wip\n").unwrap(); // dirty

    let report = sweep_one_repo(&repo, SweepOptions::default());
    assert_eq!(report.worktrees.len(), 3);
    assert_eq!(report.removed_count(), 2, "a + c removed");
    assert_eq!(report.skipped_count(), 1, "b skipped dirty");
    assert!(report.prune_ran);
}

#[test]
fn unknown_parent_branch_produces_error_not_silent_delete() {
    // Build a repo where `main`, `master`, `develop`, `trunk` all do NOT exist.
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "custom-default"]);
    git_ok(&repo, &["config", "user.email", "t@t.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);

    // Add a worktree on a branch forked from custom-default with a unique commit.
    let wt = repo.join(".cas/worktrees/worker");
    fs::create_dir_all(wt.parent().unwrap()).unwrap();
    git_ok(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "factory/worker",
            wt.to_str().unwrap(),
            "custom-default",
        ],
    );
    fs::write(wt.join("feature.txt"), "committed work\n").unwrap();
    git_ok(&wt, &["config", "user.email", "t@t.com"]);
    git_ok(&wt, &["config", "user.name", "Test"]);
    git_ok(&wt, &["config", "commit.gpgsign", "false"]);
    git_ok(&wt, &["add", "."]);
    git_ok(&wt, &["commit", "-q", "-m", "unpushed work"]);

    // Without a resolvable parent branch, sweep MUST refuse to classify
    // and MUST NOT remove the worktree (committed work would be lost).
    let report = sweep_one_repo(&repo, SweepOptions::default());
    assert!(report.worktrees.is_empty(), "no worktree may be classified");
    assert!(
        report
            .repo_error
            .as_deref()
            .is_some_and(|error| error.contains("comparison ref"))
    );
    assert!(
        wt.exists(),
        "worktree with committed work must NOT be removed"
    );
}

#[test]
fn symlink_worktree_path_is_refused_not_followed() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    // A side directory outside .cas/worktrees/ that stands in for a live
    // worker's checkout. A symlink inside .cas/worktrees/ will point at it.
    let external = temp.path().join("live-worker-dir");
    fs::create_dir_all(external.join(".git")).unwrap();
    fs::write(external.join("precious.txt"), "must not be touched\n").unwrap();

    let wt_root = repo.join(".cas/worktrees");
    fs::create_dir_all(&wt_root).unwrap();
    let link = wt_root.join("sneaky");
    symlink(&external, &link).unwrap();

    let report = sweep_one_repo(&repo, SweepOptions::default());
    let sneaky_rec = report.worktrees.iter().find(|r| r.worktree_path == link);
    if let Some(rec) = sneaky_rec {
        // If the sweep classified at all, it must be Error("symlink").
        match &rec.disposition {
            Disposition::Error { reason } => assert!(
                reason.contains("symlink"),
                "expected symlink-refuse reason, got {reason}"
            ),
            other => panic!("expected Error(symlink), got {other:?}"),
        }
    }
    // Regardless of classification outcome, the external "live worker"
    // directory and its files must be untouched.
    assert!(
        external.join(".git").exists() && external.join("precious.txt").exists(),
        "symlink target must not be touched by sweep"
    );
    let contents = fs::read_to_string(external.join("precious.txt")).unwrap();
    assert_eq!(contents, "must not be touched\n");
}

#[test]
fn sweep_all_known_iterates_registry_and_flags_unhealthy() {
    crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
        crate::store::known_repos::ensure_host_schema().unwrap();
        let a = bootstrap_repo_in(home, "a");
        add_worktree(&a, "w1");

        let b = home.join("b-moved");
        // b is registered but has no .cas/ → unhealthy
        use crate::store::KnownRepoStore;
        let store = crate::store::known_repos::open_host_known_repo_store().unwrap();
        store.upsert(&a).unwrap();
        store.upsert(&b).unwrap();

        let report = crate::worktree::sweep::sweep_all_known(SweepOptions::default()).unwrap();
        assert_eq!(report.repos.len(), 2);
        let unhealthy = report
            .repos
            .iter()
            .find(|r| r.repo_root.ends_with("b-moved"))
            .unwrap();
        assert!(unhealthy.repo_error.is_some());
        let healthy = report
            .repos
            .iter()
            .find(|r| r.repo_root == a.canonicalize().unwrap() || r.repo_root == a)
            .unwrap();
        assert_eq!(healthy.removed_count(), 1);
    });
}

fn bootstrap_repo_in(parent: &Path, name: &str) -> PathBuf {
    let repo = parent.join(name);
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.email", "t@t.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);
    // Mark .cas/ so list_tracked_repos reports it as healthy.
    fs::create_dir_all(repo.join(".cas")).unwrap();
    repo
}

#[test]
fn non_worktree_subdir_is_ignored() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    // Plain dir without a .git marker — must be skipped (not counted, not an error).
    let plain = repo.join(".cas/worktrees/just-a-dir");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("README"), "hi").unwrap();

    let report = sweep_one_repo(&repo, SweepOptions::default());
    assert_eq!(report.worktrees.len(), 0);
    assert!(plain.exists());
}

#[test]
fn sweep_never_touches_a_live_workers_worktree_cas_0716() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    let fresh = add_worktree(&repo, "fresh-heartbeat");
    let process_only = add_worktree(&repo, "process-only");
    let retired = add_worktree(&repo, "retired");

    let worker = |name: &str, status: AgentStatus, heartbeat_age_secs: i64| {
        let mut agent = Agent::new(format!("id-{name}"), name.to_string());
        agent.role = AgentRole::Worker;
        agent.status = status;
        agent.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(heartbeat_age_secs);
        agent
    };
    let mut harness = worker("process-only", AgentStatus::Active, 3600);
    let own_pid = std::process::id();
    harness.pid = Some(own_pid);
    harness.metadata.insert(
        cas_runtime::server_signals::PID_STARTTIME_KEY.to_string(),
        cas_runtime::server_signals::read_pid_starttime(own_pid)
            .expect("own start time is readable")
            .to_string(),
    );
    let agents = crate::store::open_agent_store(&repo.join(".cas")).unwrap();
    agents
        .register(&worker("fresh-heartbeat", AgentStatus::Active, 1))
        .unwrap();
    agents.register(&harness).unwrap();
    agents
        .register(&worker("retired", AgentStatus::Shutdown, 3600))
        .unwrap();

    let disposition = |report: &RepoSweepReport, name: &str| {
        report
            .worktrees
            .iter()
            .find(|w| w.worktree_path.ends_with(name))
            .unwrap_or_else(|| panic!("no record for {name}"))
            .disposition
            .clone()
    };

    let preview = sweep_one_repo(&repo, SweepOptions { dry_run: true });
    assert!(matches!(
        disposition(&preview, "fresh-heartbeat"),
        Disposition::SkippedLive { .. }
    ));
    assert!(matches!(
        disposition(&preview, "process-only"),
        Disposition::SkippedLive { .. }
    ));
    assert!(matches!(
        disposition(&preview, "retired"),
        Disposition::WouldRemove
    ));

    fs::write(fresh.join("wip.txt"), "uncommitted\n").unwrap();
    let wet = sweep_one_repo(&repo, SweepOptions::default());
    assert!(matches!(
        disposition(&wet, "fresh-heartbeat"),
        Disposition::SkippedLive { .. }
    ));
    assert!(fresh.join("wip.txt").exists() && process_only.exists());
    assert!(
        !retired.exists(),
        "the retired worker's checkout is reclaimed"
    );
}

#[test]
fn sweep_one_repo_refuses_foreign_checkout_and_allows_own_stale_fallback() {
    let temp = TempDir::new().unwrap();
    let repo_a = bootstrap_repo_in(temp.path(), "repo-a");
    let repo_b = bootstrap_repo_in(temp.path(), "repo-b");

    // Place a linked worktree owned by Repo A inside Repo B's worktree root.
    let foreign_a = repo_b.join(".cas/worktrees/foreign-a");
    fs::create_dir_all(foreign_a.parent().unwrap()).unwrap();
    git_ok(
        &repo_a,
        &[
            "worktree",
            "add",
            "-b",
            "factory/foreign-a",
            foreign_a.to_str().unwrap(),
            "main",
        ],
    );

    let preview = sweep_one_repo(&repo_b, SweepOptions { dry_run: true });
    assert!(matches!(
        preview.worktrees[0].disposition,
        Disposition::Error { .. }
    ));
    let wet = sweep_one_repo(&repo_b, SweepOptions::default());
    assert!(matches!(
        wet.worktrees[0].disposition,
        Disposition::Error { .. }
    ));
    assert!(
        foreign_a.exists(),
        "foreign checkout must survive sweep_one_repo"
    );

    // Direct removal also refuses a pruned/stale foreign checkout, while
    // still permitting fallback cleanup for the owning repo's own stale entry.
    let stale_a_admin = repo_a.join(".git/worktrees/foreign-a");
    if stale_a_admin.exists() {
        fs::remove_dir_all(&stale_a_admin).unwrap();
    }
    assert!(crate::worktree::sweep::remove_worktree_dir(&repo_b, &foreign_a).is_err());
    assert!(foreign_a.exists());

    let stale_b = add_worktree(&repo_b, "stale-b");
    fs::remove_dir_all(repo_b.join(".git/worktrees/stale-b")).unwrap();
    crate::worktree::sweep::remove_worktree_dir(&repo_b, &stale_b).unwrap();
    assert!(
        !stale_b.exists(),
        "owning repo may still clean its own pruned linked worktree"
    );
}

#[test]
fn sweep_honors_git_locks_and_existing_registrations_while_reclaiming_eligible_sibling() {
    let temp = TempDir::new().unwrap();
    let repo = bootstrap_repo(&temp);
    fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
    git_ok(&repo, &["add", ".gitignore"]);
    git_ok(&repo, &["commit", "-q", "-m", "ignore local sentinels"]);

    let locked_with_note = add_worktree(&repo, "locked-note");
    let locked_plain = add_worktree(&repo, "locked-plain");
    let eligible = add_worktree(&repo, "eligible-sibling");

    let note_sentinel = locked_with_note.join("sentinel.local");
    let plain_sentinel = locked_plain.join("sentinel.local");
    let note_bytes = b"sentinel:note:1\n";
    let plain_bytes = b"sentinel:plain:2\n";
    fs::write(&note_sentinel, note_bytes).unwrap();
    fs::write(&plain_sentinel, plain_bytes).unwrap();

    let lock_note = "hold:1";
    git_ok(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            lock_note,
            locked_with_note.to_str().unwrap(),
        ],
    );
    git_ok(&repo, &["worktree", "lock", locked_plain.to_str().unwrap()]);

    let disposition_of = |report: &RepoSweepReport, path: &Path| {
        report
            .worktrees
            .iter()
            .find(|w| w.worktree_path == path)
            .unwrap_or_else(|| panic!("missing record for {}", path.display()))
            .disposition
            .clone()
    };

    // Dry-run must agree with Git: locked worktrees are SkippedLocked (never
    // WouldRemove), while the unlocked clean merged sibling is WouldRemove.
    let preview = sweep_one_repo(&repo, SweepOptions { dry_run: true });
    assert!(
        matches!(
            disposition_of(&preview, &locked_with_note),
            Disposition::SkippedLocked {
                reason: Some(ref r)
            } if r == lock_note
        ),
        "locked-note dry-run: {:?}",
        disposition_of(&preview, &locked_with_note)
    );
    assert!(
        matches!(
            disposition_of(&preview, &locked_plain),
            Disposition::SkippedLocked { reason: None }
        ),
        "locked-plain dry-run: {:?}",
        disposition_of(&preview, &locked_plain)
    );
    assert!(matches!(
        disposition_of(&preview, &eligible),
        Disposition::WouldRemove
    ));
    assert!(locked_with_note.exists() && locked_plain.exists() && eligible.exists());

    // Wet-run preserves both locked worktrees and their ignored sentinels while
    // reclaiming the unlocked eligible sibling.
    let wet = sweep_one_repo(&repo, SweepOptions::default());
    assert_eq!(wet.removed_count(), 1);
    assert_eq!(wet.skipped_count(), 2);
    assert!(matches!(
        disposition_of(&wet, &locked_with_note),
        Disposition::SkippedLocked {
            reason: Some(ref r)
        } if r == lock_note
    ));
    assert!(matches!(
        disposition_of(&wet, &locked_plain),
        Disposition::SkippedLocked { reason: None }
    ));
    assert!(matches!(
        disposition_of(&wet, &eligible),
        Disposition::Removed
    ));
    assert!(!eligible.exists(), "unlocked eligible sibling must be reclaimed");
    assert!(locked_with_note.exists(), "locked-note checkout must survive");
    assert!(locked_plain.exists(), "locked-plain checkout must survive");
    assert_eq!(fs::read(&note_sentinel).unwrap(), note_bytes);
    assert_eq!(fs::read(&plain_sentinel).unwrap(), plain_bytes);

    // Direct removal negative controls (simulating a lock race right before
    // removal): Git refuses single --force on locked worktrees, and the shared
    // removal helper must NOT fall back to fs::remove_dir_all.
    assert!(
        crate::worktree::sweep::remove_worktree_dir(&repo, &locked_with_note).is_err(),
        "direct removal must honor Git lock refusal"
    );
    assert!(
        crate::worktree::sweep::remove_worktree_dir(&repo, &locked_plain).is_err(),
        "direct removal must honor Git lock refusal without reason"
    );
    assert!(locked_with_note.exists() && locked_plain.exists());
    assert_eq!(fs::read(&note_sentinel).unwrap(), note_bytes);
    assert_eq!(fs::read(&plain_sentinel).unwrap(), plain_bytes);

    // Non-stale existing admin directory whose Git metadata is damaged must
    // also refuse recursive fallback (only positively missing NotFound admin
    // metadata may fall back).
    let damaged = add_worktree(&repo, "damaged-admin");
    let damaged_sentinel = damaged.join("sentinel.local");
    let damaged_bytes = b"sentinel:damaged:3\n";
    fs::write(&damaged_sentinel, damaged_bytes).unwrap();
    let damaged_admin = repo.join(".git/worktrees/damaged-admin");
    fs::remove_file(damaged_admin.join("commondir")).unwrap();
    fs::remove_file(damaged_admin.join("HEAD")).unwrap();
    assert!(
        crate::worktree::sweep::remove_worktree_dir(&repo, &damaged).is_err(),
        "existing damaged admin directory must refuse recursive fallback"
    );
    assert!(damaged.exists());
    assert_eq!(fs::read(&damaged_sentinel).unwrap(), damaged_bytes);
}
