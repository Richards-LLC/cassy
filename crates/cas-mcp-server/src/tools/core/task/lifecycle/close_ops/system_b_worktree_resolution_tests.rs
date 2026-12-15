//! cas-4b3f (AC a, root cause): `resolve_worker_worktree_path` only ever
//! consulted System A (`task.worktree_id`, epic-only, gated behind a
//! config flag that's disabled by default). Every real single-task
//! factory worker is isolated via System B
//! (`spawn_workers isolate=true`, `<cas_root>/worktrees/<assignee>`),
//! which was never checked — so cas-895d/cas-490f/cas-762e/cas-ee2b all
//! silently no-opped for the overwhelmingly common case. These tests
//! cover the pure resolution helper directly; the full close-path wiring
//! is covered by the `mcp_tools_test` integration tests.
use super::*;
use crate::bounded_process::Command;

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

fn pinned_repo_context_with_remote(
    dir: &std::path::Path,
) -> crate::mcp::tools::core::task::repo_context::RepoContext {
    git(dir, &["init", "-q", "-b", "main"]);
    git(
        dir,
        &["remote", "add", "origin", "git@github.com:pippenz/cas.git"],
    );
    std::fs::create_dir(dir.join(".cas")).unwrap();
    std::fs::write(
        dir.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"cas-src\"\n",
    )
    .unwrap();
    crate::mcp::tools::core::task::repo_context::resolve_path_context(dir, "main")
        .expect("pinned repository context")
}

#[test]
fn pre_close_hook_accepts_remote_target_for_project_pinned_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let actual = pinned_repo_context_with_remote(dir.path());
    assert_eq!(actual.repo_selector, "project:cas-src");
    let expected = crate::mcp::tools::core::task::repo_context::RepoContext {
        repo_selector: "remote:github.com/pippenz/cas".to_string(),
        repo_root: actual.repo_root.clone(),
        git_common_dir: actual.git_common_dir.clone(),
        target_branch: "main".to_string(),
    };

    validate_pre_close_worktree(dir.path(), &expected, None)
        .expect("a remote-form target must validate against its pinned checkout");
}

#[test]
fn pre_close_hook_rejects_a_foreign_remote_target() {
    let dir = tempfile::tempdir().unwrap();
    let actual = pinned_repo_context_with_remote(dir.path());
    let expected = crate::mcp::tools::core::task::repo_context::RepoContext {
        repo_selector: "remote:github.com/someone/other".to_string(),
        repo_root: actual.repo_root.clone(),
        git_common_dir: actual.git_common_dir.clone(),
        target_branch: "main".to_string(),
    };

    let error = validate_pre_close_worktree(dir.path(), &expected, None)
        .expect_err("a foreign remote must remain rejected");

    assert!(error.contains("remote:github.com/someone/other"));
    assert!(error.contains("project:cas-src"));
}

#[test]
fn resolves_when_system_b_worktree_exists() {
    let cas_root = tempfile::tempdir().unwrap();
    let wt_path = cas_root.path().join("worktrees").join("worker-1");
    std::fs::create_dir_all(&wt_path).unwrap();
    git(&wt_path, &["init", "-q", "-b", "factory/worker-1"]);

    let resolved = resolve_system_b_worktree_path(cas_root.path(), "worker-1");
    assert_eq!(resolved, Some(wt_path));
}

#[test]
fn returns_none_when_no_worktree_directory_exists() {
    let cas_root = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_system_b_worktree_path(cas_root.path(), "nobody"),
        None,
        "a genuinely non-isolated task (no directory at all) must not resolve"
    );
}

/// cas-43d2: a close whose worker has no worktree runs its gates in the
/// project root, and the log says so.
#[test]
fn missing_worker_worktree_logs_the_project_root_fallback_cas_43d2() {
    let cas_root = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(cas_root.path().join(".cas"), None, None);
    let mut task = cas_types::Task::new("cas-43d2".into(), "close".into());
    task.assignee = Some("gone-worker".into());
    let log = tempfile::tempfile().unwrap();
    let capture = log.try_clone().unwrap();
    let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
        .with_writer(move || capture.try_clone().unwrap()).finish();
    let resolved = tracing::subscriber::with_default(subscriber, || {
        core.resolve_worker_worktree_path(&task, None)
    });
    assert_eq!(resolved, Ok(None));
    use std::io::{Read, Seek};
    let mut log = log;
    log.rewind().unwrap();
    let mut text = String::new();
    log.read_to_string(&mut text).unwrap();
    assert!(text.contains("fall back to the project root") && text.contains("gone-worker"), "{text}");
}

#[test]
fn returns_none_for_directory_without_dot_git() {
    // Guards against treating an arbitrary stray directory under
    // `worktrees/` (not actually a git worktree) as resolvable.
    let cas_root = tempfile::tempdir().unwrap();
    let stray = cas_root.path().join("worktrees").join("not-a-worktree");
    std::fs::create_dir_all(&stray).unwrap();
    assert_eq!(
        resolve_system_b_worktree_path(cas_root.path(), "not-a-worktree"),
        None
    );
}

// --- cas-cf64 (P3): path-traversal hardening ----------------------------

#[test]
fn path_traversal_assignee_does_not_escape_worktrees_dir() {
    // Without sanitization, `cas_root.join("worktrees").join("../..")`
    // resolves to `cas_root`'s PARENT — in production that's the MAIN
    // repo checkout root (cas_root = <repo>/.cas), which has its own
    // `.git`. Reintroduces the cas-895d "reject every close on
    // unrelated dirty state" bug (`resolve_system_b_worktree_path`
    // would return the main worktree instead of `None`).
    let sandbox = tempfile::tempdir().unwrap();
    let fake_repo_root = sandbox.path().join("myrepo");
    let cas_root = fake_repo_root.join(".cas");
    // The intermediate `worktrees/` directory must actually exist on
    // disk for `..` traversal through it to resolve at all (the OS
    // resolves `..` against the real directory tree, not lexically) —
    // without this the malicious path would ENOENT regardless of
    // sanitization, silently defeating the test.
    std::fs::create_dir_all(cas_root.join("worktrees")).unwrap();
    // The "main repo checkout" decoy: `.git` at `cas_root`'s parent —
    // exactly where `worktrees/../..` would land.
    std::fs::create_dir_all(fake_repo_root.join(".git")).unwrap();

    // The realistic attack shape: exactly 2 levels up from
    // `<cas_root>/worktrees` lands on `<cas_root>`'s parent — the main
    // repo root in production. This is the one that would actually
    // reach the planted decoy `.git` above if unsanitized.
    assert_eq!(
        resolve_system_b_worktree_path(&cas_root, "../.."),
        None,
        "\"../..\" must not escape to the main repo checkout"
    );

    // Other traversal/separator shapes must also be rejected outright
    // (none of these coincidentally land on a `.git`-bearing directory
    // in this fixture, but they must still be refused at the
    // validation layer, not merely "happen to fail" the existence check).
    for malicious in ["..", "../victim", "a/../../escape"] {
        assert_eq!(
            resolve_system_b_worktree_path(&cas_root, malicious),
            None,
            "traversal-shaped assignee {malicious:?} must not resolve"
        );
    }
}

#[test]
fn plain_assignee_names_with_hyphens_and_digits_still_resolve() {
    // Sanity: the sanitization must not be so strict it breaks normal
    // agent-name conventions (e.g. "adjective-noun-42").
    let cas_root = tempfile::tempdir().unwrap();
    let wt_path = cas_root.path().join("worktrees").join("quiet-tiger-24");
    std::fs::create_dir_all(&wt_path).unwrap();
    git(&wt_path, &["init", "-q", "-b", "factory/quiet-tiger-24"]);

    assert_eq!(
        resolve_system_b_worktree_path(cas_root.path(), "quiet-tiger-24"),
        Some(wt_path)
    );
}

// --- cas-cf64 (P3): configurable worktree_base_path ---------------------

#[test]
fn honors_configured_worktree_base_path_override() {
    // Use an ABSOLUTE base_path override (the code's `base.starts_with('/')`
    // branch) so the expected resolved location is unambiguous — the
    // relative form additionally resolves `{project}` against the repo
    // root's PARENT, which is exercised separately by
    // `WorktreeManager`'s own tests; here we're only proving that a
    // configured override is consulted at all instead of being
    // silently ignored.
    let sandbox = tempfile::tempdir().unwrap();
    let repo_root = sandbox.path().join("myrepo");
    std::fs::create_dir_all(&repo_root).unwrap();
    let cas_root = repo_root.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();

    let override_base = sandbox.path().join("elsewhere-worktrees");
    std::fs::write(
        cas_root.join("config.toml"),
        format!(
            "[worktrees]\nbase_path = \"{}\"\n",
            override_base.to_str().unwrap().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    // The configured location: NOT under `.cas/worktrees` at all.
    let configured_wt_path = override_base.join("worker-1");
    std::fs::create_dir_all(&configured_wt_path).unwrap();
    git(
        &configured_wt_path,
        &["init", "-q", "-b", "factory/worker-1"],
    );

    assert_eq!(
        resolve_system_b_worktree_path(&cas_root, "worker-1"),
        Some(configured_wt_path.clone()),
        "a configured base_path override must be honored, not silently \
             ignored in favor of the hardcoded <cas_root>/worktrees default"
    );

    // The OLD hardcoded default location must NOT be preferred, proving
    // the override actually took effect rather than the check passing
    // by coincidence.
    let default_wt_path = cas_root.join("worktrees").join("worker-1");
    std::fs::create_dir_all(&default_wt_path).unwrap();
    git(&default_wt_path, &["init", "-q", "-b", "factory/worker-1"]);
    assert_eq!(
        resolve_system_b_worktree_path(&cas_root, "worker-1"),
        Some(configured_wt_path),
        "with an override configured, the default path must be ignored \
             even when something happens to exist there too"
    );
}

#[test]
fn no_config_falls_back_to_default_worktrees_path_unchanged() {
    // No `.cas/config.toml` at all — must behave exactly as before
    // cas-cf64 (simple `<cas_root>/worktrees/<assignee>`).
    let cas_root = tempfile::tempdir().unwrap();
    let wt_path = cas_root.path().join("worktrees").join("worker-1");
    std::fs::create_dir_all(&wt_path).unwrap();
    git(&wt_path, &["init", "-q", "-b", "factory/worker-1"]);

    assert_eq!(
        resolve_system_b_worktree_path(cas_root.path(), "worker-1"),
        Some(wt_path)
    );
}

// --- cas-cf64 follow-up: cross-validate against
// WorktreeManager::worktree_path_for_worker() (hv-skill's cas-0938) ----
//
// cas-0938 (worktree_ops.rs, a different file/task) switched ITS
// System-B path resolution to call
// `WorktreeManager::worktree_path_for_worker()` directly rather than a
// parallel formula, and flagged this module's
// `resolve_system_b_worktree_path` as now-inconsistent. Reusing that
// method here directly is architecturally awkward: `WorktreeManager::new`
// requires a REAL git repository at the resolved root
// (`GitOperations::detect_repo_root`) and does a live
// `git --version`-style availability probe — both wrong for a "gate"
// helper that must degrade gracefully on arbitrary/test paths, and it
// would force every existing lightweight unit test in this module
// (which use a bare tempdir as `cas_root`, not a real nested repo) to
// grow a full fake repository. Per the supervisor's explicit fallback
// ("if a shared helper is awkward... match its base_path resolution
// exactly"), `system_b_worktree_base` re-derives the SAME formula
// (`{project}` substitution, absolute-vs-relative-to-repo-root's-
// parent) instead of calling the method. This test proves that
// decision empirically: constructs a REAL `WorktreeManager` against
// the same config and asserts both resolvers agree, for both the
// default and a configured override — not just by code inspection.
#[test]
fn agrees_with_worktree_manager_worktree_path_for_worker_default() {
    let sandbox = tempfile::tempdir().unwrap();
    let repo_root = sandbox.path().canonicalize().unwrap().join("myrepo");
    std::fs::create_dir_all(&repo_root).unwrap();
    git(&repo_root, &["init", "-q", "-b", "main"]);
    let cas_root = repo_root.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();

    let wt_config = crate::worktree::WorktreeConfig {
        enabled: true,
        base_path: DEFAULT_WORKTREE_BASE_PATH_TEMPLATE.to_string(),
        branch_prefix: "cas/".to_string(),
        auto_merge: false,
        cleanup_on_close: true,
        promote_entries_on_merge: true,
    };
    let manager = crate::worktree::WorktreeManager::new(&repo_root, wt_config)
        .expect("manager should construct against a real repo");

    assert_eq!(
        system_b_worktree_base(&cas_root),
        manager.worktree_root(),
        "default base_path must resolve to the SAME location as \
             WorktreeManager::worktree_root() (which worktree_path_for_worker \
             joins the assignee onto)"
    );
}

#[test]
fn agrees_with_worktree_manager_worktree_path_for_worker_configured_override() {
    let sandbox = tempfile::tempdir().unwrap();
    let repo_root = sandbox.path().canonicalize().unwrap().join("myrepo");
    std::fs::create_dir_all(&repo_root).unwrap();
    git(&repo_root, &["init", "-q", "-b", "main"]);
    let cas_root = repo_root.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();

    let override_template = "../{project}-worktrees".to_string();
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[worktrees]\nbase_path = \"{override_template}\"\n"),
    )
    .unwrap();

    let wt_config = crate::worktree::WorktreeConfig {
        enabled: true,
        base_path: override_template,
        branch_prefix: "cas/".to_string(),
        auto_merge: false,
        cleanup_on_close: true,
        promote_entries_on_merge: true,
    };
    let manager = crate::worktree::WorktreeManager::new(&repo_root, wt_config)
        .expect("manager should construct against a real repo");

    assert_eq!(
        system_b_worktree_base(&cas_root),
        manager.worktree_root(),
        "a configured base_path override must resolve to the SAME \
             location via both resolvers — this is the exact drift \
             hv-skill's cas-0938 flagged"
    );
}
