use crate::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use super::*;

// ── Worker pre-commit hook tests (cas-bea2, LAYER 2) ─────────────────

fn make_git_repo_for_hook_test() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "t@t.com"],
        vec!["config", "user.name", "T"],
    ] {
        crate::bounded_process::Command::new("git")
            .args(&args)
            .current_dir(p)
            .output()
            .unwrap();
    }
    std::fs::write(p.join("f.txt"), "x").unwrap();
    for args in [vec!["add", "."], vec!["commit", "-m", "init"]] {
        crate::bounded_process::Command::new("git")
            .args(&args)
            .current_dir(p)
            .output()
            .unwrap();
    }
    tmp
}

fn make_parked_delivery_push_fixture() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let repo_tmp = make_git_repo_for_hook_test();
    let repo = repo_tmp.path();
    let worker_tmp = tempfile::tempdir().expect("worker worktree parent");
    let worker = worker_tmp.path().join("worker");
    let remote_tmp = tempfile::tempdir().expect("remote tempdir");
    let remote = remote_tmp.path().join("origin.git");
    let cas_root = tempfile::tempdir().expect("isolated CAS root");
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output
    };
    git(remote_tmp.path(), &["init", "--bare", "-q", remote.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", remote.to_str().unwrap()]);
    let initial_main = crate::bounded_process::Command::new("git")
        .args(["push", "-q", "-u", "origin", "main"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(initial_main.status.success(), "initial main push: {}", String::from_utf8_lossy(&initial_main.stderr));
    git(repo, &["worktree", "add", "-q", "-b", "factory/w", worker.to_str().unwrap(), "main"]);
    std::fs::write(worker.join("delivery.txt"), "parked delivery\n").unwrap();
    git(&worker, &["add", "delivery.txt"]);
    git(&worker, &["commit", "-q", "-m", "feat(cas-a0a0): parked delivery"]);
    let initial = crate::bounded_process::Command::new("git")
        .args(["push", "-q", "-u", "origin", "factory/w"])
        .env("CAS_AGENT_NAME", "w")
        .env("CAS_ROOT", cas_root.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&worker)
        .output()
        .unwrap();
    assert!(initial.status.success(), "initial push: {}", String::from_utf8_lossy(&initial.stderr));
    std::fs::write(repo.join("target.txt"), "target update\n").unwrap();
    git(repo, &["add", "target.txt"]);
    git(repo, &["commit", "-q", "-m", "feat(cas-b0b0): target update"]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(&worker, &["fetch", "-q", "origin"]);
    TeamsManager::install_worker_pre_commit_hook(&worker).expect("install worker push hook");
    (repo_tmp, worker_tmp, remote_tmp, cas_root)
}

/// `WORKER_PRE_COMMIT_HOOK` must contain the guard marker so the idempotent
/// install check recognises an already-installed hook.
// app-test #[test]
pub fn worker_pre_commit_hook_content_has_marker() {
    assert!(
        TeamsManager::WORKER_PRE_COMMIT_HOOK.contains("Cassy factory worker guard"),
        "hook content must contain the guard marker for idempotent install"
    );
}

/// `WORKER_PRE_COMMIT_HOOK` must start with `#!/bin/sh` (shell-form).
/// Exec-form hooks (`#!/usr/bin/env cas`) trip /doctor on every CC version.
// app-test #[test]
pub fn worker_pre_commit_hook_is_shell_form() {
    assert!(
        TeamsManager::WORKER_PRE_COMMIT_HOOK.starts_with("#!/bin/sh"),
        "pre-commit hook must use shell-form (#!/bin/sh)"
    );
}

// app-test #[test]
pub fn worker_pre_push_hook_records_refused_pushes_for_worker_activity() {
    assert!(
        TeamsManager::WORKER_PRE_PUSH_HOOK.contains("cas hook WorkerPushRejected"),
        "pre-push refusals must emit a worker-activity incident"
    );
}

/// After installation, the pre-commit hook file must exist and be executable.
// app-test #[test]
pub fn install_worker_pre_commit_hook_creates_executable_hook() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    TeamsManager::install_worker_pre_commit_hook(p)
        .expect("install should succeed");

    // git rev-parse --git-path hooks may return a relative path (.git/hooks)
    // for plain repos; resolve against p to get the absolute location.
    let output = crate::bounded_process::Command::new("git")
        .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
        .output()
        .unwrap();
    let hooks_raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let hooks_dir = {
        let rp = std::path::Path::new(&hooks_raw);
        if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
    };
    let hook_path = hooks_dir.join("pre-commit");

    assert!(hook_path.exists(), "pre-commit hook must be created at {hook_path:?}");
    let perms = std::fs::metadata(&hook_path).unwrap().permissions();
    assert!(
        perms.mode() & 0o111 != 0,
        "pre-commit hook must be executable"
    );
}

// app-test #[test]
pub fn installed_hook_blocks_commit_on_non_factory_branch() {
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    TeamsManager::install_worker_pre_commit_hook(p)
        .expect("install should succeed");

    std::fs::write(p.join("new.txt"), "change").unwrap();
    TeamsManager::run_git_ok(p, &["add", "new.txt"]).unwrap();

    for checkout in [
        ["checkout", "--quiet", "main"],
        ["checkout", "--detach", "HEAD"],
    ] {
        TeamsManager::run_git_ok(p, &checkout).unwrap();
        let result = crate::bounded_process::Command::new("git")
            .args(["commit", "-m", "fixture commit"])
            .env("CAS_AGENT_ROLE", "worker")
            .env("CAS_AGENT_NAME", "test-worker")
            .current_dir(p)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{checkout:?}: {result:?}");
        assert!(crate::gates::codes_in(&stderr).contains(&"H-39"), "{stderr}");
    }
}

/// Running `git commit` on a factory branch must succeed (hook allows it).
// app-test #[test]
pub fn installed_hook_allows_commit_on_worker_branch() {
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    // Create and switch to factory/test-worker
    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "factory/test-worker"])
        .current_dir(p)
        .output()
        .unwrap();

    TeamsManager::install_worker_pre_commit_hook(p)
        .expect("install should succeed");

    std::fs::write(p.join("wip.txt"), "work").unwrap();
    crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(p)
        .output()
        .unwrap();

    let result = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "wip on worker branch"])
        .env("CAS_AGENT_NAME", "test-worker")
        .current_dir(p)
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "git commit on factory/test-worker should be allowed; stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Running `git commit` on an epic branch must exit non-zero (regression guard:
/// epic/* used to bypass the denylist; the allowlist must close that gap).
// app-test #[test]
pub fn installed_hook_blocks_commit_on_epic_branch() {
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    // Switch to an epic branch before installing hook
    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "epic/cas-073f"])
        .current_dir(p)
        .output()
        .unwrap();

    TeamsManager::install_worker_pre_commit_hook(p)
        .expect("install should succeed");

    std::fs::write(p.join("epic.txt"), "leak").unwrap();
    crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(p)
        .output()
        .unwrap();

    let result = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "should be blocked on epic branch"])
        .current_dir(p)
        .output()
        .unwrap();

    assert!(
        !result.status.success(),
        "git commit on epic/cas-073f should be blocked; exit code: {:?}",
        result.status.code()
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
}

/// Installing the hook twice must be idempotent (second install is a no-op).
// app-test #[test]
pub fn install_worker_pre_commit_hook_is_idempotent() {
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    TeamsManager::install_worker_pre_commit_hook(p).expect("first install");
    TeamsManager::install_worker_pre_commit_hook(p).expect("second install must not fail");

    // Should still have exactly one copy of the guard marker
    let output = crate::bounded_process::Command::new("git")
        .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
        .output()
        .unwrap();
    let hooks_raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let hooks_dir = {
        let rp = std::path::Path::new(&hooks_raw);
        if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
    };
    let content = std::fs::read_to_string(hooks_dir.join("pre-commit")).unwrap();
    let count = content.matches("Cassy factory worker guard").count();
    assert_eq!(
        count, 1,
        "guard marker must appear exactly once after two installs; found {count} occurrences"
    );
}

/// When an existing pre-commit hook is present, our guard must be appended
/// without clobbering the original.
///
/// Note (cas-2491): the guard now lives in a worktree-private hooks dir
/// scoped via `core.hooksPath`, not the original (pre-scoping) location —
/// so this test pre-creates the "project's" hook at the location that was
/// effective *before* install runs, then re-resolves `--git-path hooks`
/// *after* install to find where the merged hook actually landed. The
/// original file at its original path is left untouched (that's the
/// point — it's a separate project hook, not overwritten in place).
// app-test #[test]
pub fn install_worker_pre_commit_hook_appends_to_existing_hook() {
    let tmp = make_git_repo_for_hook_test();
    let p = tmp.path();

    // Pre-install a custom hook at the location that's effective before
    // our install call scopes core.hooksPath elsewhere.
    let pre_output = crate::bounded_process::Command::new("git")
        .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
        .output()
        .unwrap();
    let pre_hooks_raw = String::from_utf8_lossy(&pre_output.stdout).trim().to_string();
    let pre_hooks_dir = {
        let rp = std::path::Path::new(&pre_hooks_raw);
        if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
    };
    std::fs::create_dir_all(&pre_hooks_dir).unwrap();
    let existing_content = "#!/bin/sh\n# My existing hook\nexit 0\n";
    let original_hook_path = pre_hooks_dir.join("pre-commit");
    std::fs::write(&original_hook_path, existing_content).unwrap();

    TeamsManager::install_worker_pre_commit_hook(p).expect("install with existing hook");

    // Re-resolve --git-path hooks now that core.hooksPath is scoped to
    // our private dir; that's where the merged (original + guard) hook
    // must have landed.
    let post_output = crate::bounded_process::Command::new("git")
        .args(["-C", &p.to_string_lossy(), "rev-parse", "--git-path", "hooks"])
        .output()
        .unwrap();
    let post_hooks_raw = String::from_utf8_lossy(&post_output.stdout).trim().to_string();
    let post_hooks_dir = {
        let rp = std::path::Path::new(&post_hooks_raw);
        if rp.is_absolute() { rp.to_path_buf() } else { p.join(rp) }
    };
    let effective_hook_path = post_hooks_dir.join("pre-commit");
    assert_ne!(
        effective_hook_path, original_hook_path,
        "the guard must scope to a NEW private hooks dir, not the original project one"
    );

    let final_content = std::fs::read_to_string(&effective_hook_path).unwrap();
    assert!(
        final_content.contains("My existing hook"),
        "existing hook content must be preserved in the merged hook"
    );
    assert!(
        final_content.contains("Cassy factory worker guard"),
        "guard marker must be appended"
    );
}

/// Regression test for cas-2491: "Factory pre-commit guard is left
/// installed in the MAIN repo and blocks the owner's own commits".
///
/// Before the fix, `install_worker_pre_commit_hook` wrote into whatever
/// `git rev-parse --git-path hooks` reported — which, for a *linked*
/// worktree, is the single hooks dir SHARED with the main checkout (and
/// every other worktree). Installing the guard for an isolated worker's
/// worktree therefore also installed it for `main`, and nothing ever
/// uninstalls it (there is no factory-shutdown teardown path for this
/// hook at all — confirmed by repo search), so it strands the owner's
/// repo the moment factory exits, cleanly or via `kill -9`.
///
/// This test exercises a REAL linked worktree (not just a plain repo
/// standing in for one, as the other tests above do) to prove:
///   AC1: installing the guard in the worker's worktree does not block a
///        commit on `main` in the primary checkout — with no teardown
///        call of any kind, simulating both a clean factory exit and an
///        abrupt crash (both leave the guard installed; the fix means
///        that no longer matters because it's scoped, not torn down).
///   AC2: the guard still blocks a worker committing off its
///        `factory/<name>` branch inside that same worker worktree.
// app-test #[test]
pub fn install_worker_pre_commit_hook_does_not_leak_into_main_checkout() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();

    // Create a linked worktree on a factory branch, exactly as the
    // daemon does for isolated workers (see app/mod.rs spawn_prep).
    let wt_path = repo
        .parent()
        .unwrap()
        .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
    let add_out = crate::bounded_process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/test-worker",
            &wt_path.to_string_lossy(),
            "main",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        add_out.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    TeamsManager::install_worker_pre_commit_hook(&wt_path)
        .expect("install into worker worktree should succeed");

    // cas-31d0: go-git (Antigravity's git watcher) refuses to open a repo
    // with extensions.worktreeConfig, so the scoping must not need it.
    let extensions = crate::bounded_process::Command::new("git")
        .args(["config", "--local", "--get-regexp", r"^extensions\.worktreeconfig$"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&extensions.stdout), "", "install enabled extensions.worktreeConfig");

    // AC1 — no teardown of any kind runs here (simulating both a clean
    // exit that skips cleanup and an abrupt `kill -9`). The owner's
    // commit on `main` in the PRIMARY checkout must still succeed.
    std::fs::write(repo.join("owner-change.txt"), "owner commit").unwrap();
    crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(repo)
        .output()
        .unwrap();
    let main_commit = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "owner commit on main"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        main_commit.status.success(),
        "commit on main in the primary checkout must succeed after installing the worker \
         guard in a linked worktree (no shutdown/uninstall ran); stderr: {}",
        String::from_utf8_lossy(&main_commit.stderr)
    );

    // AC2 — the guard must still block a worker committing off its
    // factory/<name> branch inside the worker worktree itself.
    crate::bounded_process::Command::new("git")
        .args(["checkout", "-b", "not-a-factory-branch"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    std::fs::write(wt_path.join("wip.txt"), "off-branch change").unwrap();
    crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    let wt_commit = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "should be blocked off factory branch"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(
        !wt_commit.status.success(),
        "commit off factory/<name> inside the worker worktree must still be blocked"
    );
    let stderr = String::from_utf8_lossy(&wt_commit.stderr);

    // Best-effort cleanup so temp dirs don't linger as registered worktrees.
    let _ = crate::bounded_process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
        .current_dir(repo)
        .output();
}

fn git_ok(dir: &std::path::Path, args: &[&str]) -> String {
    let out = crate::bounded_process::Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A linked worktree on `factory/<name>` beside `repo`, and its private guard dir.
fn worktree_beside(repo: &std::path::Path, name: &str) -> (std::path::PathBuf, String) {
    let path = repo.parent().unwrap().join(format!("{}-{name}", repo.file_name().unwrap().to_string_lossy()));
    git_ok(repo, &["worktree", "add", "-q", "-b", &format!("factory/{name}"), &path.to_string_lossy(), "main"]);
    let hooks = format!("{}/hooks-cas-guard", git_ok(&path, &["rev-parse", "--absolute-git-dir"]));
    (path, hooks)
}

/// The layout an older Cassy build left: extensions.worktreeConfig on and the
/// guard in `checkout`'s config.worktree. Returns that file.
fn legacy_guard(repo: &std::path::Path, checkout: &std::path::Path, hooks: &str) -> std::path::PathBuf {
    git_ok(repo, &["config", "extensions.worktreeConfig", "true"]);
    git_ok(checkout, &["config", "--worktree", "core.hooksPath", hooks]);
    std::path::PathBuf::from(git_ok(checkout, &["rev-parse", "--absolute-git-dir"])).join("config.worktree")
}

/// cas-31d0: go-git rejects extensions.worktreeConfig, so Antigravity lost its
/// git watcher in every Cassy repo. Migration retires it when every
/// config.worktree is exactly what Cassy's old installer (or the main
/// checkout's installer) had git write: each git dir, including a prunable
/// worktree whose checkout is gone, keeps its hooks path, and no
/// config.worktree is touched.
// app-test #[test]
pub fn migration_retires_worktree_config_and_keeps_every_hooks_path() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let [(running, running_hooks), (pruned, pruned_hooks)] = ["running", "pruned"].map(|name| worktree_beside(repo, name));
    let pruned_git_dir = git_ok(&pruned, &["rev-parse", "--absolute-git-dir"]);
    let files = [
        legacy_guard(repo, &running, &running_hooks),
        legacy_guard(repo, &pruned, &pruned_hooks),
        legacy_guard(repo, repo, ".githooks"),
    ];
    let before = files.clone().map(|file| std::fs::read(file).unwrap());
    std::fs::remove_dir_all(&pruned).unwrap();

    assert_eq!(TeamsManager::migrate_worktree_config_extension(repo), WorktreeConfigMigration::Retired);

    assert_eq!(git_ok(repo, &["config", "--list", "--local"]).matches("extensions.worktreeconfig").count(), 0);
    assert_eq!(git_ok(&running, &["config", "core.hooksPath"]), running_hooks);
    assert_eq!(git_ok(repo, &["--git-dir", &pruned_git_dir, "config", "core.hooksPath"]), pruned_hooks);
    assert_eq!(git_ok(repo, &["config", "core.hooksPath"]), ".githooks");
    assert_eq!(files.clone().map(|file| std::fs::read(file).unwrap()), before, "a config.worktree changed");
    git_ok(repo, &["worktree", "remove", "--force", &running.to_string_lossy()]);
    git_ok(repo, &["worktree", "prune"]);
}

/// cas-31d0: an explicit `extensions.worktreeConfig = false` still stops
/// go-git. Only that key goes; the dormant config.worktree stays inactive.
// app-test #[test]
pub fn migration_removes_a_false_worktree_config_key_and_nothing_else() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let (dormant, _) = worktree_beside(repo, "dormant");
    git_ok(repo, &["config", "extensions.worktreeConfig", "false"]);
    let owner_file = std::path::PathBuf::from(git_ok(&dormant, &["rev-parse", "--absolute-git-dir"])).join("config.worktree");
    std::fs::write(&owner_file, "[core]\n\thooksPath = /owner/hooks\n").unwrap();
    let hooks_before = git_ok(&dormant, &["rev-parse", "--git-path", "hooks"]);

    assert_eq!(TeamsManager::migrate_worktree_config_extension(repo), WorktreeConfigMigration::Retired);

    assert_eq!(git_ok(repo, &["config", "--list", "--local"]).matches("extensions.worktreeconfig").count(), 0);
    assert_eq!(std::fs::read_to_string(&owner_file).unwrap(), "[core]\n\thooksPath = /owner/hooks\n");
    assert_eq!(git_ok(&dormant, &["rev-parse", "--git-path", "hooks"]), hooks_before, "a dormant hook became active");
    git_ok(repo, &["worktree", "remove", "--force", &dormant.to_string_lossy()]);
}

/// cas-31d0: a config.worktree that is not byte-for-byte Cassy's (here the
/// guard followed by a malformed section) is owner data. The extension and
/// the file stay as they are and `cas factory doctor` reports it.
// app-test #[test]
pub fn migration_keeps_worktree_config_for_owner_bytes_and_doctor_reports_it() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let (running, running_hooks) = worktree_beside(repo, "running");
    let file = legacy_guard(repo, &running, &running_hooks);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes.extend_from_slice(b"[broken\n");
    std::fs::write(&file, &bytes).unwrap();

    let report = TeamsManager::worktree_config_extension_report(repo, false).expect("doctor reports the extension");
    assert!(!report.retired && report.detail.contains(&file.display().to_string()), "{report:?}");
    assert!(report.step.is_some_and(|step| step.contains("config --unset-all extensions.worktreeConfig")));
    assert!(matches!(TeamsManager::migrate_worktree_config_extension(repo), WorktreeConfigMigration::Kept(_)));

    assert_eq!(git_ok(repo, &["config", "--local", "extensions.worktreeConfig"]), "true");
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "an owner config.worktree changed");
    git_ok(repo, &["worktree", "remove", "--force", &running.to_string_lossy()]);
}

/// cas-31d0: a read error is never taken as "nothing there". An unreadable
/// sibling config.worktree, or an unreadable worktrees/ dir, keeps the
/// extension; once readable again the same repo migrates.
// app-test #[test]
pub fn migration_keeps_worktree_config_on_read_errors() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let [(running, running_hooks), (sibling, sibling_hooks)] = ["running", "sibling"].map(|name| worktree_beside(repo, name));
    legacy_guard(repo, &running, &running_hooks);
    let sibling_file = legacy_guard(repo, &sibling, &sibling_hooks);
    let worktrees = repo.join(".git/worktrees");
    for locked in [&sibling_file, &worktrees] {
        std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let outcome = TeamsManager::migrate_worktree_config_extension(repo);
        std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(outcome, WorktreeConfigMigration::Kept(_)), "{} unreadable: {outcome:?}", locked.display());
        assert_eq!(git_ok(repo, &["config", "--local", "extensions.worktreeConfig"]), "true");
    }
    std::fs::set_permissions(&sibling_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(TeamsManager::migrate_worktree_config_extension(repo), WorktreeConfigMigration::Retired);
    for path in [&running, &sibling] {
        git_ok(repo, &["worktree", "remove", "--force", &path.to_string_lossy()]);
    }
}

/// cas-31d0: a later local `[core] hooksPath` would shadow Cassy's include
/// once worktree config stops applying. The pre-check catches it before
/// anything is removed: the extension stays and the worker keeps its guard.
// app-test #[test]
pub fn migration_keeps_worktree_config_when_the_shared_config_shadows_a_guard() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let (running, running_hooks) = worktree_beside(repo, "running");
    legacy_guard(repo, &running, &running_hooks);
    TeamsManager::install_worker_pre_commit_hook(&running).unwrap();
    let mut shared = std::fs::OpenOptions::new().append(true).open(repo.join(".git/config")).unwrap();
    std::io::Write::write_all(&mut shared, b"[core]\n\thooksPath = /owner/hooks\n").unwrap();

    let outcome = TeamsManager::migrate_worktree_config_extension(repo);

    assert!(
        matches!(&outcome, WorktreeConfigMigration::Kept(reason) if reason.contains("without worktree config")),
        "the pre-check did not stop it: {outcome:?}"
    );
    assert_eq!(git_ok(repo, &["config", "--local", "extensions.worktreeConfig"]), "true");
    assert_eq!(git_ok(&running, &["config", "core.hooksPath"]), running_hooks);
    git_ok(repo, &["worktree", "remove", "--force", &running.to_string_lossy()]);
}

/// cas-31d0: an include destination that exists and is not Cassy's (here an
/// owner's main-hooks.config) is owner data. The migration keeps the
/// extension and writes nothing: that file stays byte-identical and no other
/// include is written either.
// app-test #[test]
pub fn migration_keeps_worktree_config_when_an_include_file_is_owner_data() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let (running, running_hooks) = worktree_beside(repo, "running");
    legacy_guard(repo, &running, &running_hooks);
    legacy_guard(repo, repo, ".githooks");
    let owner = repo.join(".git/main-hooks.config");
    std::fs::write(&owner, "[core]\n\thooksPath = /owner/hooks\n").unwrap();
    let shared = std::fs::read(repo.join(".git/config")).unwrap();

    let outcome = TeamsManager::migrate_worktree_config_extension(repo);

    assert!(
        matches!(&outcome, WorktreeConfigMigration::Kept(reason) if reason.contains("main-hooks.config")),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read_to_string(&owner).unwrap(), "[core]\n\thooksPath = /owner/hooks\n");
    assert_eq!(std::fs::read(repo.join(".git/config")).unwrap(), shared, "the shared config changed");
    assert!(!std::path::Path::new(&running_hooks).with_file_name("cas-guard.config").exists(), "a worker include was written");
    git_ok(repo, &["worktree", "remove", "--force", &running.to_string_lossy()]);
}

/// cas-31d0: both factory launch paths (the default daemon init and the
/// in-process app) prepare worker worktrees through one step, and that step
/// retires an older build's extension before the first worktree exists.
// app-test #[test]
pub fn factory_start_retires_worktree_config_before_preparing_worktrees() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let worktrees = tempfile::tempdir().unwrap();
    legacy_guard(repo, repo, ".githooks");
    let mut manager = crate::worktree::WorktreeManager::new(
        repo,
        crate::worktree::WorktreeConfig {
            enabled: true,
            base_path: worktrees.path().to_string_lossy().into_owned(),
            branch_prefix: "factory/".to_string(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();

    let cwds = super::prepare_worker_worktrees(&mut manager, &["w1".to_string()], "main").unwrap();

    assert_eq!(git_ok(repo, &["config", "--list", "--local"]).matches("extensions.worktreeconfig").count(), 0);
    assert_eq!(git_ok(repo, &["config", "core.hooksPath"]), ".githooks");
    assert_eq!(git_ok(&cwds["w1"], &["rev-parse", "--abbrev-ref", "HEAD"]), "factory/w1");
    git_ok(repo, &["worktree", "remove", "--force", &cwds["w1"].to_string_lossy()]);
}

/// cas-eac2 (operator D2): a worker push runs the repository's fast-rows
/// gate with git's ref lines, and its refusal stops the push. A guard
/// installed by a cas-38e7 build (no delegation) is refreshed in place.
// app-test #[test]
pub fn worker_push_runs_the_repository_fast_rows_gate_cas_eac2() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let hook_cas_root = tempfile::tempdir().unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let gate = repo.join("scripts/fast-rows-pre-push.sh");
    std::fs::create_dir_all(gate.parent().unwrap()).unwrap();
    let refusal = "FIX version-literals: fixture refusal";
    std::fs::write(&gate, format!("#!/bin/sh\ncat > \"$(git rev-parse --git-common-dir)/gate-stdin\"\n\
        echo '{}' >&2\nexit 1\n", refusal)).unwrap();
    std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(git(repo, &["add", "scripts"]).status.success());
    assert!(git(repo, &["commit", "-qm", "ship the push gate"]).status.success());
    let remote = repo.join("remote.git");
    assert!(git(repo, &["init", "-q", "--bare", &remote.to_string_lossy()]).status.success());
    git(repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
    let wt = repo.parent().unwrap().join(format!(
        "{}-fast-rows-wt",
        repo.file_name().unwrap().to_string_lossy()
    ));
    assert!(git(repo, &["worktree", "add", "-q", "-b", "factory/w", &wt.to_string_lossy(), "main"]).status.success());

    // A guard from a cas-38e7 build, without the delegation.
    TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
    let hooks = git(&wt, &["rev-parse", "--path-format=absolute", "--git-path", "hooks"]);
    let pre_push = std::path::PathBuf::from(String::from_utf8_lossy(&hooks.stdout).trim()).join("pre-push");
    std::fs::write(&pre_push, "#!/bin/sh\n# Cassy factory worker push guard (old)\nexit 0\n").unwrap();
    TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
    assert_eq!(std::fs::read_to_string(&pre_push).unwrap(), TeamsManager::WORKER_PRE_PUSH_HOOK);

    let push = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "factory/w"])
        .env("CAS_AGENT_NAME", "w")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt)
        .output()
        .unwrap();
    assert!(!push.status.success());
    assert!(String::from_utf8_lossy(&push.stderr).contains(refusal));
    let tip = String::from_utf8_lossy(&git(&wt, &["rev-parse", "HEAD"]).stdout).trim().to_string();
    let stdin = std::fs::read_to_string(repo.join(".git/gate-stdin")).unwrap();
    assert!(stdin.contains(&format!("refs/heads/factory/w {tip} refs/heads/factory/w ")), "{stdin}");
    assert!(git(&remote, &["rev-parse", "--verify", "-q", "refs/heads/factory/w"]).stdout.is_empty());
    let _ = git(repo, &["worktree", "remove", "--force", &wt.to_string_lossy()]);
}

/// cas-fee3 (gabber CI audit): a worker push runs the project's declared
/// cheap local gate (`factory.worker_local_gate`), so lint and test
/// failures stop at the worker instead of costing a CI run.
// app-test #[test]
pub fn worker_push_runs_the_projects_declared_local_gate_cas_fee3() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    let hook_cas_root = tempfile::tempdir().unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let remote = repo.join("remote.git");
    assert!(git(repo, &["init", "-q", "--bare", &remote.to_string_lossy()]).status.success());
    git(repo, &["remote", "add", "origin", &remote.to_string_lossy()]);
    let wt = repo.parent().unwrap().join(format!(
        "{}-local-gate-wt",
        repo.file_name().unwrap().to_string_lossy()
    ));
    assert!(git(repo, &["worktree", "add", "-q", "-b", "factory/w", &wt.to_string_lossy(), "main"]).status.success());
    TeamsManager::install_worker_pre_commit_hook(&wt).unwrap();
    // The project declares `pnpm ci:local`; this stub stands in for it.
    let bin = hook_cas_root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cas = bin.join("cas");
    std::fs::write(
        &cas,
        "#!/bin/sh\n[ \"$*\" = 'config get factory.worker_local_gate' ] && echo \"$LOCAL_GATE_CMD\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());

    let push = |gate: &str| {
        crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/w"])
            .env("PATH", &path)
            .env("LOCAL_GATE_CMD", gate)
            .env("CAS_LOCAL_GATE_TIMEOUT_SECS", "1")
            .env("CAS_AGENT_NAME", "w")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt)
            .output()
            .unwrap()
    };
    let failed = push("echo LOCAL-GATE-RAN >&2; exit 1");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "a failing local gate stops the push: {stderr}");
    assert!(stderr.contains("LOCAL-GATE-RAN"), "{stderr}");
    // verifier ver-6b51133654a4 (c): a hung gate is cut off, not waited on.
    let hung = push("sleep 30");
    let stderr = String::from_utf8_lossy(&hung.stderr);
    assert!(!hung.status.success(), "a hung local gate stops the push: {stderr}");

    assert!(git(&remote, &["rev-parse", "--verify", "-q", "refs/heads/factory/w"]).stdout.is_empty());
    let _ = git(repo, &["worktree", "remove", "--force", &wt.to_string_lossy()]);
}

/// GH #339: even an explicit refspec must not let a foreign checkout HEAD
/// advance this worker's remote branch. The pre-push hook is the
/// after-compound-command hard floor beneath the PreToolUse refusal.
// app-test #[test]
pub fn worker_pre_push_hook_refuses_foreign_head_graft_cas_0efb() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    // cas-1829: the pre-push hook runs `cas hook WorkerPushRejected`, which
    // records into $CAS_ROOT under $CAS_SESSION_ID. Inherited from a factory
    // shell, each run wrote fake 'credit-repairs' push blocks into the live
    // project, attributed to the supervisor. Pushes use a throwaway root.
    let hook_cas_root = tempfile::tempdir().unwrap();
    let remote = repo.join("remote.git");
    let init_remote = crate::bounded_process::Command::new("git")
        .args(["init", "--bare", &remote.to_string_lossy()])
        .output()
        .unwrap();
    assert!(init_remote.status.success());
    crate::bounded_process::Command::new("git")
        .args(["remote", "add", "origin", &remote.to_string_lossy()])
        .current_dir(repo)
        .output()
        .unwrap();

    let wt_path = repo.parent().unwrap().join(format!(
        "{}-push-wt",
        repo.file_name().unwrap().to_string_lossy()
    ));
    let add_out = crate::bounded_process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/credit-repairs",
            &wt_path.to_string_lossy(),
            "main",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(add_out.status.success());
    TeamsManager::install_worker_pre_commit_hook(&wt_path).unwrap();

    // Establish the legitimate remote worker branch first.
    let initial_push = crate::bounded_process::Command::new("git")
        .args(["push", "-u", "origin", "factory/credit-repairs"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(
        initial_push.status.success(),
        "{}",
        String::from_utf8_lossy(&initial_push.stderr)
    );

    // Release tags remain a supervisor/operator duty even when the
    // worker owns the source branch and created an annotated tag locally.
    let tag = crate::bounded_process::Command::new("git")
        .args(["tag", "-a", "v9.99.9", "-m", "release v9.99.9"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(tag.status.success());
    let tag_push = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "v9.99.9"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(!tag_push.status.success());
    let stderr = String::from_utf8_lossy(&tag_push.stderr);
    assert!(stderr.contains("refs/tags/v9.99.9"), "{stderr}");
    let remote_tag = crate::bounded_process::Command::new("git")
        .args(["ls-remote", "--tags", "--refs", "origin", "refs/tags/v9.99.9"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(remote_tag.status.success());
    assert!(remote_tag.stdout.is_empty());

    // A worker may push only its exact factory destination. Both the
    // ordinary HEAD:staging spelling and an explicit foreign source ref
    // must be refused even while HEAD remains correctly bound.
    let wrong_destination = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "HEAD:refs/heads/staging"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(!wrong_destination.status.success());
    let stderr = String::from_utf8_lossy(&wrong_destination.stderr);

    assert!(stderr.contains("refs/heads/staging"), "{stderr}");

    crate::bounded_process::Command::new("git")
        .args(["branch", "factory/support-triage"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    let foreign_source = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "factory/support-triage:refs/heads/staging"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(!foreign_source.status.success());
    let stderr = String::from_utf8_lossy(&foreign_source.stderr);

    // Finally, switch HEAD away from the worker's own branch and ensure
    // even an otherwise valid destination is refused.
    crate::bounded_process::Command::new("git")
        .args(["switch", "factory/support-triage"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    let wrong_head = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "HEAD:refs/heads/factory/credit-repairs"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(!wrong_head.status.success());
    let stderr = String::from_utf8_lossy(&wrong_head.stderr);

    std::fs::write(wt_path.join("foreign.txt"), "foreign worker commit\n").unwrap();
    crate::bounded_process::Command::new("git")
        .args(["add", "foreign.txt"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    let foreign_commit = crate::bounded_process::Command::new("git")
        .args(["commit", "--no-verify", "-m", "foreign task commit"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(foreign_commit.status.success());

    let rejected = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "HEAD:refs/heads/factory/credit-repairs"])
        .env("CAS_AGENT_NAME", "credit-repairs")
        .env("CAS_ROOT", hook_cas_root.path())
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert!(
        !rejected.status.success(),
        "foreign HEAD push must be refused"
    );
    let stderr = String::from_utf8_lossy(&rejected.stderr);

    assert!(stderr.contains("support-triage"), "{stderr}");
    assert!(stderr.contains("credit-repairs"), "{stderr}");

    let remote_tip = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "refs/heads/factory/credit-repairs"])
        .current_dir(&remote)
        .output()
        .unwrap();
    let local_parent = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "HEAD^"])
        .current_dir(&wt_path)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&remote_tip.stdout).trim(),
        String::from_utf8_lossy(&local_parent.stdout).trim(),
        "rejected push must leave the remote worker branch unchanged"
    );

    let _ = crate::bounded_process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
        .current_dir(repo)
        .output();
}

// app-test #[test]
pub fn worker_pre_push_hook_routes_registered_supervisor_to_worker_publication() {
    use cas_store::{EventStore, SqliteEventStore};
    use cas_types::{Agent, AgentRole, EventType};

    if std::env::var_os("CAS_TEST_PUSH_REFUSAL_HOOK_CHILD").is_some() {
        subdir_hooks().execute_worker_hook("WorkerPushRejected").unwrap();
        std::process::exit(0);
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
    let repo = worker_tmp.path().join("worker");
    let remote = remote_tmp.path().join("origin.git");
    let agents = crate::store::open_agent_store(cas_root.path()).unwrap();
    let events = SqliteEventStore::open(cas_root.path()).unwrap();
    let register = |name: &str, role| {
        let mut agent = Agent::new(format!("{name}-session"), name.into());
        agent.role = role;
        agents.register(&agent).unwrap();
        agent
    };
    let supervisor = register("proof-supervisor", AgentRole::Supervisor);
    let foreign_worker = register("foreign-worker", AgentRole::Worker);
    let owner = register("w", AgentRole::Worker);
    let bin = worker_tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
    crate::test_paths::warm_stub(&bin.join("cas"), &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerPushRejected\" ]; then\nCAS_TEST_PUSH_REFUSAL_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::worker_hooks::tests::worker_pre_push_hook_routes_registered_supervisor_to_worker_publication --nocapture\nfi\nexit 0\n"
    ));
    let path = std::env::join_paths(
        std::iter::once(bin)
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let mut command = crate::bounded_process::Command::new("git");
        command
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null");
        command
    };
    let branch = "factory/w-cas-a0a0";
    assert!(git(&repo, &["branch", "-m", branch]).status().unwrap().success());
    assert!(git(&repo, &["status", "--porcelain"]).output().unwrap().stdout.is_empty());
    let push = |agent: &Agent, role_hint| {
        git(&repo, &["push", "origin", branch])
            .env("CAS_AGENT_NAME", &agent.name)
            .env("CAS_SESSION_ID", &agent.id)
            .env("CAS_AGENT_ROLE", role_hint)
            .env_remove("CAS_FACTORY_SESSION")
            .env("CAS_ROOT", cas_root.path())
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let remote_tip = || {
        git(&remote, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
            .output()
            .unwrap()
    };
    for caller in [&supervisor, &foreign_worker] {
        let refusal = push(caller, "supervisor");
        assert!(!refusal.status.success(), "{}", caller.name);
        assert!(String::from_utf8_lossy(&refusal.stderr).contains("[H-40]"));
        assert!(!remote_tip().status.success());
    }
    let blocked = events.list_by_type(EventType::WorkerPushBlocked, 10).unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].session_id.as_deref(), Some(foreign_worker.id.as_str()));

    let published = push(&owner, "worker");
    assert!(published.status.success(), "{}", String::from_utf8_lossy(&published.stderr));
    let local_tip = git(&repo, &["rev-parse", "HEAD"]).output().unwrap();
    assert_eq!(remote_tip().stdout, local_tip.stdout);
}

/// cas-ddde / GH #1894: ef33's checkpoint existed on origin before the
/// supervisor requested a rebase. Exercise Git, the installed hook and
/// the compiled CLI handler; a pushed commit-time anchor alone is not a park.
// app-test #[test]
pub fn worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde() {
    if std::env::var_os("CAS_TEST_CHECKPOINT_HOOK_CHILD").is_some() {
        let result = subdir_hooks().execute_worker_hook("WorkerCheckpointPush");
        if let Err(error) = &result { eprintln!("{error:#}"); }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    for (case, status, reviewed, foreign_owner, bound, stale_lease, allow) in [
        ("ef33 checkpoint", cas_types::TaskStatus::InProgress, 0, false, true, false, true),
        ("parked", cas_types::TaskStatus::AwaitingMerge, 0, false, true, false, false),
        ("reviewed in progress", cas_types::TaskStatus::InProgress, 1, false, true, false, false),
        ("submitted receipt", cas_types::TaskStatus::InProgress, 2, false, true, false, false),
        ("bound QA review", cas_types::TaskStatus::InProgress, 3, false, true, false, false),
        ("unrelated start", cas_types::TaskStatus::InProgress, 4, false, true, false, false),
        ("foreign task owner", cas_types::TaskStatus::InProgress, 0, true, true, false, false),
        ("missing start binding", cas_types::TaskStatus::InProgress, 0, false, false, false, false),
        ("stale lease", cas_types::TaskStatus::InProgress, 0, false, true, true, false),
        ("legacy review", cas_types::TaskStatus::InProgress, 6, false, true, false, false),
        ("timed out", cas_types::TaskStatus::InProgress, 7, false, true, false, true),
        ("renewed review", cas_types::TaskStatus::InProgress, 8, false, true, false, false),
        // cas-c730 / GH #1912: a parked delivery returned on a merge conflict, then restarted.
        ("conflict-returned delivery", cas_types::TaskStatus::AwaitingMerge, 5, false, true, false, false),
    ] {
        let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
        let repo = worker_tmp.path().join("worker");
        let remote = remote_tmp.path().join("origin.git");
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
                .current_dir(dir).output().unwrap();
            assert!(output.status.success(), "{case}: git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        let branch = if case == "parked" { "factory/w-cas-ef33-diag" } else { "factory/w-cas-ef33" };
        git(&repo, &["branch", "-m", branch]);
        let checkpoint = git(&repo, &["rev-parse", "HEAD"]);
        let base = git(&repo, &["rev-parse", "HEAD^"]);
        let store = crate::store::open_task_store(cas_root.path()).unwrap();
        let mut task = cas_types::Task::new("cas-ef33".into(), "Checkpoint repair".into());
        task.status = status;
        task.assignee = Some(if foreign_owner { "other" } else { "w" }.into());
        task.deliverables.parked_branch = Some(branch.into());
        task.deliverables.factory_branch_anchor = Some(checkpoint.clone());
        if bound {
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                assignee: task.assignee.clone().unwrap(), branch: branch.into(), base_sha: if reviewed == 4 { git(&repo, &["rev-parse", "origin/main"]) } else { base.clone() },
                work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            });
        }
        if reviewed == 1 { task.deliverables.review_envelope = Some("reviewed".into()); }
        task.pending_verification = reviewed == 6;
        store.add(&task).unwrap();
        if reviewed == 7 || reviewed == 8 {
            let root = cas_root.path();
            let now = chrono::Utc::now();
            cas_store::create_verification_dispatch(root, &task.id, "w", "sup", now).unwrap();
            cas_store::timeout_verification_dispatch(root, &task.id, now).unwrap().unwrap();
            if reviewed == 7 {
                // A timeout written by an older installation left its flag behind.
                task.pending_verification = true;
                store.update(&task).unwrap();
            } else {
                // A replacement is protected even if the separate flag write failed.
                cas_store::create_verification_dispatch(root, &task.id, "w", "sup", now + chrono::Duration::minutes(10)).unwrap();
            }
        }
        if reviewed == 2 || reviewed == 5 {
            let receipt = cas_store::build_worker_completion_receipt(&cas_types::WorkerCompletionReceiptInput {
                task_id: task.id.clone(), worker_agent_id: "w".into(), repo_selector: "project:fixture".into(),
                source_branch: branch.into(), commit_sha: checkpoint.clone(), merge_base_sha: base.clone(),
                target_branch: "main".into(), target_sha: git(&repo, &["rev-parse", "origin/main"]),
                proof_reference: "fixture".into(), scope_summary: "ef33 checkpoint".into(), artifact_path: None,
            }, "w", chrono::Utc::now());
            let state = if reviewed == 5 { cas_types::WorkerDeliveryState::AwaitingMerge } else { cas_types::WorkerDeliveryState::AwaitingVerification };
            cas_store::create_worker_delivery(cas_root.path(), &receipt, state, "w").unwrap();
        }
        if reviewed == 5 {
            cas_store::request_changes_for_parked_delivery(cas_root.path(), &task.id, "sup", "merge_conflicted").unwrap();
            let mut returned = store.get(&task.id).unwrap();
            assert_eq!(returned.status, cas_types::TaskStatus::Open);
            returned.status = cas_types::TaskStatus::InProgress;
            store.update(&returned).unwrap();
        }
        if reviewed == 3 {
            cas_store::open_qa_pass(cas_root.path(), &cas_store::NewQaPass {
                task_id: &task.id, implementer_agent_id: "w", branch, bound_head: &checkpoint,
                deadline_at: chrono::Utc::now() + chrono::Duration::hours(1), max_rounds: 3,
            }, chrono::Utc::now()).unwrap();
        }
        // Publish a per-task checkpoint, then bring in tonight's main sync.
        let bin = worker_tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
        crate::test_paths::warm_stub(&bin.join("cas"), &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerCheckpointPush\" ]; then\nCAS_TEST_CHECKPOINT_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::worker_hooks::tests::worker_pre_push_hook_distinguishes_checkpoint_from_parked_cas_ddde --nocapture\nfi\nexit 0\n"
        ));
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        let push = |args: &[&str]| crate::bounded_process::Command::new("git").args(args)
            .env("CAS_AGENT_NAME", "w").env("CAS_ROOT", cas_root.path()).env("PATH", &path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
            .current_dir(&repo).output().unwrap();
        assert!(push(&["push", "-q", "origin", branch]).status.success());
        // Only an unbound diagnostic branch may be deleted. Task-bound
        // checkpoints and parked/reviewed delivery refs keep their anchor.
        assert!(!push(&["push", "origin", "--delete", branch]).status.success());
        if case == "ef33 checkpoint" {
            let diagnostic = "factory/w-cas-ef33-diag";
            git(&repo, &["switch", "-c", diagnostic]);
            assert!(push(&["push", "origin", diagnostic]).status.success());
            let deleted = push(&["push", "origin", "--delete", diagnostic]);
            assert!(deleted.status.success(), "{}", String::from_utf8_lossy(&deleted.stderr));
            git(&repo, &["switch", branch]);
        }
        git(&repo, &["rebase", "-q", "origin/main"]);
        let rewritten = git(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(checkpoint, rewritten);
        let lease = format!("--force-with-lease=refs/heads/{branch}:{}", if stale_lease { &base } else { &checkpoint });
        let result = push(&["push", &lease, "origin", branch]);
        assert_eq!(result.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]), if allow { rewritten } else { checkpoint });
    }
}

/// cas-c08d: the last release worker was refused committing on and
/// pushing its release/v<version> branch. Through Git, the installed H-39/H-40 hooks and
/// the compiled CLI handler: only the worker assigned the release cut may
/// use the one release branch release.sh recorded.
// app-test #[test]
pub fn worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d() {
    if std::env::var_os("CAS_TEST_RELEASE_CUT_HOOK_CHILD").is_some() {
        let result = subdir_hooks().execute_worker_hook("WorkerReleaseCut");
        if let Err(error) = &result { eprintln!("{error:#}"); }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
    let repo = worker_tmp.path().join("worker");
    let remote = remote_tmp.path().join("origin.git");
    let store = crate::store::open_task_store(cas_root.path()).unwrap();
    for (id, assignee, labels) in [("cas-c0de", "w", vec!["release-cut".to_string()]), ("cas-c0df", "x", vec![])] {
        let mut task = cas_types::Task::new(id.into(), "fixture".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some(assignee.into());
        task.labels = labels;
        store.add(&task).unwrap();
    }
    let bin = worker_tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
    crate::test_paths::warm_stub(&bin.join("cas"), &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"hook WorkerReleaseCut\" ]; then\nCAS_TEST_RELEASE_CUT_HOOK_CHILD=1 exec '{exe}' --exact ui::factory::daemon::runtime::teams::worker_hooks::tests::worker_hooks_admit_only_the_release_cut_workers_recorded_branch_cas_c08d --nocapture\nfi\nexit 0\n"
    ));
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
    let git = |worker: &str, args: &[&str]| crate::bounded_process::Command::new("git").args(args)
        .env("CAS_AGENT_NAME", worker).env("CAS_ROOT", cas_root.path()).env("PATH", &path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("CAS_SESSION_ID").env_remove("CAS_FACTORY_SESSION")
        .current_dir(&repo).output().unwrap();
    let record = git("w", &["rev-parse", "--path-format=absolute", "--git-path", "cas/release-branch"]);
    let record = std::path::PathBuf::from(String::from_utf8(record.stdout).unwrap().trim());
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let release_branch = "release/v9.99.0";
    std::fs::write(&record, format!("{release_branch}\n")).unwrap();
    let hooks_dir =
        TeamsManager::run_git_path(&repo, &["rev-parse", "--git-path", "hooks"]).unwrap();
    let hook_path = hooks_dir.join("pre-commit");
    let stale_guard = format!(
        "#!/bin/sh\n# {}\n[ \"$(git symbolic-ref --short HEAD)\" = \"factory/$CAS_AGENT_NAME\" ]\n",
        TeamsManager::GUARD_MARKER
    );
    std::fs::write(&hook_path, &stale_guard).unwrap();
    TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
    assert!(
        git("w", &["switch", "-q", "-C", release_branch, "origin/main"])
            .status
            .success()
    );
    let commit = git("w", &["commit", "-q", "--allow-empty", "-m", "standalone guard"]);
    assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));

    TeamsManager::write_guard_alongside(
        &hooks_dir,
        &hook_path,
        "#!/bin/sh\ntouch project-hook-ran\n",
    )
    .unwrap();
    std::fs::write(hooks_dir.join("pre-commit-cas-guard"), stale_guard).unwrap();
    TeamsManager::install_worker_pre_commit_hook(&repo).unwrap();
    for (case, worker, branch, allow) in [
        ("another worker", "x", release_branch, false),
        ("unrecorded release branch", "w", "release/v9.99.1", false),
        ("release-cut worker", "w", release_branch, true),
    ] {
        assert!(git(worker, &["switch", "-q", "-C", branch, "origin/main"]).status.success(), "{case}");
        std::fs::write(repo.join("release.txt"), case).unwrap();
        assert!(git(worker, &["add", "release.txt"]).status.success(), "{case}");
        let commit = git(worker, &["commit", "-q", "-m", case]);
        assert_eq!(commit.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&commit.stderr));
        let push = git(worker, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
        assert_eq!(push.status.success(), allow, "{case}: {}", String::from_utf8_lossy(&push.stderr));
        let published = crate::bounded_process::Command::new("git").args(["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")])
            .current_dir(&remote).output().unwrap();
        assert_eq!(published.status.success(), allow, "{case}");
    }
    assert!(repo.join("project-hook-ran").is_file());
    // The admitted release branch still cannot graft HEAD onto main.
    assert!(!git("w", &["push", "-q", "origin", "HEAD:refs/heads/main"]).status.success());
}

// app-test #[test]
pub fn worker_pre_push_hook_allows_a_merge_in_that_preserves_the_parked_anchor() {
    let (_repo_tmp, worker_tmp, remote_tmp, cas_root) = make_parked_delivery_push_fixture();
    let repo = worker_tmp.path().join("worker");
    let remote = remote_tmp.path().join("origin.git");
    let merge = crate::bounded_process::Command::new("git")
        .args(["merge", "--no-ff", "-q", "origin/main", "-m", "merge target into delivery"])
        .env("CAS_AGENT_NAME", "w")
        .env("CAS_ROOT", cas_root.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(merge.status.success(), "merge target: {}", String::from_utf8_lossy(&merge.stderr));
    let push = crate::bounded_process::Command::new("git")
        .args(["push", "origin", "factory/w"])
        .env("CAS_AGENT_NAME", "w")
        .env("CAS_ROOT", cas_root.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("CAS_SESSION_ID")
        .env_remove("CAS_FACTORY_SESSION")
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(push.status.success(), "merge-in push: {}", String::from_utf8_lossy(&push.stderr));
    let local_tip = String::from_utf8_lossy(
        &crate::bounded_process::Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&repo).output().unwrap().stdout,
    ).trim().to_string();
    let remote_tip = String::from_utf8_lossy(
        &crate::bounded_process::Command::new("git").args(["rev-parse", "refs/heads/factory/w"]).current_dir(&remote).output().unwrap().stdout,
    ).trim().to_string();
    assert_eq!(remote_tip, local_tip, "the preserved delivery merge should publish normally");
}

/// cas-73b8: while `factory/<name>` is frozen for a parked delivery, the
/// worker commits and pushes its next task on `factory/<name>-<task-id>`.
/// The hooks allow exactly that branch, pushed to its own name, and still
/// refuse advancing the frozen branch, another worker's task branch, or a
/// suffix that is not a task id.
// app-test #[test]
pub fn worker_hooks_allow_the_own_per_task_branch_cas_73b8() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();
    // cas-1829: the pre-push hook runs `cas hook WorkerPushRejected`, which
    // records into $CAS_ROOT under $CAS_SESSION_ID. Inherited from a factory
    // shell, each run wrote fake 'credit-repairs' push blocks into the live
    // project, attributed to the supervisor. Pushes use a throwaway root.
    let hook_cas_root = tempfile::tempdir().unwrap();
    let remote = repo.join("remote.git");
    assert!(
        crate::bounded_process::Command::new("git")
            .args(["init", "--bare", &remote.to_string_lossy()])
            .output()
            .unwrap()
            .status
            .success()
    );
    crate::bounded_process::Command::new("git")
        .args(["remote", "add", "origin", &remote.to_string_lossy()])
        .current_dir(repo)
        .output()
        .unwrap();
    let wt_path = repo.parent().unwrap().join(format!(
        "{}-task-wt",
        repo.file_name().unwrap().to_string_lossy()
    ));
    assert!(
        crate::bounded_process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "factory/credit-repairs",
                &wt_path.to_string_lossy(),
                "main",
            ])
            .current_dir(repo)
            .output()
            .unwrap()
            .status
            .success()
    );
    TeamsManager::install_worker_pre_commit_hook(&wt_path).unwrap();
    let git = |args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .env("CAS_AGENT_NAME", "credit-repairs")
            .env("CAS_ROOT", hook_cas_root.path())
            .env_remove("CAS_SESSION_ID")
            .env_remove("CAS_FACTORY_SESSION")
            .current_dir(&wt_path)
            .output()
            .unwrap()
    };
    // The frozen delivery branch is on origin.
    let frozen = git(&["push", "-u", "origin", "factory/credit-repairs"]);
    assert!(frozen.status.success(), "{}", String::from_utf8_lossy(&frozen.stderr));

    // GH #1353: publishing the parked tip under its own stable name
    // while the original lane stays checked out must succeed.
    let archive = "factory/credit-repairs-cas-parked";
    assert!(git(&["branch", archive]).status.success());
    let archived = git(&["push", "origin", archive]);
    assert!(archived.status.success(), "{}", String::from_utf8_lossy(&archived.stderr));
    // A different task name cannot receive HEAD through a refspec.
    for destination in ["factory/credit-repairs-cas-other", "factory/support-triage-cas-parked"] {
        let refused = git(&["push", "origin", &format!("HEAD:refs/heads/{destination}")]);
        assert!(!refused.status.success(), "{destination}");
    }

    // Next task on the per-task branch: commit and push both succeed.
    assert!(git(&["switch", "-c", "factory/credit-repairs-cas-1185"]).status.success());
    std::fs::write(wt_path.join("next.txt"), "next task\n").unwrap();
    assert!(git(&["add", "next.txt"]).status.success());
    let commit = git(&["commit", "-m", "next task"]);
    assert!(commit.status.success(), "{}", String::from_utf8_lossy(&commit.stderr));
    let push = git(&["push", "-u", "origin", "factory/credit-repairs-cas-1185"]);
    assert!(push.status.success(), "{}", String::from_utf8_lossy(&push.stderr));

    // It must not advance the frozen branch.
    let onto_frozen = git(&["push", "origin", "HEAD:refs/heads/factory/credit-repairs"]);
    assert!(!onto_frozen.status.success(), "the frozen branch must not move");
    let stderr = String::from_utf8_lossy(&onto_frozen.stderr);

    // Another worker's task branch, and a suffix that is not a task id,
    // stay refused at commit time.
    for foreign in ["factory/support-triage-cas-1185", "factory/credit-repairs-scratch"] {
        assert!(git(&["switch", "-c", foreign]).status.success(), "{foreign}");
        std::fs::write(wt_path.join("foreign.txt"), foreign).unwrap();
        assert!(git(&["add", "foreign.txt"]).status.success());
        let refused = git(&["commit", "-m", "foreign"]);
        assert!(!refused.status.success(), "{foreign} must be refused");
        let stderr = String::from_utf8_lossy(&refused.stderr);
    }

    let _ = crate::bounded_process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
        .current_dir(repo)
        .output();
}

/// Migration regression test for cas-2491 fix round 2: a repo that ran an
/// OLD (pre-fix) `cas factory` build has a guard-only, unconditional
/// `pre-commit` sitting in the shared/common hooks dir — exactly the
/// artifact found on the reporting machine (dated well before this fix).
/// Scoping alone (fix round 1) only stops *future* leaks; it does nothing
/// for that already-installed file, so `main` stays blocked forever
/// unless something removes it. This seeds that exact legacy artifact,
/// then asserts that installing the guard into a (separate) worker
/// worktree also cleans up the shared leftover, and a commit on `main`
/// in the primary checkout succeeds.
// app-test #[test]
pub fn install_worker_pre_commit_hook_cleans_up_legacy_guard_only_hook_in_shared_dir() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();

    // Seed the exact artifact the pre-fix installer left behind: an
    // unconditional guard written straight into the shared hooks dir,
    // with no chaining (no pre-existing project hook at the time).
    let shared_hooks_dir = repo.join(".git").join("hooks");
    std::fs::create_dir_all(&shared_hooks_dir).unwrap();
    let legacy_hook_path = shared_hooks_dir.join("pre-commit");
    std::fs::write(&legacy_hook_path, TeamsManager::WORKER_PRE_COMMIT_HOOK).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy_hook_path, std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    // Sanity check: before cleanup, main is indeed blocked by the legacy
    // artifact (guards against a fixture bug making this test vacuous).
    std::fs::write(repo.join("pre-fix-change.txt"), "x").unwrap();
    crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
    let blocked = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "should still be blocked before cleanup runs"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        !blocked.status.success(),
        "fixture bug: legacy guard should block main before install/cleanup runs"
    );

    // Install into a SEPARATE worker worktree — the cleanup must reach
    // into the shared dir regardless of which worktree triggered it.
    let wt_path = repo
        .parent()
        .unwrap()
        .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
    let add_out = crate::bounded_process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/legacy-cleanup-worker",
            &wt_path.to_string_lossy(),
            "main",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(add_out.status.success(), "git worktree add failed: {}", String::from_utf8_lossy(&add_out.stderr));

    TeamsManager::install_worker_pre_commit_hook(&wt_path)
        .expect("install should succeed and clean up the legacy shared guard");

    assert!(
        !legacy_hook_path.exists(),
        "legacy guard-only hook must be removed from the shared hooks dir"
    );

    // The owner's commit on main in the primary checkout must now succeed.
    std::fs::write(repo.join("post-fix-change.txt"), "y").unwrap();
    crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
    let main_commit = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "owner commit after legacy guard cleanup"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        main_commit.status.success(),
        "commit on main must succeed once the legacy shared guard is cleaned up; stderr: {}",
        String::from_utf8_lossy(&main_commit.stderr)
    );

    let _ = crate::bounded_process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
        .current_dir(repo)
        .output();
}

/// Same migration as above, but the legacy guard was chained onto a
/// pre-existing project hook (the `write_guard_alongside` shape): the
/// shared `pre-commit` has the project's own content followed by the Cassy
/// sourcing block, plus a sibling `pre-commit-cas-guard` file. Cleanup
/// must strip only the Cassy-appended portion and remove the sibling,
/// leaving the project's own hook content intact.
// app-test #[test]
pub fn install_worker_pre_commit_hook_cleans_up_legacy_guard_chained_onto_project_hook() {
    let tmp = make_git_repo_for_hook_test();
    let repo = tmp.path();

    let shared_hooks_dir = repo.join(".git").join("hooks");
    std::fs::create_dir_all(&shared_hooks_dir).unwrap();

    let project_hook_content = "#!/bin/sh\n# My existing project hook\necho project-hook-ran\n";
    let sibling_guard_path = shared_hooks_dir.join("pre-commit-cas-guard");
    std::fs::write(&sibling_guard_path, TeamsManager::WORKER_PRE_COMMIT_HOOK).unwrap();

    let chained_content = format!(
        "{project_hook_content}{}_cas_guard=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-commit-cas-guard\"\n\
         [ -f \"$_cas_guard\" ] && . \"$_cas_guard\"\n",
        TeamsManager::GUARD_SOURCING_HEADER,
    );
    let legacy_hook_path = shared_hooks_dir.join("pre-commit");
    std::fs::write(&legacy_hook_path, &chained_content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&legacy_hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&sibling_guard_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let wt_path = repo
        .parent()
        .unwrap()
        .join(format!("{}-wt", repo.file_name().unwrap().to_string_lossy()));
    let add_out = crate::bounded_process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "factory/legacy-cleanup-chained-worker",
            &wt_path.to_string_lossy(),
            "main",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(add_out.status.success(), "git worktree add failed: {}", String::from_utf8_lossy(&add_out.stderr));

    TeamsManager::install_worker_pre_commit_hook(&wt_path)
        .expect("install should succeed and clean up the chained legacy guard");

    assert!(
        !sibling_guard_path.exists(),
        "sibling pre-commit-cas-guard file must be removed"
    );
    let remaining = std::fs::read_to_string(&legacy_hook_path).unwrap();
    assert!(
        remaining.contains("My existing project hook"),
        "project hook content must survive cleanup: {remaining:?}"
    );
    assert!(
        !remaining.contains("Cassy factory worker guard"),
        "Cassy guard block must be fully stripped: {remaining:?}"
    );

    // The owner's commit on main must succeed (the remaining project
    // hook here is a no-op `echo`, so nothing else blocks it).
    std::fs::write(repo.join("post-fix-change.txt"), "z").unwrap();
    crate::bounded_process::Command::new("git").args(["add", "."]).current_dir(repo).output().unwrap();
    let main_commit = crate::bounded_process::Command::new("git")
        .args(["commit", "-m", "owner commit after chained legacy guard cleanup"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        main_commit.status.success(),
        "commit on main must succeed once the chained legacy guard is stripped; stderr: {}",
        String::from_utf8_lossy(&main_commit.stderr)
    );

    let _ = crate::bounded_process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt_path.to_string_lossy()])
        .current_dir(repo)
        .output();
}
