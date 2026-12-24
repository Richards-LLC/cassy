//! cas-0a6f (GH #103): sync_all_workers used to rebase every worker
//! worktree unconditionally — stashing live WIP without consent, stranding
//! it silently when the pop failed, and leaving worktrees mid-rebase.

use super::*;
use crate::bounded_process::Command;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@test.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@test.com")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} failed to run: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(repo: &std::path::Path, file: &str, contents: &str) {
    std::fs::write(repo.join(file), contents).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", &format!("add {file}")]);
}

/// Repo with `main` carrying one commit ahead of the worker branch, so a
/// rebase onto `main` actually does work.
fn repo_with_upstream_commit() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().to_path_buf();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@test.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    commit(&repo, "base.txt", "base");
    git(&repo, &["checkout", "-q", "-b", "factory/worker"]);
    git(&repo, &["checkout", "-q", "main"]);
    commit(&repo, "upstream.txt", "upstream work");
    git(&repo, &["checkout", "-q", "factory/worker"]);
    (temp, repo)
}

// ---- gate decisions (pure) --------------------------------------------

#[test]
fn dirty_worktree_is_skipped_without_force() {
    let gate = sync_gate_for_worker("w1", 3, false, None, false);
    let SyncGate::Refuse(reason) = gate else {
        panic!("a dirty worktree must not be rebased without consent");
    };
}

#[test]
fn dirty_worktree_proceeds_with_force() {
    assert_eq!(
        sync_gate_for_worker("w1", 3, false, None, true),
        SyncGate::Proceed
    );
}

#[test]
fn worker_mid_task_is_skipped_without_force_and_named() {
    let SyncGate::Refuse(reason) =
        sync_gate_for_worker("w1", 0, false, Some("cas-1234"), false)
    else {
        panic!("rebasing under a working agent needs consent");
    };
    assert!(
        reason.contains("cas-1234"),
        "reason must name the task holding the worktree: {reason}"
    );
    assert_eq!(
        sync_gate_for_worker("w1", 0, false, Some("cas-1234"), true),
        SyncGate::Proceed,
        "force is the documented override"
    );
}

#[test]
fn mid_rebase_worktree_is_refused_even_with_force() {
    for force in [false, true] {
        let SyncGate::Refuse(reason) =
            sync_gate_for_worker("w1", 0, true, Some("cas-1234"), force)
        else {
            panic!("sync must never rebase on top of an unfinished rebase (force={force})");
        };
    }
}

#[test]
fn clean_idle_worktree_proceeds() {
    assert_eq!(
        sync_gate_for_worker("w1", 0, false, None, false),
        SyncGate::Proceed
    );
}

// ---- branch affinity (cas-5884, pure) ---------------------------------

#[test]
fn standalone_worker_is_skipped_by_an_epic_wide_sweep() {
    let default_branch = "main";
    let SyncGate::Refuse(reason) = sync_affinity_gate(
        "jolly-salmon-55",
        Some("cas-0c0a"),
        &BranchAffinity::Trunk,
        "epic/cas-2627",
        default_branch,
        false,
    ) else {
        panic!("a trunk-targeted standalone worker must not be rebased onto an epic branch");
    };
    assert!(reason.contains("cas-0c0a") && reason.contains(default_branch) && reason.contains("epic/cas-2627"), "{reason}");
}

#[test]
fn epic_lane_worker_still_syncs_to_its_own_epic_branch() {
    assert_eq!(
        sync_affinity_gate(
            "w1",
            Some("cas-1234"),
            &BranchAffinity::Branch("epic/cas-2627".into()),
            "epic/cas-2627",
            "main",
            false,
        ),
        SyncGate::Proceed
    );
}

#[test]
fn worker_affinity_unifies_live_epic_lane_pins_and_tracking_epics_cas_0d51() {
    let temp = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    let target = |branch: &str| cas_types::WorkTarget {
        repo_selector: "project:active-project".into(),
        target_branch: branch.into(),
    };

    let mut lane_epic = cas_types::Task::new("cas-0d51-lane-epic".into(), "lane epic".into());
    lane_epic.task_type = cas_types::TaskType::Epic;
    lane_epic.branch = Some("epic/live-lane".into());
    lane_epic.deliverables.work_target = Some(target("main"));
    store.add(&lane_epic).unwrap();

    let mut tracking_epic =
        cas_types::Task::new("cas-0d51-tracking-epic".into(), "tracking epic".into());
    tracking_epic.task_type = cas_types::TaskType::Epic;
    tracking_epic
        .labels
        .push(cas_types::TRACKING_ONLY_EPIC_LABEL.into());
    tracking_epic.deliverables.work_target = Some(target("main"));
    store.add(&tracking_epic).unwrap();

    for (id, parent, work_target, pinned, expected_branch, refused_sync_target) in [
        // Unpinned child under lane epic follows the live epic branch (HUNT B1/S6).
        ("cas-0d51-unpinned", "cas-0d51-lane-epic", Some("main"), false, "epic/live-lane", "main"),
        // Pinned child (e.g. preserved by dep_add or explicit retarget) keeps main.
        ("cas-0d51-pinned", "cas-0d51-lane-epic", Some("main"), true, "main", "epic/live-lane"),
        // Child of a branchless tracking-only epic resolves to main.
        ("cas-0d51-tracking", "cas-0d51-tracking-epic", None, false, "main", "epic/live-lane"),
    ] {
        let mut child = cas_types::Task::new(id.into(), "worker task".into());
        child.assignee = Some("worker".into());
        child.deliverables.work_target = work_target.map(target);
        child.deliverables.work_target_pinned = pinned;
        store.add(&child).unwrap();
        store
            .add_dependency(&cas_types::Dependency {
                from_id: child.id.clone(),
                to_id: parent.into(),
                dep_type: cas_types::DependencyType::ParentChild,
                created_at: chrono::Utc::now(),
                created_by: None,
            })
            .unwrap();

        let affinity = task_branch_affinity(store.as_ref(), &child);
        assert_eq!(
            affinity,
            BranchAffinity::Branch(expected_branch.into()),
            "{id}: expected {expected_branch}"
        );
        assert_eq!(
            sync_affinity_gate("worker", Some(id), &affinity, expected_branch, "main", false),
            SyncGate::Proceed,
            "{id}: sync to own affinity {expected_branch} must proceed"
        );
        assert!(
            matches!(
                sync_affinity_gate("worker", Some(id), &affinity, refused_sync_target, "main", false),
                SyncGate::Refuse(_)
            ),
            "{id}: G-149 must refuse cross-lane sync onto {refused_sync_target}"
        );
    }
}

#[test]
fn worker_on_a_different_epic_is_skipped() {
    let SyncGate::Refuse(reason) = sync_affinity_gate(
        "w1",
        Some("cas-1234"),
        &BranchAffinity::Branch("epic/cas-9999".into()),
        "epic/cas-2627",
        "main",
        false,
    ) else {
        panic!("a worker on another epic's lane must not be rebased onto this epic");
    };
    assert!(reason.contains("epic/cas-9999"), "{reason}");
}

#[test]
fn standalone_worker_syncs_when_the_target_is_trunk() {
    for target in ["main", "origin/main", "refs/heads/main"] {
        assert_eq!(
            sync_affinity_gate(
                "w1",
                Some("cas-0c0a"),
                &BranchAffinity::Trunk,
                target,
                "main",
                false
            ),
            SyncGate::Proceed,
            "trunk sweep must still reach standalone workers (target={target})"
        );
    }
}

#[test]
fn worker_without_a_task_has_no_affinity_constraint() {
    assert_eq!(
        sync_affinity_gate(
            "w1",
            None,
            &BranchAffinity::Unknown,
            "epic/cas-2627",
            "main",
            false
        ),
        SyncGate::Proceed
    );
}

#[test]
fn explicit_worker_names_targeting_overrides_affinity() {
    assert_eq!(
        sync_affinity_gate(
            "w1",
            Some("cas-0c0a"),
            &BranchAffinity::Trunk,
            "epic/cas-2627",
            "main",
            true,
        ),
        SyncGate::Proceed,
        "naming a worker explicitly is the documented override"
    );
}

#[test]
fn branch_refs_normalize_across_remote_and_fully_qualified_forms() {
    assert_eq!(normalize_branch_ref("refs/heads/epic/x"), "epic/x");
    assert_eq!(normalize_branch_ref("origin/epic/x"), "epic/x");
    assert_eq!(normalize_branch_ref("refs/remotes/origin/main"), "main");
    assert_eq!(normalize_branch_ref("  main  "), "main");
}

// ---- git-level behaviour ----------------------------------------------

#[test]
fn dirty_count_and_rebase_probe_read_real_worktree_state() {
    let (_temp, repo) = repo_with_upstream_commit();
    assert_eq!(dirty_file_count(&repo).unwrap(), 0);
    assert!(!rebase_in_progress(&repo));

    std::fs::write(repo.join("wip.txt"), "uncommitted").unwrap();
    assert_eq!(
        dirty_file_count(&repo).unwrap(),
        1,
        "untracked WIP counts as dirty — it is exactly what auto-stash would sweep up"
    );
}

#[test]
fn clean_sync_rebases_without_touching_a_stash() {
    let (_temp, repo) = repo_with_upstream_commit();
    let details = sync_worker_clone(&repo, "main").expect("clean rebase should succeed");
    assert_eq!(details, "rebased cleanly");
    assert!(
        git(&repo, &["stash", "list"]).is_empty(),
        "nothing should have been stashed"
    );
    assert!(
        repo.join("upstream.txt").exists(),
        "sync should have landed"
    );
}

#[test]
fn stash_pop_failure_reports_the_stash_ref_and_does_not_lose_wip() {
    let (_temp, repo) = repo_with_upstream_commit();

    // This worker may already have unrelated stashed work. The recovery
    // must name the new stash object, not rely on a position in its reflog.
    std::fs::write(repo.join("unrelated.txt"), "unrelated prior WIP").unwrap();
    git(
        &repo,
        &[
            "stash",
            "push",
            "--include-untracked",
            "-m",
            "unrelated prior WIP",
        ],
    );
    let unrelated_stash = git(&repo, &["rev-parse", "refs/stash"]);

    // WIP that collides with the incoming upstream commit: the rebase
    // succeeds (the file is untracked locally) and the pop then fails.
    std::fs::write(repo.join("upstream.txt"), "local uncommitted version").unwrap();

    let failure =
        sync_worker_clone(&repo, "main").expect_err("stash pop must fail on this collision");

    let stash_ref = failure
        .stranded_stash
        .as_deref()
        .expect("a stranded stash must be reported with its ref");
    assert!(
        !stash_ref.contains(' '),
        "the ref is spliced into a shell command — it must be a single token, got {stash_ref:?}"
    );
    let reported_sha = stash_ref
        .strip_suffix("^0")
        .expect("the reported SHA must be disambiguated from a numeric stash index");
    let current_stash = git(&repo, &["rev-parse", "refs/stash"]);
    assert_eq!(
        reported_sha,
        &current_stash[..reported_sha.len()],
        "the recovery token must identify the stash created by this sync"
    );
    assert_ne!(
        reported_sha,
        &unrelated_stash[..reported_sha.len()],
        "the reported stash must not point at the worker's unrelated prior WIP"
    );
    assert_eq!(
        git(&repo, &["stash", "list"]).lines().count(),
        2,
        "the fixture must exercise recovery with an unrelated pre-existing stash"
    );

    let line = failure.report_line();
    // pin: the disambiguating ^0 stash suffix requires shell quoting.
    assert!(line.contains(&format!("git stash apply '{stash_ref}'")), "{line}");
    assert!(
        line.contains("WIP IS NOT LOST") && line.contains(stash_ref),
        "report line must carry recovery instructions with the ref: {line}"
    );

    // Walk the documented recovery for real, in order.
    //
    // 1. `apply` refuses while the colliding file is present — that
    //    collision is exactly why the pop failed, and the guidance says so
    //    rather than sending the operator into the same wall.
    let blocked = Command::new("git")
        .args(["stash", "apply", stash_ref])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        !blocked.status.success(),
        "precondition: the collision that stranded the stash still blocks apply"
    );
    // 2. Move the collision aside as instructed, then apply succeeds and
    //    the WIP comes back. (`pop` is never instructed: git rejects a bare
    //    SHA there with "is not a stash reference".)
    std::fs::rename(repo.join("upstream.txt"), repo.join("upstream.rebased")).unwrap();
    let applied = Command::new("git")
        .args(["stash", "apply", stash_ref])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        applied.status.success(),
        "after the documented step the recovery must succeed: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("upstream.txt")).unwrap(),
        "local uncommitted version",
        "the worker's WIP must be back on disk"
    );

    // The stash really is still there, and really does hold the WIP.
    assert!(
        !git(&repo, &["stash", "list"]).is_empty(),
        "the stash entry must survive for recovery"
    );
    // `--include-untracked` is required in the inspect command: the WIP was
    // untracked, and plain `git stash show -p` prints nothing for it —
    // which reads as "my work is gone".
    assert!(
        git(
            &repo,
            &["stash", "show", "-p", "--include-untracked", stash_ref]
        )
        .contains("local uncommitted version"),
        "the stranded stash must contain the worker's WIP"
    );
    // Scope the `pop` check to the recovery instruction: the diagnostic
    // half of the line legitimately quotes the git command that failed.
    let guidance = line
        .split("recover with")
        .nth(1)
        .expect("report must contain recovery guidance");
    assert!(
        guidance.contains("--include-untracked") && !guidance.contains("stash pop"),
        "guidance must inspect untracked WIP and must not use `pop`, which rejects a SHA: {guidance}"
    );
}

#[test]
fn durable_stash_ref_disambiguates_an_all_decimal_sha_from_a_stash_index() {
    let decimal_sha = "1234567890123456789012345678901234567890";
    assert_eq!(
        durable_stash_ref(decimal_sha),
        "123456789012^0",
        "Git stash treats a bare all-decimal token as stash@{{N}}, not a commit"
    );
}

#[test]
fn failed_rebase_restores_wip_and_reports_no_stranded_stash() {
    let (_temp, repo) = repo_with_upstream_commit();

    // Make the rebase itself conflict: commit a change to a file the
    // upstream commit also introduces.
    std::fs::write(repo.join("upstream.txt"), "worker version").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "worker version"]);
    // Plus recoverable WIP on top.
    std::fs::write(repo.join("wip.txt"), "worker wip").unwrap();

    let failure = sync_worker_clone(&repo, "main").expect_err("conflicting rebase must fail");

    assert!(
        !failure.mid_rebase,
        "the abort succeeded, so the worktree must not be flagged mid-rebase"
    );
    assert!(
        failure.stranded_stash.is_none(),
        "the stash was popped back, so nothing is stranded"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("wip.txt")).unwrap(),
        "worker wip",
        "the worker's uncommitted WIP must be back in the worktree"
    );
    assert!(
        !rebase_in_progress(&repo),
        "the worktree must be left usable"
    );
}

#[test]
fn report_line_flags_a_worktree_left_mid_rebase() {
    let failure = SyncFailure {
        message: "rebase failed: conflict".to_string(),
        stranded_stash: Some("abc123def456 (stash@{0} at sync time)".to_string()),
        mid_rebase: true,
    };
    let line = failure.report_line();
    assert!(
        line.contains("WORKTREE LEFT MID-REBASE") && line.contains("rebase --abort"),
        "an unfinished rebase must be explicit in the report: {line}"
    );
    assert!(
        line.contains("abc123def456"),
        "the stash ref must ride along: {line}"
    );
}
