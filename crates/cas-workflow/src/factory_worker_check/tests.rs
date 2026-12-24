//! Pure worker-check logic and receipts. Capped runs reach the `cas` host's
//! target seed, so their tests live in cas-cli/src/workflow_app_tests.

use super::*;

mod receipt_reuse;

#[test]
fn slow_classification_keeps_emitting_progress_before_admission_gh_2121() {
    let (lines, received) = std::sync::mpsc::channel();
    // The classification blocks until worker-check itself writes a progress line, so the
    // wait is an event, not a guess; a silent worker-check times out here and fails.
    let progress_seen = with_classification_progress(std::time::Duration::from_millis(1), "cas",
        move |line| { let _ = lines.send(line.to_owned()); },
        || received.recv_timeout(std::time::Duration::from_secs(10)).is_ok());
    assert!(progress_seen, "worker-check wrote no progress line while classifying before admission");
}

#[test]
fn missing_supervisor_test_request_names_its_path() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("request.json");

    let error = read_supervisor_test_request(&path).unwrap_err().to_string();

    assert!(error.contains(path.to_str().unwrap()), "{error}");
}

/// cas-c53a: on btrfs and overlayfs `/proc/locks` can name a different
/// device than `stat`; a held FLOCK on the lane file's inode is still busy.
#[cfg(target_os = "linux")]
#[test]
fn lane_lock_on_another_device_number_is_still_busy_cas_c53a() {
    let locks = "1: FLOCK  ADVISORY  WRITE 4242 00:3e:918273 0 EOF\n\
                     2: -> FLOCK  ADVISORY  WRITE 4343 00:2f:555 0 EOF\n";
    assert!(super::flock_held_on_inode(locks, 918_273));
    assert!(!super::flock_held_on_inode(locks, 555), "a waiter does not hold the lock");
}

/// cas-3d04: Codex SIGKILLs the calling shell's process group when an
/// exec_command shell exits, so the detached runner must lead its own
/// session (and therefore its own process group).
#[cfg(unix)]
#[test]
fn detached_runner_leads_its_own_session_outside_the_callers_group() {
    // Own the process holding the capture pipe, with no shell descendant.
    let mut command = Command::new("sleep");
    command.arg("5");
    let mut child = spawn_detached(command).unwrap();
    let pid = child.id() as libc::pid_t;
    // SAFETY: plain process-id queries on our own live child.
    let (sid, pgid, caller_pgid) = unsafe { (libc::getsid(pid), libc::getpgid(pid), libc::getpgrp()) };
    child.kill().expect("kill the owned detached fixture");
    child.wait().expect("reap the fixture and close its output descriptors");
    assert_eq!(sid, pid, "detached runner must be a session leader");
    assert_eq!(pgid, pid, "detached runner must lead its own process group");
    assert_ne!(pgid, caller_pgid, "a kill of the caller's group must not reach it");
}

/// cas-6591: the detached log ends with the runner's exit status, so a
/// refused run cannot pass for one still in progress.
#[cfg(unix)]
#[test]
fn detached_runner_log_ends_with_the_runner_exit_code() {
    // `false` stands in for a runner that refuses: it exits 1.
    let args = vec!["-p".to_string(), "cas".into(), "--lib".into()];
    let output = detached_runner_command(Path::new("false"), Path::new("/cas-root"), &args, None)
        .output()
        .unwrap();
    let log = String::from_utf8(output.stdout).unwrap();
    assert_eq!(log, "worker-check: EXIT 1\n");
}

#[cfg(unix)]
#[test]
fn isolated_test_path_resolves_rust_tools_from_cargo_home_without_widening_path_cas_a937() {
    const CHILD: &str = "CAS_A937_PATH_CHILD";
    let test = "factory_worker_check::tests::isolated_test_path_resolves_rust_tools_from_cargo_home_without_widening_path_cas_a937";
    if let Some(fixture) = std::env::var_os(CHILD) {
        let fixture = PathBuf::from(fixture);
        let case = std::env::var("CAS_A937_CASE").unwrap();
        let home = fixture.join("home");
        let slots = fixture.join("slots");
        let cwd = fixture.join("worktree");
        if case == "missing" {
            assert!(isolated_test_path(Path::new("cargo"), &cwd, &slots).is_err());
        } else {
            let expected_bin = match case.as_str() {
                "toolchain" => fixture.join("rustup/toolchains/stable/bin"),
                "configured" => fixture.join("configured-cargo-home/bin"),
                "home" => home.join(".cargo/bin"),
                _ => panic!("unknown resolver fixture"),
            };
            let (private_bin, path) =
                isolated_test_path(Path::new("cargo"), &cwd, &slots).unwrap();
            for name in ["cargo", "rustc", "rustdoc"] {
                assert_eq!(
                    private_bin.path().join(name).canonicalize().unwrap(),
                    expected_bin.join(name).canonicalize().unwrap()
                );
            }
            assert!(!std::env::split_paths(&path).any(|entry| entry == expected_bin));
            let nextest_bin = if case == "toolchain" {
                home.join(".cargo/bin")
            } else {
                expected_bin
            };
            assert_eq!(
                private_bin
                    .path()
                    .join("cargo-nextest")
                    .canonicalize()
                    .unwrap(),
                nextest_bin.join("cargo-nextest").canonicalize().unwrap()
            );
        }
        std::fs::write(fixture.join(format!("{case}.done")), b"done").unwrap();
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let host_bin = fixture.path().join("host-bin");
    let launch_bin = fixture.path().join("launch-bin");
    let home = fixture.path().join("home");
    std::fs::create_dir_all(&host_bin).unwrap();
    std::fs::create_dir_all(&launch_bin).unwrap();
    std::fs::create_dir_all(fixture.path().join("slots")).unwrap();
    std::fs::create_dir_all(fixture.path().join("worktree")).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let install_rust_tools = |bin: &Path, names: &[&str]| {
        std::fs::create_dir_all(bin).unwrap();
        for name in names.iter().copied() {
            fake_cargo(&bin.join(name), "exit 0");
        }
    };
    let configured_bin = fixture.path().join("configured-cargo-home/bin");
    install_rust_tools(
        &configured_bin,
        &["cargo", "rustc", "rustdoc", "rustup", "cargo-nextest"],
    );
    let default_bin = home.join(".cargo/bin");
    install_rust_tools(
        &default_bin,
        &["cargo", "rustc", "rustdoc", "rustup", "cargo-nextest"],
    );
    let toolchain_bin = fixture.path().join("rustup/toolchains/stable/bin");
    install_rust_tools(&toolchain_bin, &["cargo", "rustc", "rustdoc"]);
    std::os::unix::fs::symlink(toolchain_bin.join("cargo"), launch_bin.join("cargo"))
        .unwrap();

    let run_case = |case: &str, path: &Path, cargo_home: Option<&Path>| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, fixture.path())
            .env("CAS_A937_CASE", case)
            .env("PATH", path)
            .env("HOME", &home);
        if let Some(cargo_home) = cargo_home {
            command.env("CARGO_HOME", cargo_home);
        } else {
            command.env_remove("CARGO_HOME");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "child test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fixture.path().join(format!("{case}.done")).is_file());
    };
    run_case("toolchain", &launch_bin, None);
    run_case("configured", &host_bin, configured_bin.parent());
    run_case("home", &host_bin, None);
    std::fs::remove_dir_all(&default_bin).unwrap();
    run_case("missing", &host_bin, None);
}

#[test]
fn worker_proof_diff_uses_integration_target_after_worker_push() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let base = fixture_head(&repo);
    git(&repo, &["update-ref", "refs/remotes/origin/epic/v42", &base]).unwrap();
    std::fs::write(repo.join("delivery.rs"), "fn changed() {}\n").unwrap();
    git(&repo, &["add", "."]).unwrap();
    git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "delivery"]).unwrap();
    git(&repo, &["update-ref", "refs/remotes/origin/factory/worker", "HEAD"]).unwrap();
    assert_eq!(proof_diff_base(&root, &repo, Some("epic/v42")).unwrap(), base);
}

#[test]
fn only_package_scoped_lib_or_tests_checks_are_accepted() {
    let args = |text: &str| {
        text.split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    for target in ["--lib", "--tests"] {
        assert_eq!(check_packages(&args(&format!("-p cas {target}"))).unwrap(), ["cas"]);
        assert!(check_packages(&args(&format!("{target} -p cas"))).is_some());
        // cas-23114: a compile names one crate; more is a workspace build in pieces.
        assert!(check_packages(&args(&format!("-p cas -p cas-pty {target}"))).is_none());
    }
    for invalid in [
        "--lib",
        "--tests",
        "-p cas",
        "-p '*' --tests",
        "-p cas --tests --lib",
        "-p cas --lib --tests",
        "-p cas --lib --lib",
        "-p cas --lib --all-targets",
        "-p cas --lib --workspace",
        "-p cas --lib --config x=y",
        "-p cas --tests --workspace",
        "-p cas --tests --config x=y",
        "-p cas --tests --tests",
        "-p --tests",
        "-p ../cas --tests",
    ] {
        assert!(check_packages(&args(invalid)).is_none(), "{invalid}");
    }
}

#[test]
fn targeted_nextest_allow_deny_matrix() {
    let words = |text: &str| {
        text.split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    for accepted in [
        "nextest run -p cas -E test(hooks::handlers)",
        "nextest run -p cas --lib -E test(=module::name)",
        "nextest run -p cas --test integration_factory -E test(worker)",
        "nextest run -p crossterm@0.25.0 --lib -E test(take_buffered)",
        "nextest run -p crate-name@1.0.0-rc.1+build.5 --test harness -E test(worker)",
    ] {
        assert!(allowed_args(&words(accepted)), "{accepted}");
    }
    let mut union = words("nextest run -p cas --lib -E");
    union.push("test(one) | test(two) & test(three)".into());
    assert!(allowed_args(&union));
    for refused in [
        "nextest run -p cas",
        "nextest run -p cas -E",
        "nextest run -p cas -E all()",
        "nextest run -p cas -E test()",
        "nextest run -p cas -E test(*)",
        "nextest run -p cas -E test(/.*/)",
        "nextest run -p cas -E !test(name)",
        "nextest run -p cas -E package(cas)",
        "nextest run -p cas -p cas --lib -E test(name)",
        "nextest run -p cas -p cas-pty --lib -E test(name)",
        "nextest run --workspace -E test(name)",
        "nextest run -p cas --release -E test(name)",
        "nextest run -p cas --tests -E test(name)",
        "nextest run -p cas --lib --test integration_factory -E test(name)",
        "nextest run -p cas --test one --test two -E test(name)",
        "nextest run -p cas --no-fail-fast",
        "nextest run -p cas --no-fail-fast -E test(name)",
        "nextest run -p cas -E test(name) --workspace",
        "test -p cas --lib name",
        "build -p cas",
        "nextest run -p '*' -E test(name)",
    ] {
        assert!(!allowed_args(&words(refused)), "{refused}");
    }
    for filter in [
        "",
        " ",
        "test(one) | all()",
        "test(one) & !test(two)",
        "test(one); echo bad",
        "test(one)\n",
    ] {
        let mut args = words("nextest run -p cas -E");
        args.push(filter.into());
        assert!(!allowed_args(&args), "{filter}");
    }
    for package in [
        "@0.25.0", "crossterm@", "crossterm@0.25", "crossterm@01.0.0",
        "crossterm@0.25.0@0.29.0", "crossterm@*", "crossterm@^0.25.0",
        "crossterm@0.25.0-", "crossterm@0.25.0+", "crossterm@0.25.0-01",
        "crossterm@0.25.0 other", "crossterm@0.25.0\n", "crossterm@0.25.0\0",
        "crossterm@0.25.0;echo", "crossterm@0.25.0$(echo)",
        "https://example.test/#crossterm@0.25.0",
    ] {
        let mut args = words("nextest run -p cas --lib -E test(name)");
        args[3] = package.into();
        assert!(!allowed_args(&args), "{package:?}");
    }
}

#[test]
fn harnesses_use_explicit_manifest_inventory() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"package\"]\n[workspace.package]\nversion = \"0.25.0\"\n",
    )
    .unwrap();
    let package = repo.path().join("package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\n[[test]]\nname = \"integration_factory\"\npath = \"harness.rs\"\n").unwrap();
    std::fs::write(package.join("harness.rs"), "// fixture").unwrap();
    let mut test = TargetedTest {
        package: "cas".into(),
        harness: Some("integration_factory".into()),
        filter: "test(worker)".into(),
    };
    validate_harness(repo.path(), &test).unwrap();
    for version in ["version = \"0.25.0\"", "version.workspace = true"] {
        std::fs::write(package.join("Cargo.toml"), format!(
            "[package]\nname = \"cas\"\n{version}\n[[test]]\nname = \"integration_factory\"\npath = \"harness.rs\"\n"
        )).unwrap();
        test.package = "cas@0.25.0".into();
        validate_harness(repo.path(), &test).unwrap();
        test.package = "cas@0.29.0".into();
        assert!(validate_harness(repo.path(), &test).is_err());
    }
    test.package = "cas".into();
    test.harness = Some("source_suite_alias".into());
    assert!(validate_harness(repo.path(), &test).is_err());
    test.harness = Some("integration_factory".into());
    std::fs::remove_file(package.join("harness.rs")).unwrap();
    assert!(validate_harness(repo.path(), &test).is_err());
    // Cargo auto-discovered targets (file stem, or dir with main.rs) are harnesses
    // unless the package sets autotests = false.
    std::fs::create_dir_all(package.join("tests/dir_suite")).unwrap();
    std::fs::write(package.join("tests/spec_resolver.rs"), "// fixture").unwrap();
    std::fs::write(package.join("tests/dir_suite/main.rs"), "// fixture").unwrap();
    std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\n").unwrap();
    for name in ["spec_resolver", "dir_suite"] {
        test.harness = Some(name.into());
        validate_harness(repo.path(), &test).unwrap();
    }
    test.harness = Some("missing_suite".into());
    assert!(validate_harness(repo.path(), &test).is_err());
    std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\nautotests = false\n").unwrap();
    test.harness = Some("spec_resolver".into());
    assert!(validate_harness(repo.path(), &test).is_err());
}

#[cfg(unix)]
/// cas-84b3: the fixture's HEAD, measured without the runner's own
/// `clean_head`. Expectations built with `clean_head` agreed with any
/// receipt it wrote, even one naming a short or wrong commit.
fn fixture_head(repo: &Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "git rev-parse HEAD failed");
    let head = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(
        head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "fixture HEAD must be a full commit id: {head}"
    );
    head
}

fn fixture_commit(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]).unwrap();
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    git(repo, &["add", "."]).unwrap();
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    )
    .unwrap();
}

fn fixture_commit_as(repo: &Path, message: &str) {
    git(repo, &["add", "-A"]).unwrap();
    git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            message,
        ],
    )
    .unwrap();
}

#[cfg(unix)]
fn fake_cargo(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn receipt_is_bound_to_worktree_and_exact_commit() {
    let root = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let repo = repo.path().canonicalize().unwrap();
    let head = "a".repeat(40);
    let path = receipt_path(root.path(), &repo, &head);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = CheckReceipt {
        no_default_features: false,
        target: None,
        head: head.clone(),
        repo: repo.clone(),
        packages: vec!["cas".into()],
        workspace: None,
        test: None,
    };
    std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(
        passing_receipt(root.path(), &repo, &head)
            .unwrap()
            .starts_with(&format!("check: PASS {head}"))
    );
    assert!(passing_receipt(root.path(), &repo, &"b".repeat(40)).is_none());
    assert!(passing_receipt(root.path(), root.path(), &head).is_none());
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cas\"\nversion = \"0.25.0\"\n").unwrap();
    record_passing_test_for_tests(root.path(), &repo, &head, "cas@0.29.0", "test(worker)");
    assert!(passing_test_packages(root.path(), &repo, &head).is_empty(),
        "a passing dependency version cannot cover the workspace crate");
    record_passing_test_for_tests(root.path(), &repo, &head, "cas@0.25.0", "test(worker)");
    assert_eq!(passing_test_packages(root.path(), &repo, &head), ["cas"]);
    assert_eq!(passing_test_receipts(root.path(), &repo, &head), [
        format!("test: PASS {head} cas@0.25.0 --lib test(worker) 1"),
        format!("test: PASS {head} cas@0.29.0 --lib test(worker) 1"),
    ], "receipt identities and audit lines must retain each exact version");
}

/// cas-23114: the queued form of a refused run keeps its isolated test
/// environment, so the queued run tests what the worker asked for.
#[test]
fn queued_run_keeps_its_isolated_test_environment() {
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(x)"].map(str::to_string);
    let test_env = ["HOME=/tmp/home".to_string(), "-CI".to_string()];
    assert_eq!(
        queue_command(Path::new("/cas root"), &args, Some(Path::new("/tmp/xdg")), &test_env),
        "mkdir -p target && cas factory worker-check --cas-root '/cas root' --isolated-test-env /tmp/xdg \
         --test-env HOME=/tmp/home --test-env -CI --detach -- nextest run -p cas --lib -E 'test(x)' \
         > target/worker-check.log 2>&1"
    );
}

#[test]
fn slow_and_leaky_tests_count_as_passes() {
    // cas-389d's run, refused after 80 seconds of passing tests.
    let real = "     Summary [  80.469s] 118 tests run: 118 passed (1 slow), 507 skipped\n";
    assert_eq!(passing_summary_count(real).unwrap(), 118);

    let proves = |second: &str, summary: &str| {
        let log = format!("        PASS [   0.010s] (1/2) cas gates::one\n        {second} [   3.651s] (2/2) cas gates::two\n     Summary [   3.700s] {summary}\n");
        assert!(unmatched_filter_terms("test(gates::one) | test(gates::two)", &log).is_empty(), "{log}");
        passing_run_proves((Path::new(""), ""), &passing_run_lines(&log), "cas", None, "test(gates::)", 2, None)
    };
    proves("LEAK", "2 tests run: 2 passed (1 leaky), 5 skipped").unwrap();
    proves("LEAK", "2 tests run: 2 passed (1 slow, 1 leaky), 5 skipped").unwrap();

    for refused in [
        "2 tests run: 1 passed (1 slow), 1 failed, 5 skipped",
        "2 tests run: 1 passed, 1 timed out, 5 skipped",
        "2 tests run: 2 passed (1 timed out), 5 skipped",
        "1/2 tests run: 1 passed, 5 skipped",
    ] {
        let error = proves("PASS", refused).unwrap_err().to_string();
        assert!(error.contains(refused), "{error}");
    }
}

/// B6: Rust worker-check (through `owner::acquire` and check receipt), JS/TS
/// worker-check admission, and target-cache ownership honor nondefault
/// `[worktrees] base_path` even when `.cas/worktrees` does not exist, while
/// still refusing checkouts outside that configured root.
#[cfg(unix)]
#[test]
fn worker_check_honors_nondefault_worktrees_base_path() {
    use std::os::unix::fs::PermissionsExt;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");

    let temp = tempfile::tempdir().unwrap();
    let main_repo = temp.path().join("main-repo");
    let cas_root = main_repo.join(".cas");
    let alt_root = temp.path().join("alt-worktrees");
    let wt = alt_root.join("worker-a");
    let outside = temp.path().join("outside-repo");
    for dir in [&cas_root, &wt, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // Deliberately do NOT create `cas_root.join("worktrees")`.
    assert!(!cas_root.join("worktrees").exists());

    let commit_fixture = |repo: &Path| {
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Fixture"][..],
            &["config", "user.email", "fixture@example.test"][..],
        ] {
            assert!(Command::new("git").args(args).current_dir(repo).status().unwrap().success());
        }
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        std::fs::write(repo.join("smoke.test.ts"), "export const ok = true;\n").unwrap();
        assert!(Command::new("git").args(["add", "."]).current_dir(repo).status().unwrap().success());
        assert!(
            Command::new("git")
                .args(["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"])
                .current_dir(repo)
                .status()
                .unwrap()
                .success()
        );
    };
    commit_fixture(&wt);
    commit_fixture(&outside);

    std::fs::write(
        cas_root.join("config.toml"),
        format!("[worktrees]\nbase_path = {:?}\n", alt_root.to_str().unwrap()),
    )
    .unwrap();

    let fake_cargo = temp.path().join("fake-cargo");
    std::fs::write(&fake_cargo, "#!/usr/bin/env bash\nexit 0\n").unwrap();
    let mut perms = std::fs::metadata(&fake_cargo).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_cargo, perms).unwrap();

    let args = ["-p", "demo", "--lib"].map(str::to_string);
    // Negative control: checkout outside configured alt_root is refused naming alt_root.
    let refused = execute_selection_at(&cas_root, &args, &outside, &fake_cargo, None, None, &[], false)
        .unwrap_err()
        .to_string();
    assert!(refused.contains(alt_root.to_str().unwrap()), "{refused}");

    // Positive control: checkout under alt_root passes admission, clean_head,
    // factory_target_cache::owner::acquire, and records a check receipt without .cas/worktrees.
    execute_selection_at(&cas_root, &args, &wt, &fake_cargo, None, None, &[], false)
        .expect("Rust worker-check must succeed end-to-end under nondefault worktrees.base_path");
    assert!(!cas_root.join("worktrees").exists());

    // JS/TS worker-check admission: outside returns IsolatedCheckoutRequired;
    // checkout under alt_root passes the IsolatedCheckoutRequired gate.
    let js_args = ["vitest", "smoke.test.ts"].map(str::to_string);
    let js_outside = super::javascript::execute(&cas_root, &js_args, &outside, &[]).unwrap_err();
    assert!(
        js_outside.downcast_ref::<super::javascript::IsolatedCheckoutRequired>().is_some(),
        "outside checkout must fail with IsolatedCheckoutRequired, got {js_outside:#}"
    );
    if let Err(js_wt) = super::javascript::execute(&cas_root, &js_args, &wt, &[]) {
        assert!(
            js_wt.downcast_ref::<super::javascript::IsolatedCheckoutRequired>().is_none(),
            "checkout under nondefault worktrees.base_path must not fail with IsolatedCheckoutRequired: {js_wt:#}"
        );
    }
}
