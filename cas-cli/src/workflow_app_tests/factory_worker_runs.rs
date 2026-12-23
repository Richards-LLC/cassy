//! `factory_worker_runs` through the `cas` application: the `cas factory
//! worker-check` command and its detached runner.

use crate::factory_worker_runs::*;
use chrono::Utc;
use std::path::{Path, PathBuf};

/// The `cas` CLI the worker-check tests drive.
struct Application;

trait WorkerCheckCli {
    fn execute_worker_check(&self, root: &Path, argv: &[&str]) -> anyhow::Result<()>;
}

impl WorkerCheckCli for Application {
    fn execute_worker_check(&self, root: &Path, argv: &[&str]) -> anyhow::Result<()> {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(argv.iter().copied()).unwrap();
        let Some(crate::cli::Commands::Factory(args)) = &cli.command else {
            panic!("factory command");
        };
        crate::cli::factory::execute(args, &cli, Some(root))
    }
}

fn fixture() -> (crate::test_env_guard::TestEnvGuard, PathBuf, PathBuf, PathBuf) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set_current_dir(&repo);
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut worker = cas_types::Agent::new_with_role(
        "run-worker-id".into(),
        "run-worker".into(),
        cas_types::AgentRole::Worker,
    );
    worker.factory_session = Some("run-session".into());
    worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    worker
        .metadata
        .insert("clone_path".into(), repo.display().to_string());
    agents.register(&worker).unwrap();
    let log = repo.join("run.log");
    std::fs::write(&log, "").unwrap();
    (env, root, repo, log)
}

#[test]
fn registered_job_notifies_its_worker_once_with_exit_and_log() {
    let (_env, root, repo, log) = fixture();
    let now = Utc::now();
    let id = register(&root, &repo, &log, now).unwrap().unwrap();
    bind(&root, &id, std::process::id()).unwrap();
    assert!(snapshot(&root, "run-worker", None, now).unwrap().running);
    assert!(
        !snapshot(&root, "another-worker", None, now)
            .unwrap()
            .running
    );
    let result = Application.execute_worker_check(&root, &[
        "cas",
        "factory",
        "worker-check",
        "--cas-root",
        root.to_str().unwrap(),
        "--completion-id",
        &id,
        "--",
        "invalid-producer-request",
    ]);
    assert!(result.is_err(), "keep the producer exit result");
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains(crate::factory_worker_check::CARGO_SHAPE),
        "execute the real capped producer validation"
    );
    let completed = snapshot(&root, "run-worker", None, now).unwrap();
    assert!(!completed.running);
    let completion = completed.completion.unwrap();
    assert_eq!(completion.exit_code, Some(1));
    assert_eq!(completion.log, log.canonicalize().unwrap());
    finish(&root, &id, 0, now).unwrap();
    reconcile(&root, Some("run-session"), now).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let rows = queue
        .peek_for_targets(&["run-worker"], Some("run-session"), 10)
        .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "a completed detached run owes its worker one durable wake"
    );
    assert!(
        rows[0].prompt.contains("EXIT 1") && rows[0].prompt.contains(log.to_str().unwrap())
    );
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
}

/// cas-c152 (GH #2094): direct `--detach` runs from a worker's package
/// directory (cas-6af4, worktree/hub-web) or from its task-owned scratch
/// checkout (cas-fbff) registered nothing, so their completion never woke
/// the worker. Both belong to that worker; the scratch run to its task.
/// The scratch run goes through the real detached launch: this test binary
/// stands in for `cas` and its capped producer runs a stand-in cargo.
#[test]
fn detached_runs_in_a_worker_package_or_its_task_scratch_wake_it_cas_c152() {
    const NAME: &str = "workflow_app_tests::factory_worker_runs::detached_runs_in_a_worker_package_or_its_task_scratch_wake_it_cas_c152";
    let argv = std::env::var("CAS_C152_ARGV").unwrap_or_default();
    match std::env::var("CAS_C152_CHILD").as_deref() {
        // `worker-check --detach > log 2>&1`, run from the scratch checkout.
        Ok("launch") => {
            let root = PathBuf::from(std::env::var("CAS_C152_ROOT").unwrap());
            let shim = PathBuf::from(std::env::var("CAS_C152_SHIM").unwrap());
            let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(=cas_c152_fixture)"].map(str::to_owned);
            crate::factory_worker_check::execute_detached_with(&shim, &root, &args, None, &[]).unwrap();
            return;
        }
        // The detached runner's `cas factory worker-check --completion-id <id> -- <args>`.
        Ok("produce") => {
            let argv: Vec<String> = argv.lines().map(str::to_owned).collect();
            let after = |flag: &str| argv[argv.iter().position(|arg| arg == flag).unwrap() + 1].clone();
            let root = PathBuf::from(after("--cas-root"));
            let id = after("--completion-id");
            let args = argv[argv.iter().position(|arg| arg == "--").unwrap() + 1..].to_vec();
            let cwd = std::env::current_dir().unwrap();
            let cargo = root.join("fake-cargo");
            let result = monitor(&root, &id, || {
                crate::factory_worker_check::execute_at(&root, &args, &cwd, &cargo)
            });
            std::process::exit(i32::from(result.is_err()));
        }
        _ => {}
    }
    let (mut env, root, repo, log) = fixture();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let lane = root.join("worktrees").join("run-worker");
    std::fs::create_dir_all(lane.join("hub-web")).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut worker = agents.get("run-worker-id").unwrap();
    worker.metadata.insert("clone_path".into(), lane.display().to_string());
    agents.update(&worker).unwrap();
    let now = Utc::now();
    let package = register(&root, &lane.join("hub-web"), &log, now).unwrap();

    let git = |args: &[&str]| assert!(crate::bounded_process::Command::new("git").args(args).current_dir(&repo)
        .status().unwrap().success(), "git {args:?}");
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\nrun.log\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "base"]);
    let head = String::from_utf8(crate::bounded_process::Command::new("git").args(["rev-parse", "HEAD"])
        .current_dir(&repo).output().unwrap().stdout).unwrap().trim().to_string();
    let mut task = cas_types::Task::new("cas-scratch".into(), "Scratch proof".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("run-worker".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let checkout = crate::factory_review_scratch::create(&root, &repo, "cas-scratch", None, &head).unwrap();

    use std::os::unix::fs::PermissionsExt;
    let script = |path: &Path, body: &str| {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(&root.join("fake-cargo"), "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'");
    let shim = root.join("cas-stand-in");
    script(&shim, &format!(
        "CAS_C152_ARGV=$(printf '%s\\n' \"$@\") CAS_C152_CHILD=produce exec \"$CAS_C152_EXE\" --exact {NAME} --nocapture --test-threads=1"
    ));
    let scratch_log = root.join("scratch-run.log");
    let output = std::fs::File::create(&scratch_log).unwrap();
    let exe = std::env::current_exe().unwrap();
    let launched = crate::bounded_process::Command::new(&exe)
        .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .current_dir(&checkout.path)
        .env("CAS_C152_CHILD", "launch")
        .env("CAS_C152_ROOT", &root)
        .env("CAS_C152_SHIM", &shim)
        .env("CAS_C152_EXE", &exe)
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .status()
        .unwrap();
    assert!(launched.success(), "{}", std::fs::read_to_string(&scratch_log).unwrap_or_default());
    // The detached run records its own completion; wait for that record.
    let scratch_repo = checkout.path.canonicalize().unwrap();
    let scratch_runs = || -> Vec<Run> {
        entries(&root).unwrap().into_iter().filter(|run| run.repo == scratch_repo).collect()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !scratch_runs().iter().any(|run| run.finished_at.is_some()) {
        assert!(std::time::Instant::now() < deadline, "the detached run never finished: {}",
            std::fs::read_to_string(&scratch_log).unwrap_or_default());
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let runs = scratch_runs();
    // Both shapes are judged together, so a red run reports each one.
    assert_eq!((package.is_some(), runs.len()), (true, 1), "package run, scratch run tracked");
    assert_eq!(load(&root, &package.clone().unwrap()).unwrap().worker, "run-worker");
    let run = &runs[0];
    assert_eq!((run.worker.as_str(), run.task.as_deref()), ("run-worker", Some("cas-scratch")));
    assert!(run.pid.is_some() && run.finished_at.is_some() && run.exit_code.is_some(), "{run:?}\n{}",
        std::fs::read_to_string(&scratch_log).unwrap_or_default());
    assert!(last_launch(&root, "run-worker-id", now, Utc::now()).unwrap().is_some(), "the real launch is on record");
    finish(&root, &package.unwrap(), 0, now).unwrap();
    reconcile(&root, Some("run-session"), now).unwrap();
    reconcile(&root, Some("run-session"), now).unwrap();
    let rows = crate::store::open_prompt_queue_store(&root).unwrap()
        .peek_for_targets(&["run-worker"], Some("run-session"), 10).unwrap();
    assert_eq!(rows.len(), 2, "one wake per completed run");
}
