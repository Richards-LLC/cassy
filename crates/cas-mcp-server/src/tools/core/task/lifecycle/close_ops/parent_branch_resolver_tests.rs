//! cas-7efe: unit tests for the single close-time parent-branch
//! resolution policy, and cas-e093 tests for the success-message
//! ordering that makes the "Closed task" confirmation survive
//! truncation/spilling.
use super::*;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = crate::bounded_process::Command::new("git")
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

fn init_committed_repo(branch: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", branch]);
    std::fs::write(dir.path().join("seed"), "seed").unwrap();
    git(dir.path(), &["add", "seed"]);
    git(dir.path(), &["commit", "-q", "-m", "seed"]);
    dir
}

#[test]
fn worktree_store_parent_wins_over_epic_branch() {
    let dir = tempfile::tempdir().unwrap();
    let resolved = resolve_close_parent_branch(
        Some("staging".to_string()),
        Some("epic/other".to_string()),
        None,
        dir.path(),
    )
    .expect("explicit worktree branch resolves without git fallback");
    assert_eq!(
        resolved, "staging",
        "the most specific source (worktree store) must win"
    );
}

#[test]
fn epic_branch_wins_over_standalone_fallback_when_worktree_unset() {
    // Reproduces the ZERO-COMMIT catch-22 shape at the policy level:
    // System-B factory workers never set `task.worktree_id`, so the
    // worktree-store tier is always `None` for them. The resolver
    // must still prefer the real epic branch over guessing "main".
    let dir = tempfile::tempdir().unwrap();
    let resolved =
        resolve_close_parent_branch(
            None,
            Some("epic/staging-thing".to_string()),
            None,
            dir.path(),
        )
        .expect("explicit epic branch resolves without git fallback");
    assert_eq!(
        resolved, "epic/staging-thing",
        "must never fall through to a bare 'main' literal when the \
             epic branch is known"
    );
}

/// GH #748: a legacy child can have no recorded `epic.branch` even though
/// its parent epic's durable WorkTarget names the real integration lane.
/// The close guard must use that declaration instead of falling through to
/// the project default (often `main`).
#[test]
fn epic_work_target_wins_over_project_trunk_when_legacy_branch_is_missing() {
    let dir = init_committed_repo("main");
    git(dir.path(), &["checkout", "-q", "-b", "staging"]);
    let resolved =
        resolve_close_parent_branch(None, None, Some("staging".to_string()), dir.path())
            .expect("parent epic WorkTarget must resolve before project trunk");
    assert_eq!(resolved, "staging");
    assert_ne!(resolved, "main");
}

#[test]
fn close_target_normalizes_legacy_default_but_preserves_explicit_lane() {
    let mut epic = Task::new("cas-epic".into(), "epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/live-lane".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });

    let child = Task::new("cas-child".into(), "child".into());
    assert_eq!(
        effective_close_work_target(&child, Some(&epic))
            .expect("untargeted child must inherit the live epic lane")
            .target_branch,
        "epic/live-lane"
    );

    let mut legacy_default_child = child.clone();
    legacy_default_child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    assert_eq!(
        effective_close_work_target(&legacy_default_child, Some(&epic))
            .expect("legacy epic default must be normalized")
            .target_branch,
        "epic/live-lane"
    );

    // GH #1664: a parked delivery retains its declared integration
    // target even when that target was also the epic's original base.
    legacy_default_child.status = TaskStatus::AwaitingMerge;
    legacy_default_child.deliverables.parked_branch = Some("factory/original-cas-child".into());
    legacy_default_child.deliverables.factory_branch_anchor = Some("parked-tip".into());
    assert_eq!(
        effective_close_work_target(&legacy_default_child, Some(&epic))
            .unwrap().target_branch,
        "main",
    );

    let mut explicit_child = child;
    explicit_child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "release/operator-selected".into(),
    });
    assert_eq!(
        effective_close_work_target(&explicit_child, Some(&epic))
            .expect("explicit task target must remain authoritative")
            .target_branch,
        "release/operator-selected"
    );
}

#[test]
fn falls_back_to_standalone_merge_target_when_both_unset() {
    // Neither the worktree store nor a parent epic resolved (a
    // standalone task with no epic) — falls back to
    // `resolve_standalone_merge_target`, which is a real git-detected
    // answer, not a blind guess. A repo whose default is the legacy
    // `master` name proves both supported conventions work.
    let dir = init_committed_repo("master");
    let resolved = resolve_close_parent_branch(None, None, None, dir.path())
        .expect("master must be detected as the default branch");
    assert_eq!(
        resolved, "master",
        "final tier must reflect the repo's real detected default, \
             never a hardcoded 'main'"
    );
}

#[test]
fn standalone_fallback_detects_main_default() {
    let dir = init_committed_repo("main");
    let resolved = resolve_close_parent_branch(None, None, None, dir.path())
        .expect("main must be detected as the default branch");
    assert_eq!(resolved, "main");
}

#[test]
fn standalone_fallback_honors_configured_staging_default() {
    let dir = init_committed_repo("staging");
    let cas_dir = dir.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[factory]\nepic_base_branch = \"staging\"\n",
    )
    .unwrap();

    let resolved = resolve_close_parent_branch(None, None, None, dir.path())
        .expect("configured staging branch must resolve");
    assert_eq!(resolved, "staging");
}

#[test]
fn unresolved_standalone_fallback_rejects_without_sentinel() {
    let dir = tempfile::tempdir().unwrap();
    let error = resolve_close_parent_branch(None, None, None, dir.path())
        .expect_err("a repository without a detectable target must reject");

    assert!(!error.contains("cassy-unresolved-close-target"));
}

#[test]
fn repo_root_resolves_when_cas_root_is_nested_below_repo() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let cas_root = dir.path().join("state/runtime/.cas");
    std::fs::create_dir_all(&cas_root).unwrap();

    let resolved = resolve_close_gate_repo_root(&cas_root).expect("ancestor repo must resolve");
    assert_eq!(resolved, dir.path().canonicalize().unwrap());

    // cas-e1db: a ceiling between the root and the checkout stops the walk.
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_CEILING_DIRECTORIES", dir.path().join("state"));
    resolve_close_gate_repo_root(&cas_root).expect_err("the walk must not cross a ceiling");
}

#[test]
fn repo_root_resolution_fails_loud_outside_git() {
    let dir = tempfile::tempdir().unwrap();
    let cas_root = dir.path().join("state/.cas");
    std::fs::create_dir_all(&cas_root).unwrap();

    let error = resolve_close_gate_repo_root(&cas_root).expect_err("missing repo must reject");

    assert!(error.contains(&cas_root.display().to_string()));
}

#[test]
fn detached_head_still_resolves_existing_main() {
    let dir = init_committed_repo("main");
    git(dir.path(), &["checkout", "-q", "--detach"]);

    assert_eq!(
        resolve_close_gate_default_branch(dir.path())
            .expect("existing main must resolve while HEAD is detached"),
        "main"
    );
}

#[test]
fn detached_head_without_known_default_fails_closed() {
    let dir = init_committed_repo("topic");
    git(dir.path(), &["checkout", "-q", "--detach"]);

    let error = resolve_close_gate_default_branch(dir.path())
        .expect_err("ambiguous detached HEAD must reject");
}

// ── cas-e093: success message ordering ──────────────────────────────────

#[test]
fn success_message_puts_closed_task_line_first() {
    // Even with every optional suffix populated (the worst case that
    // used to spill ~110KB via the diff stat), the confirmation must
    // be the literal first text of the result.
    let msg = format_close_success_message(
        "cas-e093",
        "Bound the close-time diff stat",
        " (verified)",
        " (lease released)",
        "\n🌳 Worktree merged (branch: factory/worker)",
        "\n\n📊 Committed diff stat (vs epic/foo):\n a.txt | 1 +",
        "\n\n🎉 All subtasks complete!",
        "\n\n💡 Consider committing your changes.",
        "\n\n🔓 Auto-unblocked task(s): cas-xyz",
    );
    assert!(
        msg.starts_with("Closed task: cas-e093 - Bound the close-time diff stat"),
        "success confirmation must be first, unconditionally; got: {msg}"
    );
    // Sanity: every suffix is still present, just not first.
    for fragment in [
        "(verified)",
        "lease released",
        "Worktree merged",
        "Committed diff stat",
        "subtasks complete",
        "Consider committing",
        "Auto-unblocked",
    ] {
        assert!(msg.contains(fragment), "must retain {fragment}: {msg}");
    }
}

#[test]
fn success_message_with_all_suffixes_empty_is_just_the_confirmation() {
    let msg = format_close_success_message("cas-1234", "Some task", "", "", "", "", "", "", "");
    assert_eq!(msg, "Closed task: cas-1234 - Some task");
}
