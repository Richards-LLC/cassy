//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_conflict_detection_tests.rs` that need the `cas` application.
//!
//! cas-a844: `factory_branch_merge_conflict_paths` distinguishes a
//! genuine git merge conflict from simply "not merged yet" — the
//! distinction `awaiting_merge`'s status output and refusal message need
//! so a conflicted park never reads identically to a clean one. It
//! returns the conflicting paths themselves (empty = no conflict /
//! unknowable) rather than a bare boolean, since the caller uses the
//! paths to make the refusal message actionable. Uses the same `git()` /
//! `init_factory_repo` fixtures as `merge_state_gate_tests`
//! (pure-function coverage, same rationale: no full
//! `CasCore`/`cas_task_close` harness needed to prove the detection
//! logic itself).
use crate::bounded_process::Command;
use crate::mcp::tools::core::task::lifecycle::close_ops::factory_branch_merge_conflict_paths;

fn git(dir: &std::path::Path, args: &[&str]) {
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

fn init_factory_repo(worker: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
    dir
}

#[test]
fn clean_divergence_is_not_conflicted() {
    // Worker adds a brand-new file — never merged into main yet, but
    // trivially fast-forwardable/mergeable. This is the common,
    // supervisor-actionable "MERGE REQUIRED" case: unmerged, not
    // conflicted.
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("worker.txt"), "worker change\n").unwrap();
    git(p, &["add", "worker.txt"]);
    git(p, &["commit", "-q", "-m", "worker change"]);

    assert!(
        factory_branch_merge_conflict_paths(p, "main", "factory/worker")
            .expect("preflight succeeds")
            .is_empty(),
        "a clean, non-overlapping divergence must not be reported as conflicted"
    );
}

#[test]
fn overlapping_edits_to_same_file_is_conflicted() {
    // Both branches edit seed.txt differently after the fork point —
    // a real content conflict the supervisor's merge cannot resolve
    // automatically.
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("seed.txt"), "worker's edit\n").unwrap();
    git(p, &["commit", "-aq", "-m", "worker edits seed"]);

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("seed.txt"), "main's conflicting edit\n").unwrap();
    git(p, &["commit", "-aq", "-m", "main edits seed differently"]);

    let paths = factory_branch_merge_conflict_paths(p, "main", "factory/worker")
        .expect("preflight succeeds");
    assert_eq!(
        paths,
        vec!["seed.txt".to_string()],
        "must name the actual conflicting file, not just report a bare bool"
    );
}

#[test]
fn missing_branch_preserves_preflight_error() {
    // Unknown is not clean: the close path must retain this error and
    // refuse admission instead of parking an unmeasured delivery.
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let error = factory_branch_merge_conflict_paths(p, "main", "factory/nobody")
        .expect_err("missing source must remain distinguishable from clean");
    assert!(error.to_string().contains("factory/nobody"));
}

#[test]
fn same_branch_against_itself_is_not_conflicted() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    assert!(
        factory_branch_merge_conflict_paths(p, "factory/worker", "factory/worker")
            .expect("preflight succeeds")
            .is_empty()
    );
}
