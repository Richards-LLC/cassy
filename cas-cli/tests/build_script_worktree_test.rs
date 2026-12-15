use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

fn run_git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git should start");
    assert_success("git", args, &output);
    String::from_utf8(output.stdout).expect("git output should be UTF-8")
}

fn assert_success(program: &str, args: &[&str], output: &Output) {
    assert!(
        output.status.success(),
        "{program} {args:?} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn cargo_bin() -> PathBuf {
    std::env::var_os("CARGO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cargo"))
}

fn run_cargo(package_root: &Path, target_dir: &Path, args: &[&str]) -> String {
    let manifest = package_root.join("Cargo.toml");
    let mut cargo_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    cargo_args.push("--offline".to_string());
    cargo_args.extend([
        "--manifest-path".to_string(),
        manifest.display().to_string(),
    ]);
    if args.first() != Some(&"generate-lockfile") {
        cargo_args.extend(["--target-dir".to_string(), target_dir.display().to_string()]);
    }
    let output = run_cargo_command(package_root, &cargo_args).expect("cargo should start");
    assert_success("cargo", args, &output);
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn run_cargo_command(package_root: &Path, cargo_args: &[String]) -> std::io::Result<Output> {
    let mut command = Command::new(cargo_bin());
    command
        .args(cargo_args)
        .current_dir(package_root)
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_NET_OFFLINE", "true")
        .env_remove("CAS_POSTHOG_API_KEY")
        .env_remove("CAS_SENTRY_DSN")
        .env_remove("POSTHOG_API_KEY")
        .env_remove("SENTRY_DSN")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("SCCACHE_") {
            command.env_remove(key);
        }
    }
    command.output()
}

fn cargo_run_hash(package_root: &Path, target_dir: &Path) -> String {
    let output = run_cargo(package_root, target_dir, &["run", "--quiet"]);
    output.trim().to_string()
}

fn assert_no_missing_input(output: &str) {
    assert!(
        !output.contains("Dirty") || !output.contains("missing"),
        "Cargo reported a missing rerun input:\n{output}"
    );
}

fn nested_cargo_skip_message(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let first_line = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no stderr output");
    format!("SKIP: nested cargo unavailable: {first_line}")
}

fn generate_lockfile_or_skip(package_root: &Path) -> bool {
    let manifest = package_root.join("Cargo.toml");
    let cargo_args = vec![
        "generate-lockfile".to_string(),
        "--offline".to_string(),
        "--manifest-path".to_string(),
        manifest.display().to_string(),
    ];
    match run_cargo_command(package_root, &cargo_args) {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            println!("{}", nested_cargo_skip_message(&output.stderr));
            false
        }
        Err(error) => {
            println!(
                "SKIP: nested cargo unavailable: {}",
                error
                    .to_string()
                    .lines()
                    .next()
                    .unwrap_or("cargo could not start")
            );
            false
        }
    }
}

#[test]
fn offline_fixture_registry_classifier_preserves_skip_message_shape() {
    assert_eq!(
        nested_cargo_skip_message(
            b"error: no matching package named `chrono` found\n\
              location searched: crates.io index"
        ),
        "SKIP: nested cargo unavailable: error: no matching package named `chrono` found"
    );
    assert_eq!(
        nested_cargo_skip_message(b"\n  error: could not execute process `sccache rustc -vV`\n"),
        "SKIP: nested cargo unavailable: error: could not execute process `sccache rustc -vV`"
    );
    assert_eq!(
        nested_cargo_skip_message(b""),
        "SKIP: nested cargo unavailable: no stderr output"
    );
}

fn create_fixture() -> (TempDir, PathBuf, PathBuf) {
    let repo = tempfile::tempdir().expect("fixture tempdir");
    let package = repo.path().join("cas-cli");
    let source = package.join("src");
    fs::create_dir_all(&source).expect("fixture source directory");
    // build.rs embeds docs/design/cli/init-*.capture.txt and requires the
    // directory; a tracked capture keeps it in the linked worktree too.
    let captures = repo.path().join("docs/design/cli");
    fs::create_dir_all(&captures).expect("fixture design capture directory");
    fs::write(
        captures.join("init-fixture.capture.txt"),
        "fixture capture\n",
    )
    .expect("fixture init capture");

    let production_build_script = std::env::current_dir()
        .expect("test current directory")
        .join("build.rs");
    assert!(
        production_build_script.is_file(),
        "resolve production build script from runtime current_dir(): {}",
        production_build_script.display()
    );
    // build.rs compiles `#[path = "src/..."]` modules from the package; copy
    // every one, so a module the build script gains cannot break the fixture.
    // pin: reads build.rs only to list the module files to copy; no assertion reads its text.
    let build_source = fs::read_to_string(&production_build_script).expect("read production build script");
    for module in build_source.lines().filter_map(|line| line.trim().strip_prefix("#[path = \"")?.strip_suffix("\"]")) {
        let destination = package.join(module);
        fs::create_dir_all(destination.parent().unwrap()).expect("fixture build-script module directory");
        fs::copy(production_build_script.parent().unwrap().join(module), destination)
            .expect("copy build-script module");
    }
    fs::copy(production_build_script, package.join("build.rs"))
        .expect("copy production build script");
    fs::write(
        package.join("Cargo.toml"),
        r#"[package]
name = "build-watch-fixture"
version = "0.1.0"
edition = "2024"
build = "build.rs"

[build-dependencies]
chrono = "0.4"
dotenvy = "0.15"
"#,
    )
    .expect("fixture manifest");
    fs::write(
        source.join("main.rs"),
        r#"fn main() {
    println!("{}", option_env!("CAS_GIT_HASH").unwrap_or("unknown"));
    println!("{}", option_env!("CAS_POSTHOG_API_KEY").unwrap_or("missing"));
}
"#,
    )
    .expect("fixture source");

    run_git(repo.path(), &["init", "-q", "-b", "main"]);
    run_git(repo.path(), &["config", "user.name", "CAS build test"]);
    run_git(
        repo.path(),
        &["config", "user.email", "cas-build-test@example.invalid"],
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-q", "-m", "fixture"]);

    let linked = repo.path().join("linked");
    run_git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );
    (repo, package, linked.join("cas-cli"))
}

#[test]
fn cargo_build_script_stays_fresh_and_tracks_worktree_transitions() {
    let (repo, normal_package, linked_package) = create_fixture();
    let normal_target = repo.path().join("target");
    let linked_target = repo.path().join("linked/target");
    // Generate each worktree's lockfile before the first build. Cargo creates
    // it lazily otherwise, which is itself a parent-inventory transition.
    if !generate_lockfile_or_skip(&normal_package) {
        return;
    }
    if !generate_lockfile_or_skip(&linked_package) {
        return;
    }

    fs::write(
        linked_package.join(".env"),
        "CAS_POSTHOG_API_KEY=package-initial\n",
    )
    .expect("create package-local optional .env before the first build");

    let normal_first = run_cargo(&normal_package, &normal_target, &["check"]);
    assert_no_missing_input(&normal_first);
    let normal_second = run_cargo(&normal_package, &normal_target, &["check"]);
    assert_no_missing_input(&normal_second);
    // The first build creates the previously-missing tests/ watch root. Cargo
    // must observe that transition once, then remain fresh on the next check.
    let normal_third = run_cargo(&normal_package, &normal_target, &["check"]);
    assert_no_missing_input(&normal_third);
    assert!(
        !normal_third.contains("Compiling build-watch-fixture"),
        "unchanged normal checkout reran its build script:\n{normal_third}"
    );

    let linked_first = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&linked_first);
    let linked_second = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&linked_second);
    let linked_third = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&linked_third);
    assert!(
        !linked_third.contains("Compiling build-watch-fixture"),
        "unchanged linked checkout reran its build script:\n{linked_third}"
    );
    let initial_env_output = cargo_run_hash(&linked_package, &linked_target);
    assert!(
        initial_env_output
            .lines()
            .any(|line| line == "package-initial"),
        "the initial package-local .env was not embedded:\n{initial_env_output}"
    );

    run_git(
        repo.path(),
        &["-C", "linked", "pack-refs", "--all", "--prune"],
    );
    run_cargo(&linked_package, &linked_target, &["check"]);
    let packed_hash = cargo_run_hash(&linked_package, &linked_target);

    let linked_repo = repo.path().join("linked");
    let old_linked_sha = run_git(&linked_repo, &["rev-parse", "refs/heads/linked"])
        .trim()
        .to_string();
    let tree = run_git(&linked_repo, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();
    let head_path = PathBuf::from(
        run_git(
            &linked_repo,
            &["rev-parse", "--path-format=absolute", "--git-path", "HEAD"],
        )
        .trim(),
    );
    let index_path = PathBuf::from(
        run_git(
            &linked_repo,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )
        .trim(),
    );
    let head_before = fs::read(&head_path).expect("read linked HEAD before update-ref");
    let index_before = fs::read(&index_path).expect("read linked index before update-ref");
    let new_linked_sha = run_git(
        &linked_repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &old_linked_sha,
            "-m",
            "packed-to-loose",
        ],
    )
    .trim()
    .to_string();
    run_git(
        &linked_repo,
        &[
            "update-ref",
            "refs/heads/linked",
            &new_linked_sha,
            &old_linked_sha,
        ],
    );
    assert_eq!(
        fs::read(&head_path).expect("read linked HEAD after update-ref"),
        head_before,
        "update-ref must not rewrite linked HEAD"
    );
    assert_eq!(
        fs::read(&index_path).expect("read linked index after update-ref"),
        index_before,
        "update-ref must not rewrite linked index"
    );
    let loose_transition = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&loose_transition);
    let loose_hash = cargo_run_hash(&linked_package, &linked_target);
    assert_ne!(
        loose_hash, packed_hash,
        "packed-to-loose branch update did not refresh embedded metadata"
    );

    let newer_linked_sha = run_git(
        &linked_repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &new_linked_sha,
            "-m",
            "loose-to-loose",
        ],
    )
    .trim()
    .to_string();
    run_git(
        &linked_repo,
        &[
            "update-ref",
            "refs/heads/linked",
            &newer_linked_sha,
            &new_linked_sha,
        ],
    );
    assert_eq!(
        fs::read(&head_path).expect("read linked HEAD after loose update-ref"),
        head_before,
        "updating a loose branch ref must not rewrite linked HEAD"
    );
    assert_eq!(
        fs::read(&index_path).expect("read linked index after loose update-ref"),
        index_before,
        "updating a loose branch ref must not rewrite linked index"
    );
    let loose_update = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&loose_update);
    let loose_update_hash = cargo_run_hash(&linked_package, &linked_target);
    assert_ne!(
        loose_update_hash, loose_hash,
        "updating an existing loose branch ref did not refresh embedded metadata"
    );

    let detached_sha = run_git(
        &linked_repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &newer_linked_sha,
            "-m",
            "detached-head",
        ],
    )
    .trim()
    .to_string();
    run_git(&linked_repo, &["checkout", "-q", "--detach", &detached_sha]);
    let detached_update = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&detached_update);
    let detached_hash = cargo_run_hash(&linked_package, &linked_target);
    assert_ne!(
        detached_hash, loose_update_hash,
        "checking out a detached HEAD did not refresh embedded metadata"
    );
    let detached_repeat = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&detached_repeat);
    assert!(
        !detached_repeat.contains("Compiling build-watch-fixture"),
        "unchanged detached HEAD reran its build script:\n{detached_repeat}"
    );

    fs::write(
        linked_package.join(".env"),
        "CAS_POSTHOG_API_KEY=package-updated\n",
    )
    .expect("update package-local optional .env");
    let package_env_update = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&package_env_update);
    let package_env_output = cargo_run_hash(&linked_package, &linked_target);
    assert!(
        package_env_output
            .lines()
            .any(|line| line == "package-updated"),
        "updating an existing package-local .env did not invalidate the build:\n{package_env_output}"
    );
    fs::remove_file(linked_package.join(".env")).expect("remove package-local optional .env");
    let package_env_delete = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&package_env_delete);
    let package_env_repeat = run_cargo(&linked_package, &linked_target, &["check"]);
    assert_no_missing_input(&package_env_repeat);
    assert!(
        !package_env_repeat.contains("Compiling build-watch-fixture"),
        "unchanged linked checkout after .env deletion reran its build script:\n{package_env_repeat}"
    );
}
