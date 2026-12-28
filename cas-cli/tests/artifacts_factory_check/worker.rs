#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn recycle_cleans_detached_capped_run_and_reports_real_lease_holder_cas_9f7b() {
    use std::time::{Duration, Instant};
    const NAME: &str = "workflow_app_tests::factory_worker_check::recycle_cleans_detached_capped_run_and_reports_real_lease_holder_cas_9f7b";
    const CHILD: &str = "CAS_9F7B_RUNNER";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let repo = root.join("worktrees/respawn-worker");
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set_current_dir(&repo);
        let id = std::fs::read_to_string(root.join("run-id")).unwrap();
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(respawn)"].map(str::to_owned);
        let result = crate::factory_worker_runs::monitor(&root, &id, || {
            execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None)
        });
        assert!(result.is_err(), "recycle must interrupt the owned build");
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let repo = root.join("worktrees/respawn-worker");
    fixture_commit(&repo);
    env.set_current_dir(&repo);
    fake_nextest(&root.join("cargo"), &[("cas", "respawn")], r#"exec python3 -c '
import os, pathlib, subprocess
root = pathlib.Path.cwd().parent.parent
if (root / "retry").exists():
    print("PASS [ 0.01s] cas respawn")
    print("     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped", flush=True)
else:
    child = subprocess.Popen(["sleep", "120"], close_fds=False)
    marker = root / "pids.ready"
    marker.write_text(f"{os.getpid()} {child.pid} {os.getpgid(os.getppid())}")
    marker.replace(root / "pids")
    child.wait()
'"#);
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut worker = cas_types::Agent::new_with_role("respawn-id".into(), "respawn-worker".into(), cas_types::AgentRole::Worker);
    worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    worker.metadata.insert("clone_path".into(), repo.display().to_string());
    agents.register(&worker).unwrap();
    let log = root.join("run.log");
    std::fs::write(&log, "").unwrap();
    let id = crate::factory_worker_runs::register(&root, &repo, &log, chrono::Utc::now()).unwrap().unwrap();
    std::fs::write(root.join("run-id"), &id).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .env(CHILD, &root).env_remove("VERIFIED_TEST_LOG");
    struct Owned {
        child: std::process::Child,
        marker: PathBuf,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            if let Ok(text) = std::fs::read_to_string(&self.marker) {
                let pids: Vec<i32> = text.split_whitespace().map(|pid| pid.parse().unwrap()).collect();
                // Only groups created by this fixture; never a host name scan.
                for group in [pids[0], pids[2]] { unsafe { libc::killpg(group, libc::SIGKILL); } }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    let mut owned = Owned { child: spawn_detached(command).unwrap(), marker: root.join("pids") };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !owned.marker.exists() && Instant::now() < deadline {
        assert!(owned.child.try_wait().unwrap().is_none(), "detached producer exited before Cargo");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pids: Vec<u32> = std::fs::read_to_string(&owned.marker).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
    let refusal = crate::factory_target_cache::owner::for_retirement(&root, &repo).err().expect("active build holds its target");
    assert_eq!(refusal.kind(), std::io::ErrorKind::WouldBlock);
    #[cfg(target_os = "linux")]
    {
        assert!(refusal.to_string().contains(&pids[0].to_string()), "{refusal}");
        assert!(!refusal.to_string().contains(&std::process::id().to_string()), "contender named as holder: {refusal}");
    }
    let mut app = crate::ui::factory::FactoryApp::for_test_at(root.clone());
    let pty = cas_mux::Pty::spawn("respawn-worker", cas_mux::PtyConfig {
        command: "sleep".into(), args: vec!["120".into()], cwd: Some(repo.clone()),
        env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty("respawn-worker", cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex).unwrap());
    app.shutdown_worker_for_recycle("respawn-worker").await.unwrap();
    assert!(!worker_group_has_live_members(pids[0] as i32), "Cargo descendants survived recycle");
    assert!(!worker_group_has_live_members(pids[2] as i32), "guard survived recycle");
    assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
    let run: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("worker-runs").join(format!("{id}.json"))).unwrap()).unwrap();
    assert!(run["finished_at"].is_string());
    assert_eq!(run["exit_code"], 1);
    std::fs::write(root.join("retry"), "").unwrap();
    let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(respawn)"].map(str::to_owned);
    execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None).unwrap();
}

#[cfg(unix)]
#[test]
fn supervisor_receipt_retry_reports_the_lane_holder_cas_ce10() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "receipt-supervisor");
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    let repo = root.join("worktrees/worker");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = 'widget'\nversion = '0.1.0'\n",
    ).unwrap();
    fixture_commit(&repo);
    let repo = repo.canonicalize().unwrap();
    let head = fixture_head(&repo);

    let agents = crate::store::open_agent_store(&root).unwrap();
    for (id, name, role) in [
        ("receipt-worker", "worker", cas_types::AgentRole::Worker),
        ("receipt-supervisor", "supervisor", cas_types::AgentRole::Supervisor),
    ] {
        agents
            .register(&cas_types::Agent::new_with_role(id.into(), name.into(), role))
            .unwrap();
    }
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = cas_types::Task::new("cas-ce10".into(), "Record a test receipt".into());
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();

    let log = env.home().join("selected.log");
    std::fs::write(&log, "PASS [ 0.01s] widget gear\nSummary [ 0.01s] 1 test run: 1 passed, 0 skipped\n").unwrap();
    let ran = Selection::parse(&["nextest","run","-p","widget","--lib","-E","test(gear)"].map(str::to_owned)).unwrap();
    register_fixture_execution(&root, &head, &ran, &log);
    let evidence = serde_json::json!({
        "head": head, "repo": repo, "log_path": log, "exit_code": 0,
        "cargo_args": ["nextest", "run", "-p", "widget", "--lib", "-E", "test(gear)"],
    }).to_string();
    let core = crate::mcp::CasCore::for_cli(root.clone());
    let record = || record_supervisor_test(&core, &task.id, &evidence);

    for expected in [
        Some(LaneLockKind::SupervisorReceipt),
        Some(LaneLockKind::CappedRun),
        None,
    ] {
        let _held = match expected {
            Some(LaneLockKind::SupervisorReceipt) => {
                lock_supervisor_receipt_lane(&root, &repo).unwrap()
            }
            Some(LaneLockKind::CappedRun) => {
                try_lock_lane_with_command(&root, &repo, "cargo check -p widget")
                    .unwrap()
                    .unwrap()
            }
            None => try_lock_lane(&root, &repo).unwrap().unwrap(),
        };
        let error = record().unwrap_err();
        let busy = error
            .downcast_ref::<LaneLockBusy>()
            .expect("receipt must be refused by the lane lock");
        assert_eq!(busy.0.as_ref().expect("held lane metadata").kind, expected);
        assert!(passing_test_packages(&root, &repo, &head).is_empty());
    }

    record().unwrap();
    assert_eq!(passing_test_packages(&root, &repo, &head), ["widget"]);
}

#[cfg(unix)]
#[test]
fn host_path_opt_out_is_reasoned_and_receipted_cas_a9fc() {
    let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
        let cas = crate::test_support::fake_cas_on_path();
        path_test_child(
            "host_path_opt_out_is_reasoned_and_receipted_cas_a9fc",
            cas.path(),
            cas.bin(),
        );
        return;
    };
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let cargo = dir.path().join("cargo");
    fake_nextest(
        &cargo, &[("cas", "selected")],
        r#"command -v cas > target/selected-cas || exit 23
    printf 'PASS [ 0.01s] cas selected\n     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
    );
    let args = [
        "nextest",
        "run",
        "-p",
        "cas",
        "--lib",
        "-E",
        "test(selected)",
    ]
    .map(str::to_string);
    env.set(
        HOST_PATH_OPT_OUT,
        "exercise operator-installed harness integration",
    );
    execute_at(&root, &args, &repo, &cargo).unwrap();
    let receipts = passing_test_receipts(&root, &repo, &fixture_head(&repo));
    assert!(
        receipts[0]
            .contains("[host PATH opt-out: exercise operator-installed harness integration]")
    );
    let selected = std::fs::read_to_string(repo.join("target/selected-cas")).unwrap();
    assert_eq!(Path::new(selected.trim()), PathBuf::from(bin).join("cas"));
    env.set(HOST_PATH_OPT_OUT, " ");
    let _ = execute_at(&root, &args, &repo, &cargo)
            .unwrap_err()
            .to_string();
    assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
}

#[cfg(unix)]
#[test]
fn private_fake_cas_fixture_preserves_process_path_cas_a9fc() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let original = std::env::var_os("PATH");
    let cas = crate::test_support::fake_cas_on_path();
    let found = Command::new("sh")
        .env("PATH", cas.path())
        .args(["-c", "command -v cas; cas"])
        .output()
        .unwrap();
    assert!(found.status.success());
    assert_eq!(
        String::from_utf8(found.stdout).unwrap().trim(),
        cas.bin().join("cas").to_str().unwrap()
    );
    assert_eq!(std::env::var_os("PATH"), original);
}

#[cfg(unix)]
#[test]
fn declared_loopback_database_url_reaches_javascript_children_gh2036() {
    use clap::Parser;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.remove("CAS_SESSION_ID");
    env.remove("LEGAL_TEST_DATABASE_URL");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("postgresql://postgres@127.0.0.1:{}/postgres", listener.local_addr().unwrap().port());
    let input = format!("LEGAL_TEST_DATABASE_URL={url}");
    for local in ["postgresql://localhost/db", "postgres://127.0.0.2/db", "postgresql://[::1]/db"] {
        assert!(javascript_test_environment_spec(&format!("TEST_DATABASE_URL={local}")).is_some());
    }
    for spec in [
        "TEST_DATABASE_URL=postgresql://db.example.invalid/db",
        "TEST_DATABASE_URL=postgresql://postgres:private@localhost/db",
        "TEST_DATABASE_URL=postgresql://localhost/db?host=db.example.invalid",
        "TEST_DATABASE_URL=postgresql://localhost/db#private",
        "TEST_DATABASE_URL=https://localhost/db",
        "DATABASE_URL=postgresql://localhost/db",
        "CAS_SESSION_ID=other", "PATH=/tmp", "HOME=/tmp",
    ] {
        assert!(validate_test_environment(&["node".into(), "--test".into(), "db.test.mjs".into()], &[spec.into()]).is_err());
    }
    for runner in ["node", "jest"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        std::fs::write(repo.join("package.json"), "{}\n").unwrap();
        let file = "database.integration.test.mjs";
        let source = |body: &str| format!(
            "import {{ test }} from 'node:test';\nimport assert from 'node:assert/strict';\nimport {{ appendFileSync }} from 'node:fs';\ntest('db-fixture', () => {{ {body} }});\n"
        );
        std::fs::write(repo.join(file), source("throw new Error('before correction');")).unwrap();
        fixture_commit_as(&repo, "integration fixture");
        std::fs::write(repo.join(file), source(&format!(
            "assert.equal(process.env.LEGAL_TEST_DATABASE_URL, {}); appendFileSync('target/database-runs', '1');",
            serde_json::to_string(&url).unwrap(),
        ))).unwrap();
        fixture_commit_as(&repo, "correct integration fixture");
        std::fs::create_dir_all(repo.join("target")).unwrap();
        if runner == "jest" {
            // Framework boundary: report skipped unless the actual child
            // receives this fixture input, matching the incident's predicate.
            std::fs::create_dir_all(repo.join("node_modules/.bin")).unwrap();
            fake_cargo(&repo.join("node_modules/.bin/jest"), &format!(r#"exec python3 - "$@" <<'JEST_PROBE'
import json, os, pathlib, sys
args = sys.argv[1:]
passed = os.environ.get('LEGAL_TEST_DATABASE_URL') == {}
if passed:
    with open('target/database-runs', 'a') as out: out.write('1')
report = {{'success': True, 'testResults': [{{'name': args[-1], 'status': 'passed',
    'assertionResults': [{{'fullName': 'db-fixture', 'status': 'passed' if passed else 'pending'}}]}}]}}
pathlib.Path(args[args.index('--outputFile') + 1]).write_text(json.dumps(report))
JEST_PROBE"#, serde_json::to_string(&url).unwrap()));
        }
        let mut argv = vec!["cas".to_string(), "factory".into(), "worker-check".into(),
            "--cas-root".into(), root.display().to_string(), "--test-env".into(), input.clone(),
            "--".into(), runner.into()];
        if runner == "node" { argv.push("--test".into()); }
        argv.push(file.into());
        let cli = crate::cli::Cli::parse_from(argv);
        let Some(crate::cli::Commands::Factory(factory)) = cli.command else { panic!("fixture factory command"); };
        let Some(crate::cli::factory::FactoryCommands::WorkerCheck { cargo_args, test_env, .. }) = factory.command else { panic!("fixture worker check"); };
        validate_test_environment(&cargo_args, &test_env).unwrap();
        let detached = detached_runner_command_with_run(Path::new("cas"), &root, &cargo_args, None, None, &test_env);
        assert!(detached.get_args().collect::<Vec<_>>().windows(2)
            .any(|pair| pair == [std::ffi::OsStr::new("--test-env"), std::ffi::OsStr::new(&input)]));
        execute_at_with_scope_and_environment(&root, &cargo_args, &repo, Path::new("unused-cargo"), None, None, &test_env).unwrap();
        assert_eq!(std::fs::metadata(repo.join("target/database-runs")).unwrap().len(), 1, "{runner}");
        assert!(std::env::var_os("LEGAL_TEST_DATABASE_URL").is_none(), "input is child-only");
        let head = fixture_head(&repo);
        let receipts = receipt_path(&root, &repo.canonicalize().unwrap(), &head);
        let receipt = std::fs::read_dir(receipts.parent().unwrap()).unwrap().next().unwrap().unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(receipt.path()).unwrap()).unwrap();
        let row = &receipt["test"]["stability"]["tests"][0];
        assert_eq!(row["path"], file);
        assert_eq!(row["name"], "db-fixture");
        assert_eq!(row["reason"], "changed-test");
        if runner == "node" {
            // Unknown static alias provenance must widen through the real
            // entry point while retaining the declared child-only fixture.
            std::fs::write(repo.join(file), format!(
                "import {{ describe, test }} from 'node:test';\nimport assert from 'node:assert/strict';\nimport {{ appendFileSync }} from 'node:fs';\n\
                     const suite = true ? describe : unknown;\nsuite('legal', () => {{ test('db-fixture', () => {{\n\
                     assert.equal(process.env.LEGAL_TEST_DATABASE_URL, {}); appendFileSync('target/database-runs', '1');\n}}); }});\n",
                serde_json::to_string(&url).unwrap(),
            )).unwrap();
            fixture_commit_as(&repo, "unknown conditional alias");
            std::fs::remove_file(repo.join("target/database-runs")).unwrap();
            execute_at_with_scope_and_environment(&root, &cargo_args, &repo, Path::new("unused-cargo"), None, None, &test_env).unwrap();
            assert_eq!(std::fs::metadata(repo.join("target/database-runs")).unwrap().len(), 1);
            let head = fixture_head(&repo);
            let receipts = receipt_path(&root, &repo.canonicalize().unwrap(), &head);
            let receipt = std::fs::read_dir(receipts.parent().unwrap()).unwrap()
                .map(|entry| serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap())
                .find(|receipt| receipt["head"] == head).unwrap();
            let widened = &receipt["test"]["widened"];
            assert_eq!(widened["scope"]["File"], file);
            assert!(widened["reason"].as_str().unwrap().starts_with("widened:"));
            assert!(std::env::var_os("LEGAL_TEST_DATABASE_URL").is_none());
        }
    }
}
