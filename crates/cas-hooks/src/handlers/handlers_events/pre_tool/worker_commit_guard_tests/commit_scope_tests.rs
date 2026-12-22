use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn git_commit_detected() {
    assert!(looks_like_git_write_op("git commit -m 'foo'"));
}

#[test]
fn git_commit_with_path_flag_detected() {
    assert!(looks_like_git_write_op("git -C /some/path commit -m msg"));
}

#[test]
fn git_merge_detected() {
    assert!(looks_like_git_write_op("git merge main"));
}

#[test]
fn git_merge_with_flags_detected() {
    assert!(looks_like_git_write_op("git merge --no-ff factory/worker1"));
}

#[test]
fn git_push_with_explicit_refspec_detected_cas_0efb() {
    assert!(looks_like_git_write_op(
        "git push origin HEAD:refs/heads/factory/fair-pelican-51"
    ));
}

/// cas-6db4: a push_branch task in a local_merge session (for example
/// one targeting protected main) may push its factory branch, because its
/// close gate requires the branch on origin. A local_merge task still may
/// not, and a worker with no task keeps the session's mode.
#[test]
fn push_guard_follows_the_active_tasks_delivery_mode_cas_6db4() {
    use cas_types::DeliveryMode::{LocalMerge, PushBranch};
    assert_eq!(
        effective_worker_delivery_mode(LocalMerge, &[PushBranch]),
        PushBranch,
        "the task's push_branch wins over a local_merge session"
    );
    assert_eq!(
        effective_worker_delivery_mode(PushBranch, &[LocalMerge]),
        LocalMerge,
        "a local_merge task is not pushed even in a push_branch session"
    );
    assert_eq!(effective_worker_delivery_mode(LocalMerge, &[]), LocalMerge);
    assert_eq!(effective_worker_delivery_mode(PushBranch, &[]), PushBranch);
    assert_eq!(
        effective_worker_delivery_mode(LocalMerge, &[LocalMerge, PushBranch]),
        PushBranch
    );
}

#[test]
fn local_merge_guard_detects_origin_push_forms() {
    assert!(looks_like_git_push_to_origin(
        "git push origin factory/worker"
    ));
    assert!(looks_like_git_push_to_origin(
        "git -C /repo push --set-upstream origin factory/worker"
    ));
    assert!(!looks_like_git_push_to_origin(
        "git push upstream factory/worker"
    ));
    assert!(!looks_like_git_push_to_origin("git commit -m 'local work'"));
}

#[test]
fn git_status_not_detected() {
    assert!(!looks_like_git_write_op("git status"));
}

#[test]
fn git_add_not_detected() {
    assert!(!looks_like_git_write_op("git add ."));
}

#[test]
fn non_git_command_not_detected() {
    assert!(!looks_like_git_write_op("ls -la"));
    assert!(!looks_like_git_write_op("cargo test"));
    assert!(!looks_like_git_write_op("echo commit this"));
}

#[test]
fn git_substring_in_other_word_not_detected() {
    // "config" contains "git" — must not false-positive
    assert!(!looks_like_git_write_op("digitalocean config commit"));
}

/// cas-93e8: history-changing Git commands must all enter the worker
/// worktree guard, including commands that were previously invisible to
/// the commit/merge/push matcher.
#[test]
fn history_changing_git_commands_are_guarded_cas_93e8() {
    for command in [
        "git commit -m work",
        "git merge main",
        "git rebase main",
        "git cherry-pick --continue",
        "git reset --hard HEAD~1",
        "git checkout main",
        "git checkout -B replay-at-release HEAD",
        "git checkout HEAD -- -b",
        "git add -A",
    ] {
        assert!(
            looks_like_git_write_op(command),
            "history-changing command must be recognized: {command}"
        );
    }
}

// ── is_worker_commit_allowed_branch tests (cas-7e7b denylist) ──────────

#[test]
fn factory_branches_are_allowed() {
    // factory/* branches are still allowed
    assert!(is_worker_commit_allowed_branch("factory/worker1"));
    assert!(is_worker_commit_allowed_branch("factory/guards"));
    assert!(is_worker_commit_allowed_branch("factory/surface"));
    // Leading/trailing whitespace (from git output) is tolerated
    assert!(is_worker_commit_allowed_branch("  factory/guards  "));
}

#[test]
fn protected_trunk_branches_are_denied() {
    // Only the trunk protection branches are denied (denylist semantics)
    assert!(!is_worker_commit_allowed_branch("main"));
    assert!(!is_worker_commit_allowed_branch("master"));
    assert!(!is_worker_commit_allowed_branch("staging"));
    // Empty string (detached HEAD sentinel)
    assert!(!is_worker_commit_allowed_branch(""));
}

#[test]
fn non_trunk_branches_are_allowed() {
    // cas-7e7b: feature/fix/epic branches are now allowed (denylist, not allowlist)
    assert!(is_worker_commit_allowed_branch("epic/big-feature"));
    assert!(is_worker_commit_allowed_branch("epic/cas-073f"));
    assert!(is_worker_commit_allowed_branch("feature/foo"));
    assert!(is_worker_commit_allowed_branch("fix/my-bug"));
    assert!(is_worker_commit_allowed_branch("chore/update-deps"));
    assert!(is_worker_commit_allowed_branch("my-arbitrary-branch"));
}

// ── get_branch_at_cwd tests ───────────────────────────────────────────


// ── check_worker_git_commit_scope tests ──────────────────────────────

// ── cas-30c6 regression: sibling-worktree misbinding ─────────────────

/// Respawn 1034 class: the harness was bound to a SIBLING worker's
/// factory worktree. `factory/*` is allowlisted by the cas-7e7b denylist
/// and the cwd is inside CAS_CLONE_PATH, so both existing checks passed
/// and the worker was free to commit onto another worker's branch.
///
/// The guard must compare the branch against the worker's own registered
/// identity, not just against the protected-trunk denylist.
#[test]
fn sibling_factory_branch_commit_is_denied() {
    let tmp = make_git_repo();
    let p = tmp.path().to_string_lossy().to_string();
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/bright-dolphin-92"])
        .current_dir(tmp.path())
        .output()
        .expect("switch to the sibling's branch");

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&p)),
        ("CAS_AGENT_NAME", Some("fair-pelican-51")),
    ]);

    let msg = check_worker_git_commit_scope(&p)
        .expect("a worker bound to a sibling's factory branch must be denied");
    assert!(
        msg.contains("bright-dolphin-92"),
        "the refusal must name the sibling that owns the branch: {msg}"
    );
    assert!(
        msg.contains("fair-pelican-51"),
        "the refusal must name the worker's own identity: {msg}"
    );
    assert!(
        msg.contains("factory/fair-pelican-51"),
        "the refusal must name the branch this worker actually owns: {msg}"
    );
}

/// Without a registered identity there is no canonical branch to compare
/// against, so the sibling check must stand down rather than guess and
/// deny every `factory/*` commit.
#[test]
fn unknown_identity_does_not_trigger_the_sibling_check() {
    let tmp = make_git_repo();
    let p = tmp.path().to_string_lossy().to_string();
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/some-other-worker"])
        .current_dir(tmp.path())
        .output()
        .expect("switch branch");

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&p)),
        ("CAS_AGENT_NAME", None),
    ]);

    assert!(
        check_worker_git_commit_scope(&p).is_none(),
        "an unidentified worker must not be denied by the identity comparison"
    );
}

/// A worker on its OWN factory branch is untouched by the sibling check.
#[test]
fn own_worktree_can_recover_from_a_branch_suffix() {
    let repo = make_git_repo();
    let outside = make_git_repo();
    let cwd = repo.path().to_str().unwrap();
    assert!(crate::bounded_process::Command::new("git").args(["switch", "-c", "factory/worker-staging"])
        .current_dir(repo.path()).output().unwrap().status.success());
    let home = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(cwd)), ("CAS_AGENT_NAME", Some("worker")),
        ("HOME", home.path().to_str()),
    ]);
    for command in ["git cherry-pick --abort", "git merge --abort", "git rebase --abort", "git reset --merge", "git switch main", "git switch -C factory/worker"] {
        assert!(check_worker_git_commit_scope_for_command(cwd, command).is_none(), "{command}");
        // Plain navigation and reset --merge already bypass this history
        // guard. The new recovery exception must not relax its guarded ops.
        if !matches!(command, "git reset --merge" | "git switch main") {
            assert!(check_worker_git_commit_scope_for_command(outside.path().to_str().unwrap(), command).is_some(), "outside: {command}");
        }
    }
    assert!(check_worker_git_commit_scope_for_command(cwd, "git cherry-pick HEAD").is_some());
    assert!(check_worker_git_commit_scope_for_command(cwd, "git reset --hard").is_some());
    assert!(check_worker_git_commit_scope_for_command(cwd, "git switch -C factory/sibling").is_some());
    // cas-ea31 / cas-7e76a: no worker named worker-staging exists, so the
    // refusal must not invent one, and every way out it prints must pass.
    let refused = check_worker_git_commit_scope_for_command(cwd, "git commit -m wip")
        .expect("an unowned suffix branch is not committable");
    assert!(refused.starts_with("WORKER_BRANCH_NOT_OWNED"), "{refused}");
    let remedies: Vec<&str> = refused.lines().map(str::trim)
        .filter(|line| line.starts_with("git ")).collect();
    for remedy in ["git restore --staged --worktree .", "git switch factory/worker"] {
        assert!(remedies.contains(&remedy), "{refused}");
    }
    assert!(remedies.iter().any(|line| line.starts_with("git diff --binary HEAD > ")), "{refused}");
    for remedy in remedies {
        assert!(check_worker_git_commit_scope_for_command(cwd, remedy).is_none(), "{remedy}");
    }

    // Takeover case 1 with a registered sibling (cas-7e76a): the refusal
    // names the real owner, and running its printed steps in order keeps
    // the staged and unstaged edits and returns to the worker's branch.
    let root = crate::store::init_cas_dir(repo.path()).unwrap();
    crate::store::open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
        "sibling-id".into(), "sibling".into(), cas_types::AgentRole::Worker,
    )).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo.path()).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["switch", "-C", "factory/worker", "main"]);
    git(&["switch", "-c", "factory/sibling"]);
    // Binary contents (NUL bytes) must survive too: a plain diff drops them.
    let (staged, unstaged) = (b"cas-ea31\0staged\xff".as_slice(), b"cas-ea31\0unstaged\x01".as_slice());
    std::fs::write(repo.path().join("untracked.bin"), b"\0untracked").unwrap();
    std::fs::write(repo.path().join("staged.txt"), staged).unwrap();
    git(&["add", "staged.txt"]);
    std::fs::write(repo.path().join("f.txt"), unstaged).unwrap();
    let refused = check_worker_git_commit_scope_for_command(cwd, "git commit -m wip")
        .expect("a registered sibling's branch is not committable");
    assert!(refused.contains("WORKER ISOLATION MISBINDING") && refused.contains("'sibling'"), "{refused}");
    let steps: Vec<&str> = refused.lines().map(str::trim)
        .filter(|line| line.starts_with("git ") || line.starts_with("mkdir ")).collect();
    assert!(steps.len() >= 5, "{refused}");
    for step in steps {
        assert!(check_worker_git_commit_scope_for_command(cwd, step).is_none(), "{step}");
        let output = crate::bounded_process::Command::new("sh").arg("-c").arg(step).current_dir(repo.path()).output().unwrap();
        assert!(output.status.success(), "{step}: {output:?}");
    }
    assert_eq!(git(&["branch", "--show-current"]), "factory/worker");
    assert_eq!(std::fs::read(repo.path().join("staged.txt")).unwrap(), staged);
    assert_eq!(std::fs::read(repo.path().join("f.txt")).unwrap(), unstaged);
    // The printed sequence restores tracked paths only; untracked files stay.
    assert_eq!(std::fs::read(repo.path().join("untracked.bin")).unwrap(), b"\0untracked");
    let redirected = format!("git --git-dir '{}' --work-tree '{cwd}' merge --abort", outside.path().join(".git").display());
    assert!(check_worker_git_commit_scope_for_command(cwd, &redirected).is_some());
}

/// GH #2110: a supervisor-approved temporary hotfix is cut in a nested
/// worktree under the worker's checkout. Its supported route is the
/// worker's own task branch, entered without losing the edits; an invented
/// suffix and another worker's task branch stay refused in that checkout.
#[test]
fn nested_hotfix_worktree_commits_only_on_the_workers_task_branch_gh_2110() {
    let repo = make_git_repo();
    let root = repo.path();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    };
    git(root, &["switch", "-c", "factory/worker"]);
    let nested = root.join(".hotfix");
    git(root, &["worktree", "add", "-q", "-b", "factory/worker-hotfix", nested.to_str().unwrap()]);
    std::fs::write(nested.join("f.txt"), "obsolete test deleted").unwrap();

    let home = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", root.to_str()), ("CAS_AGENT_NAME", Some("worker")),
        ("HOME", home.path().to_str()),
    ]);
    let cas_root = crate::store::init_cas_dir(root).unwrap();
    crate::store::open_agent_store(&cas_root).unwrap().register(&cas_types::Agent::new_with_role(
        "sibling-id".into(), "sibling".into(), cas_types::AgentRole::Worker,
    )).unwrap();
    let nested_cwd = nested.to_str().unwrap();
    let commit = "git commit -am hotfix";

    let refused = check_worker_git_commit_scope_for_command(nested_cwd, commit)
        .expect("an invented suffix is not the worker's branch");
    assert!(refused.starts_with("WORKER_BRANCH_NOT_OWNED"), "{refused}");

    // The task-owned route: the checkout and its edits stay, the branch changes.
    let route = "factory/worker-cas-1234";
    let switch = format!("git switch -c {route}");
    assert!(check_worker_git_commit_scope_for_command(nested_cwd, &switch).is_none(), "{switch}");
    let edited = std::fs::read(nested.join("f.txt")).unwrap();
    git(&nested, &["switch", "-c", route]);
    assert_eq!(std::fs::read(nested.join("f.txt")).unwrap(), edited);
    assert_eq!(check_worker_git_commit_scope_for_command(nested_cwd, commit), None);

    // Another worker's task branch is never committable from here.
    git(&nested, &["switch", "-c", "factory/sibling-cas-1234"]);
    let refused = check_worker_git_commit_scope_for_command(nested_cwd, commit)
        .expect("a sibling's task branch is not committable");
    assert!(refused.contains("WORKER ISOLATION MISBINDING") && refused.contains("'sibling'"), "{refused}");
}

#[test]
fn own_factory_branch_commit_is_still_allowed() {
    let tmp = make_git_repo();
    let p = tmp.path().to_string_lossy().to_string();
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/fair-pelican-51"])
        .current_dir(tmp.path())
        .output()
        .expect("switch to the worker's own branch");

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&p)),
        ("CAS_AGENT_NAME", Some("fair-pelican-51")),
    ]);

    assert!(
        check_worker_git_commit_scope(&p).is_none(),
        "a worker committing on its own factory branch must still be allowed"
    );
}

/// GH #337/#339: a non-isolated worker shares one checkout with every
/// sibling. If another worker parks that checkout on its branch, both a
/// commit and an explicit `HEAD:<mine>` push must stop before Git runs.
#[test]
fn non_isolated_foreign_factory_branch_commit_and_push_are_denied_cas_0efb() {
    let tmp = make_git_repo();
    let p = tmp.path().to_string_lossy().to_string();
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "factory/support-triage"])
        .current_dir(tmp.path())
        .output()
        .expect("park shared checkout on foreign branch");

    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("credit-repairs")),
    ]);

    for command in [
        "git commit -m 'credit repair (cas-0efb)'",
        "git push origin HEAD:refs/heads/factory/credit-repairs",
    ] {
        let mut input = crate::handlers::HookInput::default();
        input.hook_event_name = "PreToolUse".to_string();
        input.tool_name = Some("Bash".to_string());
        input.cwd = p.clone();
        input.tool_input = Some(serde_json::json!({"command": command}));

        let out = handle_pre_tool_use(&input, None).expect("handler ok");
        let val = serde_json::to_value(&out).unwrap();
        let decision = val
            .get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(|v| v.as_str());
        assert_eq!(decision, Some("deny"), "{command}: {val}");
        let reason = val
            .get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecisionReason"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        assert!(reason.contains("support-triage"), "{reason}");
        assert!(reason.contains("credit-repairs"), "{reason}");
    }
}

#[test]
fn known_worker_on_non_factory_branch_is_denied_cas_0efb() {
    let tmp = make_git_repo();
    let p = tmp.path().to_string_lossy().to_string();
    crate::bounded_process::Command::new("git")
        .args(["switch", "-c", "feature/shared"])
        .current_dir(tmp.path())
        .output()
        .expect("switch branch");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("credit-repairs")),
    ]);

    let msg = check_worker_git_commit_scope(&p).expect("wrong branch must be denied");
    assert!(msg.contains("WORKER BRANCH MISMATCH"), "{msg}");
    assert!(msg.contains("factory/credit-repairs"), "{msg}");
    assert!(msg.contains("graft"), "{msg}");
}

// ── cas-ba04 regression: non-isolated worker protection ──────────────

#[test]
fn non_isolated_worker_on_main_is_denied() {
    // Regression test for cas-ba04: a factory worker with no CAS_CLONE_PATH
    // (standalone task, no isolated worktree) must be blocked from committing
    // to protected branches just as isolated workers are.
    let tmp = make_git_repo(); // creates a repo on `main`
    let p = tmp.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", None)]);

    let result = check_worker_git_commit_scope(&p);
    assert!(
        result.is_some(),
        "non-isolated worker on main must be denied (cas-ba04)"
    );
    let msg = result.unwrap();
    assert!(
        msg.contains("WORKER COMMIT GUARD"),
        "expected guard msg, got: {msg}"
    );
    assert!(msg.contains("main"), "expected 'main' in msg, got: {msg}");
    assert!(
        msg.contains("CAS_CLONE_PATH not set"),
        "message should mention lack of isolation for actionable guidance: {msg}"
    );
}

/// cas-5bef (GH #120): the refusal a NON-ISOLATED worker sees must not
/// leave "branch in place and stay there" as the implied escape — that is
/// what parked the shared checkout on factory/bright-eagle-91 and made the
/// supervisor's `git merge --ff-only` / `git push origin main` silently
/// no-op during the v2.45.0 cut.
#[test]
fn non_isolated_refusal_steers_away_from_parking_shared_head() {
    let tmp = make_git_repo(); // on main
    let p = tmp.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("bright-eagle-91")),
    ]);

    let msg = check_worker_git_commit_scope(&p).expect("non-isolated worker on main is denied");

    // Preferred path: a worktree, which never re-points shared HEAD.
    assert!(
        msg.contains("git worktree add"),
        "refusal must offer a shared-HEAD-preserving path: {msg}"
    );
    assert!(
        msg.contains("SHARED checkout"),
        "refusal must say why this directory is special: {msg}"
    );
    // Fallback path: branching in place is allowed only with a restore.
    assert!(
        msg.contains("RESTORE TRUNK AFTER PUSH"),
        "the in-place fallback must mandate restoring trunk: {msg}"
    );
    assert!(
        msg.contains("git switch main"),
        "the restore step must name the trunk to return to: {msg}"
    );
    assert!(
        msg.contains("GH #120"),
        "the consequence must be attributable to the incident: {msg}"
    );
    // The old advice ended here; it must no longer be the last word.
    let switch_c = msg
        .find("git switch -c factory/bright-eagle-91")
        .expect("fallback");
    let restore = msg.find("git switch main").expect("restore");
    assert!(
        restore > switch_c,
        "the restore step must follow the in-place branch creation: {msg}"
    );
}

/// The isolated case is unchanged: those workers own their worktree, so
/// switching branches there re-points nothing shared.
#[test]
fn isolated_refusal_keeps_the_plain_branch_switch_remedy() {
    let tmp = make_git_repo(); // on main
    let p = tmp.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&p)),
        ("CAS_AGENT_NAME", Some("iso{a,b}!e")),
    ]);

    let msg = check_worker_git_commit_scope(&p).expect("isolated worker on main is denied");
    assert!(
        msg.contains("git switch 'factory/iso{a,b}!e'"),
        "isolated workers keep the direct switch remedy: {msg}"
    );
    assert!(
        !msg.contains("git worktree add"),
        "isolated workers must not be told to create another worktree: {msg}"
    );
}

#[test]
fn non_isolated_worker_on_safe_branch_is_allowed() {
    // Non-isolated worker on a non-protected branch (e.g. their own feature
    // branch) must still be allowed to commit.
    let tmp = make_git_repo();
    let p = tmp.path();
    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "factory/test-worker"])
        .current_dir(p)
        .output()
        .unwrap();
    let ps = p.to_string_lossy().to_string();
    // cas-30c6: the branch must belong to THIS worker. Pinning the identity
    // also makes the case hermetic against an inherited CAS_AGENT_NAME.
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", None),
        ("CAS_AGENT_NAME", Some("test-worker")),
    ]);

    let result = check_worker_git_commit_scope(&ps);
    assert!(
        result.is_none(),
        "non-isolated worker on safe branch must be allowed, got: {result:?}"
    );
}

#[test]
fn cwd_outside_worktree_denied() {
    let tmp = tempfile::tempdir().unwrap();
    let clone_path = tmp.path().join("worktree").to_string_lossy().to_string();
    let other_dir = tmp.path().join("other").to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(&clone_path))]);

    let result = check_worker_git_commit_scope(&other_dir);
    assert!(result.is_some(), "expected deny when cwd outside worktree");
    let msg = result.unwrap();
    assert!(msg.contains("WORKER COMMIT GUARD"));
    assert!(msg.contains("outside your assigned worktree"));
}

#[test]
fn cwd_inside_worktree_on_main_branch_denied() {
    // main is a protected branch — must still be blocked after cas-7e7b.
    let tmp = make_git_repo(); // on main
    let p = tmp.path().to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(&p))]);

    let result = check_worker_git_commit_scope(&p);
    assert!(result.is_some(), "expected deny on protected branch 'main'");
    let msg = result.unwrap();
    assert!(msg.contains("WORKER COMMIT GUARD"));
    assert!(msg.contains("main"));
    // Message must include the --no-verify note (cas-7e7b AC)
    assert!(
        msg.contains("--no-verify"),
        "message must explain --no-verify limitation: {msg}"
    );
}

#[test]
fn cwd_inside_worktree_on_epic_branch_allowed() {
    // cas-7e7b: epic/* branches are no longer blocked (denylist semantics)
    let tmp = make_git_repo();
    let p = tmp.path();

    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "epic/cas-073f"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("isolated-worker")),
    ]);

    let result = check_worker_git_commit_scope(&ps);
    assert!(
        result.is_none(),
        "epic/* branch must be allowed now, got: {result:?}"
    );
}

#[test]
fn cwd_inside_worktree_on_feature_branch_allowed() {
    // cas-7e7b: feature/* branches are allowed (denylist semantics)
    let tmp = make_git_repo();
    let p = tmp.path();

    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "feature/my-widget"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("isolated-worker")),
    ]);

    let result = check_worker_git_commit_scope(&ps);
    assert!(
        result.is_none(),
        "feature/* branch must be allowed, got: {result:?}"
    );
}

#[test]
fn cwd_inside_worktree_detached_head_denied() {
    let tmp = make_git_repo();
    let p = tmp.path();

    // Detach HEAD by checking out the commit SHA directly
    let head_out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(p)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
    crate::bounded_process::Command::new("git")
        .args(["checkout", "--detach", &sha])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[("CAS_CLONE_PATH", Some(&ps)), ("CAS_AGENT_NAME", Some("worker{a,b}!e"))]);

    let result = check_worker_git_commit_scope(&ps);
    assert!(
        result.is_some(),
        "detached HEAD must be denied, got: {result:?}"
    );
    let msg = result.unwrap();
    // pin: detached-head switch advice quotes the worker ref.
    assert!(msg.contains("git switch 'factory/worker{a,b}!e'"), "{msg}");
    assert!(msg.contains("WORKER COMMIT GUARD"));
    assert!(msg.contains("detached"));
}

#[test]
fn detached_bisect_checkout_is_navigation_but_commit_is_refused_cas_f600() {
    let mut env = TestEnvGuard::temp_home();
    let repo = make_git_repo();
    let path = repo.path().to_string_lossy().to_string();
    let git = |args: &[&str]| crate::bounded_process::Command::new("git")
        .args(args).current_dir(repo.path()).output().unwrap();
    let head = git(&["rev-parse", "HEAD"]);
    let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
    assert!(git(&["branch", "factory/bisect-worker"]).status.success());
    assert!(git(&["remote", "add", "origin", "."]).status.success());
    assert!(git(&["remote", "add", "other", "."]).status.success());
    assert!(git(&["config", "checkout.defaultRemote", "origin"]).status.success());
    assert!(git(&["update-ref", "refs/remotes/origin/guessable", &sha]).status.success());
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_CLONE_PATH", &path);
    env.set("CAS_AGENT_NAME", "bisect-worker");

    // One row per HEAD-moving form (and per ref-rewrite/path control).
    // Execute allowed rows against Git too: these navigate the existing
    // commit graph, rather than merely looking like navigation to us.
    let cases: &[(&[&str], bool)] = &[
        (&["checkout", "factory/bisect-worker"], true),
        (&["checkout", "-"], true),
        (&["checkout", "@{-1}"], true),
        (&["checkout", "TIP"], true),
        (&["checkout", "TIP", "--"], true),
        (&["checkout", "--detach", "TIP"], true),
        (&["checkout", "-d", "TIP"], true),
        (&["checkout", "--detach"], true),
        (&["checkout", "-qd", "TIP"], true),
        (&["checkout", "-b", "NEW", "TIP"], true),
        (&["checkout", "-bNEW", "TIP"], true),
        (&["checkout", "-qbNEW", "TIP"], true),
        (&["checkout", "--orphan", "NEW", "TIP"], true),
        (&["checkout", "--orphan=NEW", "TIP"], true),
        (&["checkout", "--track", "-b", "NEW", "main"], true),
        (&["checkout", "-t", "-bNEW", "main"], true),
        (&["checkout", "--conflict", "merge", "factory/bisect-worker"], true),
        (&["checkout", "guessable"], true),
        (&["checkout", "--guess", "NEW"], true),
        (&["checkout", "-t", "origin/NEW"], true),
        (&["checkout", "--track=direct", "origin/NEW"], true),
        (&["-C", "REPO", "checkout", "factory/bisect-worker"], true),
        (&["--git-dir=REPO/.git", "--work-tree=REPO", "checkout", "factory/bisect-worker"], true),
        (&["switch", "factory/bisect-worker"], true),
        (&["switch", "-"], true),
        (&["switch", "@{-1}"], true),
        (&["switch", "-c", "NEW", "TIP"], true),
        (&["switch", "-cNEW", "TIP"], true),
        (&["switch", "-qcNEW", "TIP"], true),
        (&["switch", "--create", "NEW", "TIP"], true),
        (&["switch", "--create=NEW", "TIP"], true),
        (&["switch", "--detach", "TIP"], true),
        (&["switch", "-d", "TIP"], true),
        (&["switch", "--detach"], true),
        (&["switch", "--orphan", "NEW"], true),
        (&["switch", "--orphan=NEW"], true),
        (&["switch", "--guess", "NEW"], true),
        (&["switch", "--track", "-c", "NEW", "main"], true),
        (&["checkout", "-B", "main", "TIP"], false),
        (&["checkout", "-Bmain", "TIP"], false),
        (&["checkout", "-qBmain", "TIP"], false),
        (&["switch", "-C", "main", "TIP"], false),
        (&["switch", "-Cmain", "TIP"], false),
        (&["switch", "-qCmain", "TIP"], false),
        (&["switch", "--force-create", "main", "TIP"], false),
        (&["switch", "--force-create=main", "TIP"], false),
        (&["checkout", "f.txt"], false),
        (&["checkout", "--", "f.txt"], false),
        (&["checkout", "TIP", "f.txt"], false),
        (&["checkout", "TIP", "--", "--detach"], false),
        (&["checkout", "--patch", "TIP"], false),
        (&["checkout", "--pathspec-from-file=paths"], false),
        (&["checkout", "--pathspec-from-file", "paths"], false),
        (&["checkout", "--ours", "f.txt"], false),
        (&["checkout", "--theirs", "f.txt"], false),
        (&["checkout", "--detach", "--no-detach", "f.txt"], false),
        (&["checkout", "--no-guess", "NEW"], false),
        (&["commit", "-m", "forbidden"], false),
        (&["merge", "main"], false),
        (&["reset", "--hard", "TIP"], false),
    ];
    for (index, (words, allow)) in cases.iter().enumerate() {
        assert!(git(&["switch", "factory/bisect-worker"]).status.success());
        assert!(git(&["checkout", "--detach", &sha]).status.success());
        let new_branch = format!("factory/navigation-{index}");
        for remote in ["origin", "other"] {
            assert!(git(&["update-ref", &format!("refs/remotes/{remote}/{new_branch}"), &sha]).status.success());
        }
        let args: Vec<_> = words.iter().map(|word| word.replace("TIP", &sha)
            .replace("NEW", &new_branch).replace("REPO", &path)).collect();
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        let [command] = crate::worktree::GitOperations::git_remedies([refs.as_slice()]).unwrap();
        let output = handle_pre_tool_use(&hook_git_write_input(&path, &command), None).unwrap();
        let value = serde_json::to_value(output).unwrap();
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"] != "deny", *allow,
            "{command}: {value}");
        if *allow {
            let result = crate::bounded_process::Command::new("git").args(&args).current_dir(repo.path()).output().unwrap();
            assert!(result.status.success(), "{command}: {result:?}");
            // Orphan HEAD has no commit; every other transition keeps
            // this exact existing tip, and none adds a graph node.
            if !args.iter().any(|arg| arg.starts_with("--orphan")) {
                assert_eq!(String::from_utf8_lossy(&git(&["rev-parse", "HEAD"]).stdout).trim(), sha);
            }
        }
        assert_eq!(String::from_utf8_lossy(&git(&["rev-list", "--all", "--count"]).stdout).trim(), "1");
    }
    let outside = tempfile::tempdir().unwrap();
    let input = hook_git_write_input(&path, &format!("git -C '{}' checkout --detach {sha}", outside.path().display()));
    let value = serde_json::to_value(handle_pre_tool_use(&input, None).unwrap()).unwrap();
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    // GH #1860: the refusal names the checkout fix, not commit guidance.
    let reason = value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
    let [checkout, switch] = crate::worktree::GitOperations::shell_remedies([
        ("git", &["-C", path.as_str(), "checkout", "--detach", sha.as_str()][..]),
        ("git", &["switch", "factory/bisect-worker"][..]),
    ]).unwrap();
    assert!(reason.starts_with("WORKER_CHECKOUT_OUTSIDE_WORKTREE"), "{reason}");
    assert!(reason.contains(&checkout) && !reason.contains(&switch), "{reason}");
    // A revisionless path restore is a checkout too, not a commit.
    let outside_restore = hook_git_write_input(
        &path, &format!("git -C '{}' checkout -- tracked.rs", outside.path().display()));
    let value = serde_json::to_value(handle_pre_tool_use(&outside_restore, None).expect("handler ok")).unwrap();
    let reason = value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
    let [restore] = crate::worktree::GitOperations::shell_remedies([
        ("git", &["-C", path.as_str(), "checkout", "--", "tracked.rs"][..]),
    ]).unwrap();
    assert!(reason.starts_with("WORKER_CHECKOUT_OUTSIDE_WORKTREE"), "{reason}");
    assert!(reason.contains(&restore) && !reason.contains(&switch), "{reason}");
    let outside_commit = hook_git_write_input(
        &path, &format!("git -C '{}' commit -m outside", outside.path().display()));
    let value = serde_json::to_value(handle_pre_tool_use(&outside_commit, None).expect("handler ok")).unwrap();
    let reason = value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap_or_default();
    assert!(reason.contains(&switch) && !reason.starts_with("WORKER_CHECKOUT_OUTSIDE_WORKTREE"), "{reason}");
}

#[test]
fn paused_rebase_resolves_original_worker_branch_for_continuations() {
    let tmp = make_git_repo();
    let p = tmp.path();
    let branch = "factory/rebase-worker";

    let switch = crate::bounded_process::Command::new("git")
        .args(["switch", "-c", branch])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(switch.status.success());
    std::fs::write(p.join("f.txt"), "worker change").unwrap();
    for args in [vec!["add", "f.txt"], vec!["commit", "-m", "worker"]] {
        let output = crate::bounded_process::Command::new("git")
            .args(&args)
            .current_dir(p)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    let switch = crate::bounded_process::Command::new("git")
        .args(["switch", "main"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(switch.status.success());
    std::fs::write(p.join("f.txt"), "main change").unwrap();
    for args in [vec!["add", "f.txt"], vec!["commit", "-m", "main"]] {
        let output = crate::bounded_process::Command::new("git")
            .args(&args)
            .current_dir(p)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    let switch = crate::bounded_process::Command::new("git")
        .args(["switch", branch])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(switch.status.success());
    let rebase = crate::bounded_process::Command::new("git")
        .args(["rebase", "main"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(
        !rebase.status.success(),
        "fixture rebase must pause on a conflict: {rebase:?}"
    );

    let detached = get_branch_at_git_target(&GitCommandTarget::from_cwd(&p.to_string_lossy()));
    assert!(
        detached.is_none(),
        "rebase should detach HEAD: {detached:?}"
    );
    let rebase_branch =
        get_branch_at_rebase_git_target(&GitCommandTarget::from_cwd(&p.to_string_lossy()));
    assert_eq!(rebase_branch.as_deref(), Some(branch));

    let ps = p.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("rebase-worker")),
    ]);
    for command in ["git rebase --continue", "git cherry-pick --continue"] {
        assert!(
            check_worker_git_commit_scope_for_command(&ps, command).is_none(),
            "continuation should use the branch recorded by rebase metadata: {command}"
        );
    }
}

#[test]
fn cwd_inside_worktree_on_worker_branch_allowed() {
    let tmp = make_git_repo();
    let p = tmp.path();

    // Create and switch to factory/worker1 branch
    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "factory/worker1"])
        .current_dir(p)
        .output()
        .unwrap();

    let ps = p.to_string_lossy().to_string();
    // cas-30c6: factory/worker1 is allowed because this IS worker1.
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_CLONE_PATH", Some(&ps)),
        ("CAS_AGENT_NAME", Some("worker1")),
    ]);

    let result = check_worker_git_commit_scope(&ps);
    assert!(
        result.is_none(),
        "expected allow on factory/worker1 branch, got: {result:?}"
    );
}

/// GH #1752: preparing an isolated replay fixture creates no commit.
#[test]
fn isolated_replay_checkout_batch_is_not_a_commit_cas_7584() {
    let worktree = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let worktree_path = worktree.path().to_string_lossy().to_string();
    let replay = scratch.path().join("replay/cassy");
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(&worktree_path)),
        ("CAS_AGENT_NAME", Some("worker")),
    ]);
    let command = format!(
        "git clone --shared --no-checkout '{worktree_path}' '{replay}'\n\
             sqlite3 -readonly '{worktree_path}/.cas/cas.db' \".backup '{replay}/.cas/cas.db'\"\n\
             git -C '{replay}' remote set-url origin https://example.com/cassy.git\n\
             git -C '{replay}' checkout -b replay-at-release c7b1267a95b77b8ea8122566131b8cefe88da6ac",
        replay = replay.display(),
    );
    let input = hook_git_write_input(&worktree_path, &command);
    let output = handle_pre_tool_use(&input, None).expect("handler ok");
    let value = serde_json::to_value(output).unwrap();
    assert_ne!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "{value}"
    );
}

/// cas-93e8: a `cd` in the same shell command changes the repository
/// targeted by every following Git history mutation. The hook cwd alone
/// is not sufficient because a worker can leave its worktree with
/// `cd /primary/checkout && git commit`.
#[test]
fn explicit_cd_outside_worker_worktree_is_denied_for_history_writes_cas_93e8() {
    let parent = tempfile::tempdir().unwrap();
    let worktree = parent.path().join("worker");
    let outside = parent.path().join("primary");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let worktree_path = worktree.to_string_lossy().to_string();
    let outside_path = outside.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(worktree_path.as_str())),
        ("CAS_AGENT_NAME", Some("worker")),
    ]);

    for operation in [
        "git commit -m work",
        "git merge main",
        "git rebase main",
        "git reset --hard HEAD~1",
        "git checkout main",
        "git add -A",
    ] {
        let command = format!("cd '{outside_path}' && {operation}");
        assert!(
            check_worker_git_commit_scope_for_command(&worktree_path, &command).is_some()
        );
    }
    for options in [
        format!("-C '{outside_path}'"),
        format!("-C '{worktree_path}' -C '../primary'"),
    ] {
        let command = format!(
            "git -C '{outside_path}' remote set-url origin https://example.com/cassy.git; \
                 git -C '{outside_path}' checkout -b replay-at-release HEAD; \
                 git {options} commit -m work"
        );
        let targets = git_write_targets(&worktree_path, &command);
        assert_eq!(targets.len(), 1, "only the commit requires the history guard");
        assert_eq!(
            canonicalize_for_containment(targets[0].path_for_scope()),
            canonicalize_for_containment(&outside),
        );
        let input = hook_git_write_input(&worktree_path, &command);
        let output = handle_pre_tool_use(&input, None).expect("handler ok");
        let value = serde_json::to_value(output).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
    }
}

/// cas-93e8: an outside-worktree history mutation is denied through the
/// real PreToolUse handler and leaves an auditable workspace-contract
/// rejection event.
#[test]
fn outside_worktree_history_write_is_logged_by_pre_tool_cas_93e8() {
    let cas_root = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let worktree = parent.path().join("worker");
    let outside = parent.path().join("primary");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let worktree_path = worktree.to_string_lossy().to_string();
    let outside_path = outside.to_string_lossy().to_string();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", Some("worker")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_CLONE_PATH", Some(worktree_path.as_str())),
        ("CAS_AGENT_NAME", Some("worker{a,b}!e")),
        ("CAS_FACTORY_SESSION", Some("cas-93e8-pre-tool")),
    ]);

    let input = hook_git_write_input(
        &worktree_path,
        &format!("cd '{outside_path}' && git reset --hard HEAD~1"),
    );
    let output = handle_pre_tool_use(&input, Some(cas_root.path())).expect("handler ok");
    let value = serde_json::to_value(output).unwrap();
    // pin: outside-worktree remedy quotes the intended worker ref.
    assert!(value["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("git switch 'factory/worker{a,b}!e'"), "{value}");
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "outside-worktree history mutation must be denied: {value}"
    );

    let log_path = cas_root.path().join(format!(
        "logs/factory-session-{}.log",
        chrono::Utc::now().format("%Y-%m-%d")
    ));
    let log = std::fs::read_to_string(log_path).expect("git workspace refusal log");
    assert!(
        log.contains("workspace_contract_git_rejection")
            && log.contains(&outside_path)
            && log.contains("reset --hard"),
        "git workspace refusal must be durable and identify the operation/path: {log}"
    );
}

/// cas-7639: text the guard cannot read counts only when it names `git` itself.
#[test]
fn unreadable_text_needs_the_git_program_to_count() {
    for (command, counts) in [
        ("grep -r gitignore . | tail -n $((n+1))", false),
        ("find .git .github -type f | tail -n $((n+1))", false),
        ("tail -n $((n+1)) f; git commit -m x", true),
        ("tail -n $((n+1)) f; /usr/bin/git commit -m x", true),
        ("echo $((n+1)); printf 'x\\ngit commit' | bash", true),
    ] {
        assert_eq!(looks_like_git_write_op(command), counts, "{command}");
    }
}

#[test]
fn nested_shell_commit_scope_cas_4923e() {
    let mut env = TestEnvGuard::temp_home();
    let repo = make_git_repo();
    let linked = tempfile::tempdir().unwrap();
    add_linked_worktree(repo.path(), linked.path(), "factory/nested-worker");
    let repo_path = repo.path().display().to_string();
    let linked_path = linked.path().display().to_string();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "nested-worker");
    env.set("CAS_CLONE_PATH", &linked_path);

    let mut deep_command = format!("cd '{repo_path}'; git commit -m probe");
    for _ in 0..8 {
        deep_command = shell_words_as_command(&["sh".into(), "-c".into(), deep_command]);
    }
    let mut mismatches = Vec::new();
    for (command, denied) in [
        (format!("bash scripts/test-release.sh > '{linked_path}/shell.log' 2>&1"), false),
        ("sh scripts/test-release.sh --check > shell.log 2>&1".into(), false),
        // Script recognition must not bypass the later workspace-write guard.
        ("bash scripts/test-release.sh > /tmp/cas-6837.log 2>&1".into(), true),
        ("bash 'scripts/test release.sh' --flag -c 'git commit -m argument'".into(), false),
        ("bash scripts/test-release.sh".into(), false),
        // GH #2508 family: a stdin shell runs no visible git write.
        ("bash".into(), false),
        ("sh -s".into(), false),
        ("echo 'git commit -m probe' | bash".into(), true),
        (format!("cd '{repo_path}' && git commit --allow-empty -m probe"), true),
        (format!("bash -c 'cd \"{repo_path}\" && git commit --allow-empty -m probe'"), true),
        (format!("bash -c -- 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("sh -c 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("sh -c -- 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("zsh -c 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("eval 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("sh -c 'bash -c \"cd {repo_path} && git commit -m probe\"'"), true),
        (format!("eval 'cd \"{repo_path}\"'; git commit -m probe"), true),
        (format!("eval -- 'cd \"{repo_path}\"'; git commit -m probe"), true),
        (format!("cd '{repo_path}'; bash -c 'git commit -m probe'"), true),
        (deep_command, true),
        ("bash -c 'git commit -m work'".to_string(), false),
        ("bash -c -- 'git commit -m work'".to_string(), false),
        ("bash -l -c 'git commit -m work'".to_string(), false),
        ("bash -l -c -- 'git commit -m work'".to_string(), false),
        ("bash --login -c 'git commit -m work'".to_string(), false),
        ("bash --login -c -- 'git commit -m work'".to_string(), false),
        ("bash -c 'git commit -m work' -ec".to_string(), false),
        // The shell grammar reads option bundles and option values.
        ("bash -lc 'git commit -m work'".to_string(), false),
        ("bash -co nounset 'git commit -m work'".to_string(), false),
        ("bash -euo pipefail -c 'git commit -m work'".to_string(), false),
        ("bash -c +O extglob 'git commit -m work'".to_string(), false),
        (format!("bash -co nounset 'cd \"{repo_path}\" && git commit -m probe'"), true),
        (format!("bash -c 'cd \"$1\" && git commit -m probe' bash '{repo_path}'"), true),
        ("zsh -c -Z 'git commit -m work'".to_string(), true),
        ("bash -c -o".to_string(), true),
        ("bash -c --".to_string(), true),
        (format!("bash -c 'cd \"{repo_path}\"'; git commit -m work"), false),
        // GH #2499, #2512: subshell `cd` and `cd -` are shell scoping.
        (format!("d='{repo_path}'; (cd \"$d\" && true) && git commit -m work"), false),
        (format!("cd '{repo_path}' && git status; cd - >/dev/null && git commit -m work"), false),
        (format!("cd '{repo_path}' && (cd '{linked_path}') && git commit -m probe"), true),
        (format!("cd '{linked_path}'; cd '{repo_path}'; cd - >/dev/null; cd - >/dev/null; git commit -m probe"), true),
        (format!("pushd '{repo_path}' >/dev/null; git commit -m probe"), true),
        (format!("env -C '{repo_path}' git commit -m probe"), true),
        // A variable executable is classified by its bound value. cas-9bae:
        // a value that is not a path may name a builtin, so it stays unresolved.
        (format!("bash -c '\"$1\" -C {repo_path} commit -m probe' bash git"), true),
        (format!("G=git; $G -C '{repo_path}' commit -m probe"), true),
        ("G=git; $G commit -m work".to_string(), true),
        ("G=/usr/bin/git; \"$G\" commit -m work".to_string(), false),
        (format!("cd '{repo_path}'; sh -c 'cd \"{linked_path}\" && git commit -m work'"), false),
        // The merged directory resolver also applies inside shell payloads.
        (format!("bash -c 'W=\"{linked_path}\"; cd \"$W\"; git commit -m work'"), false),
        ("bash -c 'cd \"$TASK_WORKTREE_UNSET\"; git commit -m work'".into(), true),
        ("eval 'cd \"$TASK_WORKTREE_UNSET\"'; git commit -m work".into(), true),
        // cas-17a5 and GH #1814: literal heredoc bodies are data even
        // when another heredoc in the command expands.
        ("python3 - <<'PY'\nCommand::new(\"nohup\")\n.arg(\"bash\")\nPY\ncat <<EOF\nok\nEOF".into(), false),
        ("python3 - <<'PY'\nprint(1)\nPY\ncat > notes.md <<MD\nwhile read -r l; do sudo bash -lc \"$l\"; done\nMD".into(), false),
        // A substitution runs its command; its scope is still checked.
        (format!("echo \"$(cd '{repo_path}' && git commit -m probe)\""), true),
    ] {
        let input = hook_git_write_input(&linked_path, &command);
        let output = handle_pre_tool_use(&input, None).expect("pre-tool hook");
        let value = serde_json::to_value(output).unwrap();
        if (value["hookSpecificOutput"]["permissionDecision"] == "deny") != denied {
            mismatches.push(format!("{command}: expected denied={denied}: {value}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn shell_syntax_checks_preserve_worker_scope_cas_93e0() {
    let mut env = TestEnvGuard::temp_home();
    let repo = make_git_repo();
    let linked = tempfile::tempdir().unwrap();
    add_linked_worktree(repo.path(), linked.path(), "factory/syntax-worker");
    let repo_path = repo.path().display().to_string();
    let linked_path = linked.path().display().to_string();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "syntax-worker");
    env.set("CAS_CLONE_PATH", &linked_path);
    std::fs::create_dir_all(linked.path().join("scripts")).unwrap();
    for script in ["release.sh", "test-release.sh"] {
        std::fs::write(linked.path().join("scripts").join(script), "# before\n").unwrap();
    }

    let owned_edit = "python3 - <<'PY'\nfrom pathlib import Path\np = Path('scripts/release.sh')\np.write_text(p.read_text().replace('# before', '# after'))\nPY\n";

    for (command, denied) in [
        (format!("bash -n {{+n,-c,'cd \"{repo_path}\"; git commit -m probe'}}"), true),
        (format!("bash -n < scripts/release.sh +n -c 'cd \"{repo_path}\"; git commit -m probe'"), true),
        ("bash -n scripts/release.sh scripts/fast-rows-pre-push.sh".into(), false),
        ("bash -n ./scripts/release-v1.sh".into(), false),
        ("bash --noexec scripts/release.sh".into(), false),
        ("bash -n --noexec -n scripts/release.sh".into(), false),
        ("sh -n scripts/release.sh".into(), false),
        // GH #1885/#1816: syntax validation is not shell execution.
        ("bash -n host/disk-guard/disk-guard.sh && shellcheck host/disk-guard/disk-guard.sh && plutil -lint host/disk-guard/com.prowl.disk-guard.plist".into(), false),
        // GH #1909: another statement's owned edit/redirection must not
        // make a following raw, unredirected syntax check indeterminate.
        (format!("{owned_edit}bash -n scripts/release.sh scripts/test-release.sh\ngit status --short\ngit log -1 --oneline"), false),
        (format!("{owned_edit}bash -c 'cd \"{repo_path}\"; git commit -m probe'"), true),
        (format!("python3 - <<'PY'\nfrom pathlib import Path\nPath('{repo_path}/f.txt').write_text('outside')\nPY\nbash -n scripts/release.sh"), true),
        // A script operand is opaque like `bash script.sh`; words after it
        // are its arguments. An expansion could still become options.
        ("bash -l -n 'scripts/release check.sh' +n -c ':'".into(), false),
        ("bash -n < scripts/release.sh".into(), false),
        ("bash -n $VAR".into(), true),
        ("bash -n scripts/*.sh".into(), true),
        ("bash -n ~/x".into(), true),
        ("bash -n scripts/release.sh > /tmp/cas-93e0.log 2>&1".into(), true),
        (format!("bash -n scripts/release.sh; git -C '{repo_path}' commit -m probe"), true),
        (format!("bash -n +n -c 'cd \"{repo_path}\"; git commit -m probe'"), true),
        (format!("bash +n -c 'cd \"{repo_path}\"; git commit -m probe'"), true),
        (format!("bash -c 'cd \"{repo_path}\"; git commit -m probe' -n"), true),
    ] {
        let input = hook_git_write_input(&linked_path, &command);
        let output = handle_pre_tool_use(&input, None).expect("pre-tool hook");
        let value = serde_json::to_value(output).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"] == "deny",
            denied,
            "{command}: {value}",
        );
    }
}

// ── Integration: handle_pre_tool_use for Bash git commit ─────────────
