//! cas-1932 (GH #62 symptom 2): a zero-diff spike closed in a dirty shared
//! checkout could read inherited WIP as the task's diff.
//! - Symptom 2: `CODE_REVIEW_REQUIRED` fired because reviewable-change
//!   detection read the shared checkout's pre-existing WIP as the task's
//!   diff. Detection is now scoped to commits attributable to this task's
//!   work cycle for tasks whose own spec declares no-code work.
use super::*;
use crate::bounded_process::Command;
use tempfile::TempDir;

fn git(dir: &std::path::Path, args: &[&str], date: &str) {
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

const PRIOR_CYCLE: &str = "2020-01-01T00:00:00Z";
const THIS_CYCLE: &str = "2026-08-04T12:00:00Z";
/// Between PRIOR_CYCLE and THIS_CYCLE (2023-11-14T22:13:20Z).
const CYCLE_START_EPOCH: i64 = 1_700_000_000;

fn window() -> TaskCommitReceiptWindow {
    let cycle_start = chrono::DateTime::from_timestamp(CYCLE_START_EPOCH, 0).unwrap();
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: cycle_start,
        basis: "latest task lease claim/transfer",
        // cas-9596: these tests exercise cycle-scoped attribution only —
        // the task floor sits at the cycle start and no durable task
        // commit identity is recorded.
        task_floor: cycle_start,
        identity: TaskCommitIdentity::default(),
    }
}

/// Shared main checkout on `main` with one old commit, then N dirty
/// (uncommitted) reviewable files — the pre-existing prior-factory WIP
/// from the incident.
fn init_shared_checkout_with_dirty_wip() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"], PRIOR_CYCLE);
    std::fs::write(p.join("seed.rs"), "// seed\n").unwrap();
    git(p, &["add", "seed.rs"], PRIOR_CYCLE);
    git(p, &["commit", "-q", "-m", "seed"], PRIOR_CYCLE);
    // Prior-factory WIP left dirty in the shared checkout: an uncommitted
    // edit to a tracked source file, which is what `has_reviewable_changes`
    // sees and what the incident's ~64 dirty files looked like.
    std::fs::write(p.join("seed.rs"), "// seed\n// someone else's WIP\n").unwrap();
    dir
}

// --- symptom 2: task-attributable reviewable detection -------------------

#[test]
fn dirty_shared_checkout_with_no_task_commits_is_not_task_attributable() {
    let dir = init_shared_checkout_with_dirty_wip();
    assert_eq!(
        has_task_attributable_reviewable_changes(dir.path(), "main", &window()),
        Some(false),
        "pre-existing dirty WIP in a shared checkout is not this task's diff"
    );
    // The unscoped check is what used to drive CODE_REVIEW_REQUIRED.
    assert!(
        has_reviewable_changes(dir.path()),
        "precondition: the unscoped checkout check still sees the dirty WIP"
    );
}

#[test]
fn commit_made_during_this_work_cycle_is_task_attributable() {
    let dir = init_shared_checkout_with_dirty_wip();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "work"], THIS_CYCLE);
    std::fs::write(p.join("feature.rs"), "pub fn f() {}\n").unwrap();
    git(p, &["add", "feature.rs"], THIS_CYCLE);
    git(p, &["commit", "-q", "-m", "feat: f"], THIS_CYCLE);
    assert_eq!(
        has_task_attributable_reviewable_changes(p, "main", &window()),
        Some(true),
        "a reviewable commit made inside the work cycle IS the task's diff"
    );
}

#[test]
fn commits_predating_the_work_cycle_are_not_task_attributable() {
    let dir = init_shared_checkout_with_dirty_wip();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "work"], PRIOR_CYCLE);
    std::fs::write(p.join("old_feature.rs"), "pub fn old() {}\n").unwrap();
    git(p, &["add", "old_feature.rs"], PRIOR_CYCLE);
    git(p, &["commit", "-q", "-m", "feat: old"], PRIOR_CYCLE);
    assert_eq!(
        has_task_attributable_reviewable_changes(p, "main", &window()),
        Some(false),
        "another task's earlier commits must not be attributed to this close"
    );
}

#[test]
fn isolated_zero_commit_task_does_not_inherit_reviewable_spawn_base_cas_102c() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"], PRIOR_CYCLE);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"], PRIOR_CYCLE);
    git(p, &["commit", "-q", "-m", "seed"], PRIOR_CYCLE);
    git(p, &["branch", "epic/refunds"], PRIOR_CYCLE);

    // Supervisor hotfix lands before the task worktree is cut. The task
    // branch inherits it but authors no commit of its own.
    std::fs::write(p.join("hotfix.rs"), "pub fn hotfix() {}\n").unwrap();
    git(p, &["add", "hotfix.rs"], PRIOR_CYCLE);
    git(p, &["commit", "-q", "-m", "supervisor hotfix"], PRIOR_CYCLE);
    git(p, &["checkout", "-q", "-b", "factory/refunds"], PRIOR_CYCLE);

    assert!(
        has_worker_committed_reviewable_changes(p, "epic/refunds"),
        "precondition: branch-wide attribution falsely sees the inherited hotfix"
    );
    assert_eq!(
        has_task_attributable_reviewable_changes(p, "epic/refunds", &window()),
        Some(false),
        "the no-code task authored zero commits after its work-cycle base"
    );
}

#[test]
fn docs_only_commit_in_this_cycle_is_not_reviewable() {
    let dir = init_shared_checkout_with_dirty_wip();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "work"], THIS_CYCLE);
    std::fs::write(p.join("NOTES.md"), "# notes\n").unwrap();
    git(p, &["add", "NOTES.md"], THIS_CYCLE);
    git(p, &["commit", "-q", "-m", "docs: notes"], THIS_CYCLE);
    assert_eq!(
        has_task_attributable_reviewable_changes(p, "main", &window()),
        Some(false),
        "docs-only work is not reviewable code"
    );
}

#[test]
fn attributable_detection_is_unknown_outside_a_git_repo() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        has_task_attributable_reviewable_changes(dir.path(), "main", &window()),
        None,
        "unknowable git state must not be reported as 'nothing attributable'"
    );
}

// --- symptom 2: the shared-checkout routing decision ---------------------

fn scope(
    task_type: TaskType,
    execution_note: Option<&'static str>,
    attributable: Option<bool>,
    dirty: bool,
) -> bool {
    shared_checkout_has_reviewable_changes(SharedCheckoutReviewScope {
        task_type,
        execution_note,
        attributable_reviewable_changes: attributable,
        checkout_has_reviewable_changes: dirty,
    })
}

#[test]
fn zero_commit_spike_in_dirty_shared_checkout_has_no_reviewable_changes() {
    // The GH #62 incident shape: characterization-only spike, no commits,
    // shared main checkout carrying ~64 files of prior-factory WIP.
    assert!(
        !scope(TaskType::Spike, None, Some(false), true),
        "a zero-commit spike must not inherit the checkout's dirty state"
    );
    assert!(
        !scope(TaskType::Chore, None, Some(false), true),
        "chores declare no-code work the same way spikes do"
    );
    assert!(
        !scope(
            TaskType::Task,
            Some("characterization-first"),
            Some(false),
            true
        ),
        "an execution_note is the task's own declaration that no code is expected"
    );
}

#[test]
fn code_task_without_a_no_code_declaration_keeps_the_checkout_signal() {
    // Unchanged behavior: a Bug/Feature/Task with no execution_note still
    // routes on the checkout diff, so nothing silently escapes review.
    assert!(
        scope(TaskType::Bug, None, Some(false), true),
        "a code task with no no-code declaration must keep the existing signal"
    );
    assert!(
        !scope(TaskType::Bug, None, Some(false), false),
        "clean checkout stays clean"
    );
}

#[test]
fn task_attributable_code_always_counts_as_reviewable() {
    assert!(
        scope(
            TaskType::Spike,
            Some("characterization-first"),
            Some(true),
            false
        ),
        "code this task actually committed is reviewable no matter its declared shape"
    );
}

#[test]
fn unknowable_attribution_falls_back_to_the_checkout_signal() {
    assert!(
        scope(TaskType::Spike, None, None, true),
        "if git state is unknowable the gate must fail closed on the old signal"
    );
}
