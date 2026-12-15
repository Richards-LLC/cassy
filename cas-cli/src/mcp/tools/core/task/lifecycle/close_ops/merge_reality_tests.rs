//! cas-762e / B2: regression tests for the factory branch merge reality gate.
//!
//! Root cause: `run_factory_branch_merge_gate` (cas-95ce) returns PROCEED
//! whenever `count_unmerged_factory_commits == 0`. Zero commits is
//! ambiguous: it can mean "merged via PR" (correct) or "the worker never
//! committed to factory/<name> at all and put their work somewhere else"
//! (the bug cas-073f tracks).
//!
//! `check_factory_branch_merge_reality` disambiguates the 0-commit case:
//! if the factory branch exists locally, carries 0 commits beyond the
//! parent branch, AND was never pushed to origin (no remote tracking ref),
//! the close is refused.
//!
//! Tests cover:
//! - AC1: branch exists, 0 commits, no remote → REFUSE
//! - AC3a: branch has ≥1 unmerged commit → PROCEED (cas-95ce already
//!         handles the stranded case; B2 must not double-reject)
//! - AC3b: branch exists, 0 commits, remote tracking ref present → PROCEED
//! - AC4: factory branch absent locally (push+merge+prune) → PROCEED
use super::*;
use std::path::Path;
use crate::bounded_process::Command;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn git_output(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Create a minimal git repo on `main` with a seed commit.
/// Returns a repo where `factory/test-worker` was created but has
/// **0 commits** beyond `main` (the branch was just checked out;
/// no work committed to it).
fn init_repo_worker_branch_empty() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", "factory/test-worker"]);
    // switch back to main so factory/test-worker has 0 commits beyond main
    git(p, &["checkout", "-q", "main"]);
    dir
}

/// Same as above but also adds one commit ON `factory/test-worker`.
fn init_repo_worker_branch_with_commit() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", "factory/test-worker"]);
    std::fs::write(p.join("work.rs"), "fn work() {}\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-q", "-m", "cas-762e work"]);
    dir
}

// -------------------------------------------------------------------------
// AC1: branch exists, 0 commits beyond parent, no remote → REFUSE
// -------------------------------------------------------------------------

/// The core bug scenario: worker ran in an isolated worktree but
/// committed to the wrong place. `factory/test-worker` exists with
/// 0 commits beyond `main` and was never pushed. Close must be refused.
#[test]
fn ac1_empty_branch_no_remote_is_refused() {
    let dir = init_repo_worker_branch_empty();
    let outcome = check_factory_branch_merge_reality(dir.path(), "test-worker", "main");
    assert!(
        matches!(outcome, MergeRealityOutcome::Refuse(_)),
        "factory branch exists with 0 commits and no remote push — must REFUSE"
    );
}

/// Verify the refusal message names the factory branch and parent branch.
#[test]
fn ac1_refusal_message_names_branches() {
    let dir = init_repo_worker_branch_empty();
    let outcome = check_factory_branch_merge_reality(dir.path(), "test-worker", "main");
    if let MergeRealityOutcome::Refuse(msg) = outcome {
        assert!(
            msg.contains("factory/test-worker"),
            "refusal message must name the factory branch; got: {msg}"
        );
        assert!(
            msg.contains("main"),
            "refusal message must name the parent branch; got: {msg}"
        );
    } else {
        panic!("expected Refuse, got Proceed");
    }
}

/// cas-dc1b (M38): an epic parent integrates by supervisor merge, so the
/// refusal must never send the worker at a PR against the epic branch,
/// and every command it names must be complete (retry carries `id=`, no
/// argument-less `git rebase --onto`).
#[test]
fn merge_reality_refusal_follows_epic_merge_model_with_complete_commands() {
    let special = init_repo_worker_branch_empty();
    git(special.path(), &["branch", "-m", "factory/test-worker", "factory/test{a,b}!e"]);
    git(special.path(), &["branch", "epic/quote"]);
    let special_outcome = check_factory_branch_merge_reality_with_delivery_mode(
        special.path(), "factory/test{a,b}!e", "epic/quote",
        cas_types::DeliveryMode::PushBranch, Some("cas-dc1b"));
    let MergeRealityOutcome::Refuse(special_message) = special_outcome else {
        panic!("expected real merge-reality refusal");
    };
    // pin: the second live merge gate also emits copyable quoted Git advice.
    assert!(special_message.contains("git push origin 'factory/test{a,b}!e'"), "{special_message}");
    let dir = init_repo_worker_branch_empty();
    git(dir.path(), &["branch", "epic/wave-a"]);
    let outcome = check_factory_branch_merge_reality_with_delivery_mode(
        dir.path(),
        "factory/test-worker",
        "epic/wave-a",
        cas_types::DeliveryMode::PushBranch,
        Some("cas-dc1b"),
    );
    let MergeRealityOutcome::Refuse(msg) = outcome else {
        panic!("expected Refuse, got Proceed");
    };
    assert!(!msg.contains("gh pr create"), "{msg}");
    assert!(!msg.contains("Open a PR targeting epic/"), "{msg}");
    assert!(!msg.contains("git rebase --onto"), "{msg}");
    assert!(
        msg.contains("action=message target=supervisor task_id=cas-dc1b merge_request=true summary="),
        "{msg}"
    );
    assert!(msg.contains("task action=close id=cas-dc1b`"), "{msg}");
    assert!(msg.contains("git push origin factory/test-worker"), "{msg}");

    // A trunk parent keeps the PR route, with the full command.
    let outcome = check_factory_branch_merge_reality(dir.path(), "test-worker", "main");
    let MergeRealityOutcome::Refuse(msg) = outcome else {
        panic!("expected Refuse, got Proceed");
    };
    assert!(
        msg.contains("gh pr create --base main --head factory/test-worker"),
        "{msg}"
    );
    assert!(msg.contains("task action=close id=<task-id>`"), "{msg}");
}

/// cas-8606: the cas-459b shape. The worker's base `factory/test-worker`
/// sits at the target with no commits and was never pushed. Task
/// cas-8606 was delivered on `factory/test-worker-cas-8606`, pushed, and
/// merged. Re-closing it measures its own branch and proceeds.
#[test]
fn merged_per_task_delivery_closes_while_the_base_branch_is_unpushed_cas_8606() {
    let dir = init_repo_worker_branch_empty();
    let p = dir.path();
    git(
        p,
        &[
            "checkout",
            "-q",
            "-b",
            "factory/test-worker-cas-8606",
            "main",
        ],
    );
    std::fs::write(p.join("delivery.rs"), "fn delivered() {}\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "cas-8606 delivery"]);
    let tip = git_output(p, &["rev-parse", "HEAD"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge cas-8606",
            "factory/test-worker-cas-8606",
        ],
    );
    git(
        p,
        &[
            "update-ref",
            "refs/remotes/origin/factory/test-worker-cas-8606",
            &tip,
        ],
    );

    let own = check_factory_branch_merge_reality_with_delivery_mode(
        p,
        "factory/test-worker-cas-8606",
        "main",
        cas_types::DeliveryMode::PushBranch,
        Some("cas-8606"),
    );
    assert!(
        matches!(own, MergeRealityOutcome::Proceed),
        "a merged, pushed per-task delivery must not be judged by the unpushed base branch"
    );

    // Only the pushed copy remains (local per-task branch pruned).
    git(p, &["branch", "-D", "factory/test-worker-cas-8606"]);
    let pruned = check_factory_branch_merge_reality_with_delivery_mode(
        p,
        "factory/test-worker-cas-8606",
        "main",
        cas_types::DeliveryMode::PushBranch,
        Some("cas-8606"),
    );
    assert!(matches!(pruned, MergeRealityOutcome::Proceed));

    // A task with no per-task branch is still measured on the base
    // branch, so the cas-762e wrong-branch guard keeps its bite.
    let base = check_factory_branch_merge_reality_with_delivery_mode(
        p,
        "factory/test-worker",
        "main",
        cas_types::DeliveryMode::PushBranch,
        Some("cas-other"),
    );
    let MergeRealityOutcome::Refuse(message) = base else {
        panic!("the unpushed empty base branch must still be refused for a base-branch task");
    };
    assert!(
        message.contains("factory/test-worker"),
        "{message}"
    );
}

/// cas-8606: the pre-close worktree check accepts any of the worker's own
/// branches, including another task's per-task branch, and still refuses
/// a sibling worker's branch, trunk or a detached HEAD.
#[test]
fn pre_close_worktree_accepts_any_own_worker_branch_cas_8606() {
    for own in [
        "factory/happy-octopus-83",
        "factory/happy-octopus-83-cas-2ee2",
        "factory/happy-octopus-83-cas-8606",
    ] {
        assert_eq!(system_b_expected_branch("happy-octopus-83", Some(own)), own);
    }
    for foreign in [
        Some("factory/wild-heron-20"),
        Some("factory/wild-heron-20-cas-470e"),
        Some("main"),
        Some("epic/consolidated-burn-down-v34"),
        None,
    ] {
        assert_eq!(
            system_b_expected_branch("happy-octopus-83", foreign),
            "factory/happy-octopus-83",
            "{foreign:?}"
        );
    }
}
// -------------------------------------------------------------------------
// AC3a: branch has ≥1 unmerged commit → PROCEED
// (cas-95ce already guards this; B2 must not double-reject)
// -------------------------------------------------------------------------

#[test]
fn ac3a_branch_with_unmerged_commit_proceeds() {
    let dir = init_repo_worker_branch_with_commit();
    let outcome = check_factory_branch_merge_reality(dir.path(), "test-worker", "main");
    assert!(
        matches!(outcome, MergeRealityOutcome::Proceed),
        "factory branch with ≥1 unmerged commit must PROCEED from B2 \
             (cas-95ce owns the stranded-commit rejection)"
    );
}

// -------------------------------------------------------------------------
// AC3b: branch exists, 0 commits, remote tracking ref present → PROCEED
// (push+merge path; origin/factory/<name> proves a PR existed)
// -------------------------------------------------------------------------

/// Simulate "was pushed to origin" by creating the remote tracking ref
/// directly via `git update-ref`. This avoids needing a real remote.
#[test]
fn ac3b_remote_ref_present_proceeds() {
    let dir = init_repo_worker_branch_empty();
    // Manually create origin/factory/test-worker pointing to HEAD of main
    let head_sha = git_output(dir.path(), &["rev-parse", "main"]);
    git(
        dir.path(),
        &[
            "update-ref",
            "refs/remotes/origin/factory/test-worker",
            &head_sha,
        ],
    );
    let outcome = check_factory_branch_merge_reality(dir.path(), "test-worker", "main");
    assert!(
        matches!(outcome, MergeRealityOutcome::Proceed),
        "when remote tracking ref exists, branch was pushed — must PROCEED"
    );
}

/// GH #887: local_merge deliberately keeps the factory branch local. Once
/// the supervisor merges it into the local target, the absence of an
/// origin/factory ref is not evidence that the worker committed to the
/// wrong branch.
#[test]
fn local_merge_branch_merged_without_remote_ref_proceeds_gh_887() {
    let dir = init_repo_worker_branch_with_commit();
    let p = dir.path();
    let base = git_output(p, &["rev-parse", "main"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "--no-ff", "-q", "factory/test-worker", "-m", "local merge"],
    );
    // Even if a stale remote-tracking target exists, local_merge must
    // judge the supervisor's checked-out target rather than origin/main.
    git(p, &["update-ref", "refs/remotes/origin/main", &base]);

    let outcome = check_factory_branch_merge_reality_with_delivery_mode(
        p,
        "factory/test-worker",
        "main",
        cas_types::DeliveryMode::LocalMerge,
        None,
    );
    assert!(
        matches!(outcome, MergeRealityOutcome::Proceed),
        "a locally merged local_merge lane must not require remote push evidence: {outcome:?}"
    );
}

// -------------------------------------------------------------------------
// AC4: factory branch absent locally → PROCEED (push+merge+prune path)
// -------------------------------------------------------------------------

/// Worker pushed, PR was merged, and both local + remote refs were pruned.
/// `factory/test-worker` does not exist. The gate must not reject the close.
#[test]
fn ac4_branch_absent_locally_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    // No factory/test-worker branch at all
    let outcome = check_factory_branch_merge_reality(p, "test-worker", "main");
    assert!(
        matches!(outcome, MergeRealityOutcome::Proceed),
        "absent factory branch (push+merge+prune) must PROCEED"
    );
}
