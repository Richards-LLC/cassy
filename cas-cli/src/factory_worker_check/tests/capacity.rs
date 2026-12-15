//! Build admission, builder-slot and capacity-wait tests.

use super::*;

#[cfg(unix)]
fn capacity_test_root(base: &Path, cap: usize) -> PathBuf {
    let root = base.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!("[factory]\nmax_concurrent_builders={cap}\n"),
    )
    .unwrap();
    crate::store::open_agent_store(&root).unwrap().init().unwrap();
    crate::store::open_task_store(&root).unwrap().init().unwrap();
    root
}

#[cfg(unix)]
fn register_capacity_worker(
    root: &Path,
    worker_id: &str,
    worker_name: &str,
    task_id: &str,
    priority: cas_types::Priority,
    checkout: &Path,
) {
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Agent, AgentRole, Task, TaskStatus};

    let agents = open_agent_store(root).unwrap();
    let tasks = open_task_store(root).unwrap();
    let mut agent = Agent::new_with_role(
        worker_id.into(),
        worker_name.into(),
        AgentRole::Worker,
    );
    agent.factory_session = Some(format!("session-{worker_name}"));
    agent
        .metadata
        .insert("clone_path".into(), checkout.display().to_string());
    agents.register(&agent).unwrap();
    let mut task = Task::new(task_id.into(), "wait for a builder slot".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker_name.into());
    task.priority = priority;
    tasks.add(&task).unwrap();
    agents
        .try_claim(task_id, worker_id, 3600, Some("working"))
        .unwrap();
}

/// cas-fa0f (cas-de02 rollout 01a2001e:361-365): a refused detached run
/// exited and woke its worker, which re-armed a retry, each wake re-sending
/// its whole context. At a one-slot cap, real `--detach` launches now queue:
/// the second starts only after the first frees the slot, a producer killed
/// while queued is reported once, and each run wakes its worker once.
#[cfg(unix)]
#[test]
fn detached_runs_queue_for_one_slot_and_wake_once_cas_fa0f() {
    const NAME: &str = "factory_worker_check::tests::capacity::detached_runs_queue_for_one_slot_and_wake_once_cas_fa0f";
    let args = ["-p", "cas", "--lib"].map(str::to_owned);
    match std::env::var("CAS_FA0F_CHILD").as_deref() {
        // `cargo check ... > log 2>&1 &`, which the worker guard routes here.
        Ok("launch") => {
            let root = PathBuf::from(std::env::var("CAS_FA0F_ROOT").unwrap());
            let shim = PathBuf::from(std::env::var("CAS_FA0F_SHIM").unwrap());
            execute_detached_with(&shim, &root, &args, None, &[]).unwrap();
            return;
        }
        // The detached session's `cas factory worker-check --completion-id <id> -- <args>`.
        Ok("produce") => {
            let argv: Vec<String> = std::env::var("CAS_FA0F_ARGV").unwrap().lines().map(str::to_owned).collect();
            let after = |flag: &str| argv[argv.iter().position(|arg| arg == flag).unwrap() + 1].clone();
            let root = PathBuf::from(after("--cas-root"));
            let cwd = std::env::current_dir().unwrap();
            let cargo = root.join(format!("cargo-{}", cwd.file_name().unwrap().to_string_lossy()));
            let result = crate::factory_worker_runs::monitor(&root, &after("--completion-id"),
                || execute_at(&root, &args, &cwd, &cargo));
            std::process::exit(i32::from(result.is_err()));
        }
        _ => {}
    }
    use crate::store::{open_agent_store, open_prompt_queue_store, open_task_store};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let release = root.join("release");
    let workers = ["first", "second", "changed", "killed"];
    for name in workers {
        let repo = root.join("worktrees").join(name);
        fixture_commit(&repo);
        let mut worker = cas_types::Agent::new_with_role(format!("{name}-id"), name.into(), cas_types::AgentRole::Worker);
        worker.factory_session = Some("fa0f-session".into());
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.register(&worker).unwrap();
        let mut task = cas_types::Task::new(format!("cas-{name}"), "queued capped run".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some(name.into());
        tasks.add(&task).unwrap();
        agents.try_claim(&task.id, &worker.id, 3600, Some("working")).unwrap();
    }
    let started = root.join("first-started");
    fake_cargo(&root.join("cargo-first"), &format!(
        "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done", started.display(), release.display()));
    // Building before the first run frees its slot is the failure.
    fake_cargo(&root.join("cargo-second"), &format!("[ -f '{}' ] || exit 9", release.display()));
    fake_cargo(&root.join("cargo-killed"), "exit 0");
    let changed_started = root.join("changed-started");
    fake_cargo(&root.join("cargo-changed"), &format!("touch '{}'", changed_started.display()));
    let exe = std::env::current_exe().unwrap();
    let shim = root.join("cas-stand-in");
    fake_cargo(&shim, &format!(
        "CAS_FA0F_ARGV=$(printf '%s\\n' \"$@\") CAS_FA0F_CHILD=produce exec '{}' --exact {NAME} --nocapture --test-threads=1",
        exe.display()));
    let launch = |name: &str| {
        let log = root.join(format!("{name}.log"));
        let output = std::fs::File::create(&log).unwrap();
        let status = crate::bounded_process::Command::new(&exe)
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .current_dir(root.join("worktrees").join(name))
            .env("CAS_FA0F_CHILD", "launch").env("CAS_FA0F_ROOT", &root).env("CAS_FA0F_SHIM", &shim)
            .stdout(output.try_clone().unwrap()).stderr(output)
            .status().unwrap();
        assert!(status.success(), "{}", std::fs::read_to_string(&log).unwrap_or_default());
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            let logs = workers.map(|name| std::fs::read_to_string(root.join(format!("{name}.log"))).unwrap_or_default());
            assert!(std::time::Instant::now() < deadline, "{what}: {logs:#?}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let queued = |name: &str| crate::factory_capacity_wait::view(&root, &format!("{name}-id"), chrono::Utc::now()).unwrap().is_some();
    let run = |name: &str| crate::factory_worker_runs::snapshot(&root, name, None, chrono::Utc::now()).unwrap();
    let wakes = |name: &str| open_prompt_queue_store(&root).unwrap()
        .peek_for_targets(&[name], Some("fa0f-session"), 10).unwrap().len();

    launch("first");
    wait_for("first run holds the only slot", &|| started.exists());
    // Queue in a known order: an earlier equal-priority waiter goes first.
    launch("second");
    wait_for("second run queues", &|| queued("second"));
    launch("changed");
    wait_for("changed run queues", &|| queued("changed"));
    let changed_repo = root.join("worktrees/changed");
    let submitted_head = fixture_head(&changed_repo);
    std::fs::write(changed_repo.join("lib.rs"), "pub fn later_input() {}\n").unwrap();
    fixture_commit_as(&changed_repo, "source changed after submit");
    let later_head = fixture_head(&changed_repo);
    launch("killed");
    wait_for("killed run queues", &|| queued("killed"));
    for name in ["second", "killed"] {
        assert!(run(name).running && run(name).completion.is_none(), "{name} waits instead of exiting");
        assert_eq!(wakes(name), 0, "{name}: waiting sends no wake");
    }

    // SIGKILL the queued producer this test launched; the daemon's
    // detached-run scan reports it exactly once.
    let producer = std::fs::read_dir(root.join("worker-runs")).unwrap()
        .map(|entry| serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.unwrap().path()).unwrap_or_default()))
        .filter_map(Result::ok)
        .find(|run| run["worker"] == "killed").unwrap()["pid"].as_u64().unwrap() as i32;
    assert_eq!(unsafe { libc::kill(producer, libc::SIGKILL) }, 0);
    wait_for("killed producer exits", &|| !run("killed").running);
    for _ in 0..2 {
        crate::factory_worker_runs::reconcile(&root, Some("fa0f-session"), chrono::Utc::now()).unwrap();
    }
    assert_eq!(wakes("killed"), 1, "a run lost while queued is reported once");

    std::fs::write(&release, "").unwrap();
    wait_for("live runs finish", &|| ["first", "second", "changed"].iter().all(|name| run(name).completion.is_some()));
    crate::factory_worker_runs::reconcile(&root, Some("fa0f-session"), chrono::Utc::now()).unwrap();
    for name in ["first", "second"] {
        assert_eq!(run(name).completion.unwrap().exit_code, Some(0), "{name} ran after admission");
        let rows = open_prompt_queue_store(&root).unwrap()
            .peek_for_targets(&[name], Some("fa0f-session"), 10).unwrap();
        assert_eq!(rows.len(), 1, "{name}: exactly one completion wake");
        assert!(rows[0].prompt.contains("check: PASS "), "{name}: the wake carries the receipt");
    }
    assert!(!queued("second"), "admission ends the wait");
    assert_eq!(run("changed").completion.unwrap().exit_code, Some(1));
    assert!(!changed_started.exists(), "a queued run must not start Cargo on changed inputs");
    for head in [submitted_head, later_head] {
        assert!(passing_receipt(&root, &changed_repo, &head).is_none());
    }
}

/// Capacity is waiting for local resources, not a yielded task.
#[cfg(unix)]
#[tokio::test]
async fn capacity_refusals_keep_lease_and_escalate_once_cas_dd28() {
    use crate::mcp::{CasCore, CasService};
    use crate::store::{open_agent_store, open_supervisor_queue_store, open_task_store};
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::ContentBlock;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "capacity-fixture");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    env.set("CAS_ROOT", &root);
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    for (id, name, role) in [
        ("capacity-worker", "worker", AgentRole::Worker),
        ("capacity-supervisor", "capacity-lead", AgentRole::Supervisor),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some("capacity-fixture".into());
        agents.register(&agent).unwrap();
    }
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-dd28".into(), "wait for build capacity".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, "capacity-worker", 3600, Some("working")).unwrap();
    let lease = agents.get_lease(&task.id).unwrap().unwrap();
    let notices = open_supervisor_queue_store(&root).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("capacity-supervisor".into());
    let service = CasService::new(core, None);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);
    let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
    for _ in 0..3 {
        let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();

        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);
        assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), 0);
    }
    let result = service.factory(Parameters(serde_json::from_value(serde_json::json!({
        "action": "worker_status", "summary_mode": true,
    })).unwrap())).await.unwrap();
    let status = result.content.into_iter().filter_map(|content| match content {
        ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    // pin: capacity wait and next retry identify resource waiting to workers and supervisors.

    assert!(status.contains("max_concurrent_builders=1"), "{status}");
    assert_eq!(status.matches("Capacity wait:").count(), 1);
    let wait = crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().unwrap();
    let retry_at = wait.since + chrono::Duration::minutes(2);
    let repeated = crate::factory_capacity_wait::record_refusal(&root, &repo,
        "memory PSI some avg10 25% exceeds 10%", retry_at).unwrap().unwrap();
    assert_eq!(repeated.since, wait.since, "retry cannot reset the escalation deadline");
    assert_eq!(repeated.next_retry, retry_at + chrono::Duration::seconds(120));
    for (minutes, expected_pages) in [(19, 0), (20, 1), (21, 1), (30, 1)] {
        // The daemon uses this same reconciliation entry with wall time;
        // passing time here needs neither a sleep nor a fake store.
        crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"),
            wait.since + chrono::Duration::minutes(minutes)).unwrap();
        assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), expected_pages);
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);
    }
    // The actual deadline row must reach a quiet supervisor, not merely
    // exist in the outbox. Use its stored origin and the daemon's real
    // pane-wake policy; queue acceptance alone cannot prove AC3.
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(100).unwrap();
    let wake_rows: Vec<_> = rows.iter().filter(|row| row.source.starts_with("supervisor-notice:")).collect();
    assert_eq!(wake_rows.len(), 1, "one episode queues one supervisor wake row");
    let row = wake_rows[0];
    use crate::ui::factory::daemon::{FactoryDaemon, runtime::queue_and_events::{PaneWakeState, ToolCallEvidence}};
    let data = cas_factory::DirectorData::load_fast(&root).unwrap();
    let sender = FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None);
    let wake = FactoryDaemon::supervisor_wake_decision(
        &data, "capacity-lead", "capacity-lead", &sender, &row.source, &row.prompt,
        PaneWakeState { composer_dirty: false, ready_for_injection: true,
            silent_for: Some(std::time::Duration::from_secs(45)), tool_call: ToolCallEvidence::Idle },
        wait.since + chrono::Duration::minutes(30));
    assert!(wake.allowed, "deadline notice must wake a quiet supervisor: {}", wake.reason);
    drop(held);
    execute_at(&root, &args, &repo, &fake).unwrap();
    assert!(crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().is_none(), "admission clears the episode");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);

    // Explicit need uses the existing durable worker message immediately,
    // and consumes the same episode's later automatic escalation.
    let _held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("capacity-worker".into());
    let worker = CasService::new(core, None);
    let mut other = Agent::new_with_role(
        "other-supervisor".into(), "other-lead".into(), AgentRole::Supervisor,
    );
    other.factory_session = Some("other-session".into());
    agents.register(&other).unwrap();
    let mut last_need = None;
    for (target, consumes_notice) in [
        ("supervisor", true), ("other-lead", false), ("capacity-lead", true),
    ] {
        crate::factory_capacity_wait::admitted(&root, &repo).unwrap();
        assert!(execute_at(&root, &args, &repo, &fake).is_err());
        let mut explicit =
            crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now())
                .unwrap()
                .unwrap();
        // A stale admission reservation still belongs to the live episode.
        explicit.since -= chrono::Duration::minutes(6);
        explicit.next_retry = explicit.since + chrono::Duration::seconds(120);
        let explicit_path = std::fs::read_dir(root.join("capacity-waits"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        std::fs::write(explicit_path, serde_json::to_vec(&explicit).unwrap()).unwrap();
        assert!(
            crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now())
                .unwrap()
                .is_none(),
            "gap exceeds admission freshness"
        );
        let need = format!("Need storage assistance to repair the scratch volume ({target})");
        let delivered = worker
            .coordination(Parameters(
                serde_json::from_value(serde_json::json!({
                    "action": "message", "target": target, "task_id": task.id,
                    "blocker": true, "summary": "Storage repair needed", "message": need,
                }))
                .unwrap(),
            ))
            .await
            .unwrap();
        assert_ne!(delivered.is_error, Some(true), "{delivered:?}");
        let resolved_target = if target == "supervisor" { "capacity-lead" } else { target };
        assert_eq!(
            crate::store::open_prompt_queue_store(&root)
                .unwrap()
                .peek_all(100)
                .unwrap()
                .iter()
                .filter(|prompt| prompt.target == resolved_target && prompt.prompt.contains(&need))
                .count(),
            1,
            "exactly one explicit assistance page is durably queued"
        );
        let after_need = notices.pending_count("capacity-supervisor").unwrap();
        crate::factory_capacity_wait::reconcile(
            &root,
            Some("capacity-fixture"),
            explicit.since + chrono::Duration::minutes(25),
        )
        .unwrap();
        assert_eq!(
            notices.pending_count("capacity-supervisor").unwrap(),
            after_need + usize::from(!consumes_notice),
            "a blocker sent to {target} only consumes its owner's automatic notice"
        );
        last_need = Some((
            explicit.since, notices.pending_count("capacity-supervisor").unwrap(),
        ));
    }
    let (explicit_since, after_need) = last_need.unwrap();

    // A replacement lease cannot inherit an earlier wait or its deadline.
    assert!(agents.release_lease_if_owner_epoch(&task.id, "capacity-worker", lease.epoch, "new ownership generation").unwrap());
    agents.try_claim(&task.id, "capacity-worker", 3600, Some("resumed")).unwrap();
    assert!(crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().is_none());
    crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"), explicit_since + chrono::Duration::minutes(30)).unwrap();
    assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), after_need);
}

/// Nov 13 replay: load falls between load refusals and then below the
/// limit. Each refusal, worker_status and the 20-minute notice report the
/// load measured when they are produced, not the first or last refusal's.
#[cfg(unix)]
#[tokio::test]
async fn capacity_wait_reports_load_measured_at_each_report_cas_243a() {
    use crate::mcp::{CasCore, CasService};
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::ContentBlock;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // The guard is the subject here; the host fixture below supplies load.
    env.remove("CAS_FACTORY_BUILD_GUARD");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_FACTORY_SESSION", "capacity-fixture");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    env.set("CAS_ROOT", &root);
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    for (id, name, role) in [
        ("capacity-worker", "worker", AgentRole::Worker),
        ("capacity-supervisor", "capacity-lead", AgentRole::Supervisor),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some("capacity-fixture".into());
        agents.register(&agent).unwrap();
    }
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-243a".into(), "wait for load".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, "capacity-worker", 3600, Some("working")).unwrap();
    let proc = dir.path().join("proc");
    std::fs::create_dir_all(&proc).unwrap();
    let _host = crate::factory_build_guard::host_fixture::HostFixture::new(&root, &proc);
    let cpus = std::thread::available_parallelism().unwrap().get() as f64;
    let set_load = |load: f64| std::fs::write(proc.join("loadavg"), format!("{load:.2} 0 0 1/1 1\n")).unwrap();
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);

    let (first, second, live) = (cpus * 3.0 + 0.36, cpus * 2.0 + 0.64, cpus * 0.25);
    set_load(first);
    let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
    assert!(refused.contains(&format!("load {first:.2}")), "{refused}");
    set_load(second);
    let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
    assert!(refused.contains(&format!("load {second:.2}")) && !refused.contains(&format!("{first:.2}")), "{refused}");

    set_load(live);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("capacity-supervisor".into());
    let result = CasService::new(core, None).factory(Parameters(serde_json::from_value(serde_json::json!({
        "action": "worker_status", "summary_mode": true,
    })).unwrap())).await.unwrap();
    let status = result.content.into_iter().filter_map(|content| match content {
        ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    assert!(status.contains(&format!("load_1m={live:.2}")), "{status}");
    let wait = crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().unwrap();
    crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"),
        wait.since + chrono::Duration::minutes(20)).unwrap();
    let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(100).unwrap();
    let notice = notices.iter().find(|row| row.source.starts_with("supervisor-notice:")).expect("20-minute notice");
    assert!(notice.prompt.contains(&format!("load_1m={live:.2}")), "{}", notice.prompt);
}

#[cfg(unix)]
#[test]
fn higher_priority_capacity_waiter_gets_next_slot_and_lower_priority_progresses() {
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Agent, AgentRole, Priority, Task, TaskStatus};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\nmax_concurrent_builders=1\n",
    )
    .unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();

    let mut repos = Vec::new();
    for (worker_id, worker_name, task_id, priority) in [
        (
            "priority-p2-worker",
            "priority-p2",
            "cas-priority-p2",
            Priority::MEDIUM,
        ),
        (
            "priority-p0-worker",
            "priority-p0",
            "cas-priority-p0",
            Priority::CRITICAL,
        ),
    ] {
        let mut agent = Agent::new_with_role(
            worker_id.into(),
            worker_name.into(),
            AgentRole::Worker,
        );
        agent.factory_session = Some(format!("session-{worker_name}"));
        agents.register(&agent).unwrap();
        let mut task = Task::new(task_id.into(), "wait for a builder slot".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker_name.into());
        task.priority = priority;
        tasks.add(&task).unwrap();
        agents
            .try_claim(task_id, worker_id, 3600, Some("working"))
            .unwrap();
        let repo = root.join("worktrees").join(worker_name);
        fixture_commit(&repo);
        repos.push(repo);
    }

    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);
    let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
    let p2_wait = execute_at(&root, &args, &repos[0], &fake)
        .unwrap_err()
        .to_string();
    let p0_wait = execute_at(&root, &args, &repos[1], &fake)
        .unwrap_err()
        .to_string();
    drop(held);

    let p2_retried = execute_at(&root, &args, &repos[0], &fake)
        .err()
        .map(|error| error.to_string());
    let p0_admitted_first = execute_at(&root, &args, &repos[1], &fake).is_ok();
    let p2_admitted_after = execute_at(&root, &args, &repos[0], &fake).is_ok();

    // A long-waiting P2 ages into P0 and breaks ties by its earlier wait
    // time, so a stream of newly queued P0 work cannot starve it forever.
    let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
    execute_at(&root, &args, &repos[0], &fake).unwrap_err();
    execute_at(&root, &args, &repos[1], &fake).unwrap_err();
    let p2_wait_path = std::fs::read_dir(root.join("capacity-waits"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|wait| wait["worker_id"].as_str().map(str::to_owned))
                .as_deref()
                == Some("priority-p2-worker")
        })
        .unwrap();
    let mut p2_wait_record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&p2_wait_path).unwrap()).unwrap();
    p2_wait_record["since"] = serde_json::json!(
        (chrono::Utc::now() - chrono::Duration::minutes(45)).to_rfc3339()
    );
    p2_wait_record["next_retry"] = serde_json::json!(
        (chrono::Utc::now() - chrono::Duration::minutes(43)).to_rfc3339()
    );
    std::fs::write(&p2_wait_path, serde_json::to_vec(&p2_wait_record).unwrap()).unwrap();
    assert!(crate::factory_capacity_wait::view(&root, "priority-p2-worker", chrono::Utc::now()).unwrap().is_none());
    let aged = crate::factory_capacity_wait::record_refusal(
        &root, &repos[0], "retry after a gap longer than four minutes", chrono::Utc::now(),
    ).unwrap().unwrap();
    assert_eq!(aged.since, serde_json::from_value::<chrono::DateTime<chrono::Utc>>(p2_wait_record["since"].clone()).unwrap(), "retry preserves aging across the gap");
    assert!(aged.cause.starts_with("priority=P0"), "{}", aged.cause);
    drop(held);

    let p0_aged_p2_block = execute_at(&root, &args, &repos[1], &fake)
        .err()
        .map(|error| error.to_string());
    let p2_aged_admitted = execute_at(&root, &args, &repos[0], &fake).is_ok();
    let p0_admitted_after_aged_p2 = execute_at(&root, &args, &repos[1], &fake).is_ok();

    let mut failures = Vec::new();
    if !p2_wait.contains("priority=P2") {
        failures.push(format!("P2 refusal omitted its priority: {p2_wait}"));
    }
    if !p0_wait.contains("priority=P0") {
        failures.push(format!("P0 refusal omitted its priority: {p0_wait}"));
    }
    if !p2_retried
        .as_deref()
        .is_some_and(|message| message.contains("queued behind priority=P0"))
    {
        failures.push(format!("P2 retry was not queued behind P0: {p2_retried:?}"));
    }
    if !p0_admitted_first || !p2_admitted_after {
        failures.push("P0 did not go first while P2 later progressed".to_string());
    }
    if !p0_aged_p2_block
        .as_deref()
        .is_some_and(|message| message.contains("queued behind priority=P0"))
    {
        failures.push(format!("aged P2 did not precede fresh P0: {p0_aged_p2_block:?}"));
    }
    if !p2_aged_admitted || !p0_admitted_after_aged_p2 {
        failures.push("aged P2 or the following P0 failed to make progress".to_string());
    }
    assert!(
        failures.is_empty(),
        "priority admission failed: {}",
        failures.join("; ")
    );
}

#[cfg(unix)]
#[test]
fn one_higher_priority_waiter_does_not_reserve_multiple_free_slots() {
    use cas_types::Priority;

    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_BUILD_GUARD",
        "off",
    )]);
    let dir = tempfile::tempdir().unwrap();
    let root = capacity_test_root(dir.path(), 3);
    let lower_repo = root.join("worktrees/priority-lower");
    let higher_repo = root.join("worktrees/priority-higher");
    fixture_commit(&lower_repo);
    fixture_commit(&higher_repo);
    register_capacity_worker(
        &root,
        "lower-worker",
        "priority-lower",
        "cas-lower",
        Priority::MEDIUM,
        &lower_repo,
    );
    register_capacity_worker(
        &root,
        "higher-worker",
        "priority-higher",
        "cas-higher",
        Priority::CRITICAL,
        &higher_repo,
    );

    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);
    let slots = root.join("worker-check-slots");
    let occupied = (0..3).map(|_| acquire_slot(&slots, 3).unwrap()).collect::<Vec<_>>();
    assert!(execute_at(&root, &args, &higher_repo, &fake).is_err());
    drop(occupied);

    // One occupied slot leaves two available; one higher-ranked waiter
    // consumes one of them, so the lower-ranked build can use the other.
    let occupied = acquire_slot(&slots, 3).unwrap();
    let lower_result = execute_at(&root, &args, &lower_repo, &fake);
    drop(occupied);
    assert!(
        lower_result.is_ok(),
        "one free slot remains beyond the higher-priority waiter's demand: {lower_result:?}"
    );
}

#[cfg(unix)]
#[test]
fn expired_capacity_wait_does_not_block_lower_priority_build() {
    use cas_types::Priority;

    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_BUILD_GUARD",
        "off",
    )]);
    let dir = tempfile::tempdir().unwrap();
    let root = capacity_test_root(dir.path(), 1);
    let lower_repo = root.join("worktrees/priority-lower");
    let higher_repo = root.join("worktrees/priority-higher");
    fixture_commit(&lower_repo);
    fixture_commit(&higher_repo);
    register_capacity_worker(
        &root,
        "lower-worker",
        "priority-lower",
        "cas-lower",
        Priority::MEDIUM,
        &lower_repo,
    );
    register_capacity_worker(
        &root,
        "higher-worker",
        "priority-higher",
        "cas-higher",
        Priority::CRITICAL,
        &higher_repo,
    );

    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);
    let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
    assert!(execute_at(&root, &args, &higher_repo, &fake).is_err());
    drop(held);

    let wait_path = std::fs::read_dir(root.join("capacity-waits"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|wait| wait["worker_id"].as_str().map(str::to_owned))
                .as_deref()
                == Some("higher-worker")
        })
        .unwrap();
    let expired = chrono::Utc::now() - chrono::Duration::minutes(5);
    let mut wait: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&wait_path).unwrap()).unwrap();
    wait["next_retry"] = serde_json::json!(expired.to_rfc3339());
    std::fs::write(&wait_path, serde_json::to_vec(&wait).unwrap()).unwrap();

    assert!(
        execute_at(&root, &args, &lower_repo, &fake).is_ok(),
        "an expired higher-priority wait must not refuse the lower build"
    );
    assert!(
        crate::factory_capacity_wait::view(&root, "higher-worker", chrono::Utc::now())
            .unwrap()
            .is_none(),
        "an admission-expired wait is no longer shown as queued"
    );
    crate::factory_capacity_wait::reconcile(
        &root,
        Some("session-priority-higher"),
        chrono::Utc::now(),
    )
    .unwrap();
    assert!(
        wait_path.exists(),
        "reconciliation must retain escalation history for a live task lease"
    );
}

#[cfg(unix)]
#[test]
fn capacity_binding_skips_missing_task_lease_cas_2083() {
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Priority, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = capacity_test_root(dir.path(), 1);
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    register_capacity_worker(
        &root,
        "worker-id",
        "worker",
        "cas-live",
        Priority::MEDIUM,
        &repo,
    );
    let agents = open_agent_store(&root).unwrap();
    agents
        .try_claim("cas-missing", "worker-id", 3600, Some("orphaned lease"))
        .unwrap();
    let wait = crate::factory_capacity_wait::record_refusal(
        &root,
        &repo,
        "fixture capacity refusal",
        chrono::Utc::now(),
    )
    .expect("missing task leases are skipped")
    .unwrap();
    assert_eq!(wait.task_id, "cas-live");
    assert!(
        agents.get_lease("cas-missing").unwrap().is_some(),
        "scanning does not mutate leases"
    );
    assert_eq!(
        open_task_store(&root)
            .unwrap()
            .get("cas-live")
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
}

#[cfg(unix)]
#[test]
fn unresolved_capacity_wait_binding_does_not_abort_build() {
    use cas_types::Priority;

    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = capacity_test_root(dir.path(), 1);
    let shared_repo = root.join("worktrees/shared");
    fixture_commit(&shared_repo);
    register_capacity_worker(
        &root,
        "worker-one",
        "worker-one",
        "cas-one",
        Priority::MEDIUM,
        &shared_repo,
    );
    register_capacity_worker(
        &root,
        "worker-two",
        "worker-two",
        "cas-two",
        Priority::MEDIUM,
        &shared_repo,
    );

    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "printf called >> \"$PWD/target/cargo-ran\"\nexit 0");
    std::fs::create_dir_all(shared_repo.join("target")).unwrap();
    let args = ["-p", "cas", "--lib"].map(str::to_string);

    let result = execute_at(&root, &args, &shared_repo, &fake);
    assert!(
        result.is_ok(),
        "ambiguous capacity-wait binding should warn and continue: {result:?}"
    );
    assert!(
        shared_repo.join("target/cargo-ran").exists(),
        "Cargo still runs when task ownership cannot be resolved"
    );
    std::fs::remove_file(shared_repo.join("target/cargo-ran")).unwrap();
    std::fs::create_dir_all(root.join("capacity-waits")).unwrap();
    std::fs::write(root.join("capacity-waits/broken.json"), b"{not json").unwrap();
    let result = execute_at(&root, &args, &shared_repo, &fake);
    assert!(
        result.is_ok(),
        "episode-clear failure must not abort an admitted build: {result:?}"
    );
    assert!(
        shared_repo.join("target/cargo-ran").exists(),
        "admitted Cargo still runs"
    );
}

#[cfg(unix)]
#[test]
fn concurrent_processes_respect_cap_and_audit_slot_lifetime() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    const CHILD: &str = "CAS_WORKER_CAP_PROCESS_FIXTURE";
    const NAME: &str = "factory_worker_check::tests::capacity::concurrent_processes_respect_cap_and_audit_slot_lifetime";
    if let Some(input) = std::env::var_os(CHILD) {
        println!(); // Separate machine-readable lines from libtest's test-name prefix.
        let paths: Vec<PathBuf> = serde_json::from_str(&input.to_string_lossy()).unwrap();
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"]
            .map(str::to_string);
        match execute_at(&paths[0], &args, &paths[1], &paths[2]) {
            Ok(()) => println!("RUNNER_RESULT admitted"),
            Err(error) => println!("RUNNER_RESULT refused: {error:#}"),
        }
        return;
    }
    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders = 2\n").unwrap();
    let fake = dir.path().join("fake-cargo");
    // A per-payload FIFO holds admitted slots until all N+1 processes
    // answer. Cargo's verified wrapper deliberately gives it null stdin.
    fake_cargo(&fake, r#"printf 'PAYLOAD_STARTED\n'
IFS= read -r release < target/release.fifo
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut children = Vec::new();
    let mut readers = Vec::new();
    let mut releases = Vec::new();
    for index in 0..3 {
        let repo = root.join(format!("worktrees/worker-{index}"));
        fixture_commit(&repo);
        std::fs::create_dir(repo.join("target")).unwrap();
        let fifo = repo.join("target/release.fifo");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        // Hold both ends so opening/writing cannot block during failure
        // cleanup, even for the refused child which never opens its FIFO.
        releases.push(std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, serde_json::to_string(&[&root, &repo, &fake]).unwrap())
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit())
            .spawn().unwrap();
        let output = child.stdout.take().unwrap();
        let sender = sender.clone();
        readers.push(std::thread::spawn(move || {
            let mut lines = Vec::new();
            for line in std::io::BufReader::new(output).lines() {
                let line = line.unwrap();
                if line == "PAYLOAD_STARTED" || line.starts_with("RUNNER_RESULT refused:") {
                    sender.send((index, line.clone())).unwrap();
                }
                lines.push(line);
            }
            lines
        }));
        children.push(child);
    }
    let mut events = Vec::new();
    for _ in 0..3 {
        match receiver.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(event) => events.push(event),
            Err(_) => break,
        }
    }
    // Release before assertions, including a failed handshake, so no
    // payload survives a failed regression.
    for (index, release) in releases.iter_mut().enumerate() {
        if events.len() != 3 || events.iter().any(|(child, line)|
            *child == index && line == "PAYLOAD_STARTED")
        {
            let _ = writeln!(release, "release");
        }
    }
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let logs: Vec<_> = readers.into_iter().map(|reader| reader.join().unwrap()).collect();
    assert_eq!(events.len(), 3, "all runner processes must answer: {logs:?}");
    assert_eq!(events.iter().filter(|(_, line)| line == "PAYLOAD_STARTED").count(), 2);
    let (_, refusal) = events.iter().find(|(_, line)| line.starts_with("RUNNER_RESULT refused:")).unwrap();

    assert!(refusal.contains("max_concurrent_builders=2"), "{refusal}");
    let mut held_slots = Vec::new();
    for lines in logs.iter().filter(|lines| lines.iter().any(|line| line == "PAYLOAD_STARTED")) {
        // pin: AC3 audit records bind admission/release UTC to one slot,
        // rather than inferring a build lifetime from a reused log inode.
        let stamps: Vec<serde_json::Value> = lines.iter()
            .filter_map(|line| line.strip_prefix("worker-check slot: "))
            .map(|json| serde_json::from_str(json).unwrap()).collect();
        assert_eq!(stamps.len(), 2, "missing admission/release audit: {lines:?}");
        assert_eq!(stamps[0]["event"], "admitted");
        assert_eq!(stamps[1]["event"], "released");
        assert_eq!(stamps[0]["slot"], stamps[1]["slot"]);
        let slot = stamps[0]["slot"].as_u64().unwrap();
        assert!(slot < 2);
        held_slots.push(slot);
        let admitted = chrono::DateTime::parse_from_rfc3339(stamps[0]["utc"].as_str().unwrap()).unwrap();
        let released = chrono::DateTime::parse_from_rfc3339(stamps[1]["utc"].as_str().unwrap()).unwrap();
        assert_eq!(admitted.offset().local_minus_utc(), 0);
        assert!(admitted <= released);
    }
    held_slots.sort_unstable();
    assert_eq!(held_slots, [0, 1]);
    // A subsequent process can acquire a released slot.
    assert!(acquire_slot(&root.join("worker-check-slots"), 2).is_ok());
}

/// cas-39f3: `git status` refreshes a stat-dirty index and rewrites it
/// under `index.lock`; SIGKILL during that write leaves a zero-byte lock
/// (reproduced: a kill 0.86 s into status on a 5,450-file checkout). The
/// runner only reads git state, so a builder-cap refusal, like every other
/// path, must not take the optional index lock at all.
#[cfg(unix)]
/// cas-d95c: a verifier's named-test run at a bound head is admitted
/// against the same builder cap as a worker check, in a checkout under the
/// counted worktrees root, instead of running as uncounted plain Cargo.
#[test]
fn verifier_tests_are_admitted_against_the_builder_cap_cas_d95c() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("project");
    fixture_commit(&repo);
    let head = git(&repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\nmax_concurrent_builders = 1\n",
    )
    .unwrap();
    let slots = root.join("worker-check-slots");
    std::fs::create_dir_all(&slots).unwrap();
    let _held = acquire_slot(&slots, 1).unwrap();
    // Exercise the real verifier-test CLI transport before capped admission.
    use clap::Parser;
    let cli = crate::cli::Cli::try_parse_from([
        "cas", "factory", "verifier-test", "--cas-root", root.to_str().unwrap(),
        "--task-id", "cas-proof", "--head", &head, "--",
        "nextest", "run", "-p", "crossterm@0.25.0", "--lib", "-E", "test(take_buffered)",
    ]).unwrap();
    let Some(crate::cli::Commands::Factory(factory)) = cli.command else { panic!("factory command") };
    let Some(crate::cli::factory::FactoryCommands::VerifierTest { cargo_args: args, .. }) = factory.command else { panic!("verifier-test command") };

    crate::store::init_cas_dir(&repo).unwrap();
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&crate::types::Task::new("cas-proof".into(), "proof".into()))
        .unwrap();
    let error = execute_verifier_at(
        &root,
        "cas-proof",
        None,
        &head,
        &args,
        &repo,
        Path::new("/nonexistent/cargo"),
        None,
    )
    .expect_err("the only builder slot is held");
    assert!(
        error.to_string().contains("max_concurrent_builders=1"),
        "{error}"
    );
    let run = std::fs::read_dir(root.join("review-scratch/cas-proof"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        git(&run.join("repo"), &["rev-parse", "HEAD"])
            .unwrap()
            .trim(),
        head
    );

    let unnamed: Vec<String> = ["nextest", "run", "-p", "cas"]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    let error = execute_verifier_at(
        &root,
        "cas-proof",
        None,
        &head,
        &unnamed,
        &repo,
        Path::new("/nonexistent/cargo"),
        None,
    )
    .expect_err("verifiers run named tests only");
}

#[test]
fn builder_cap_refusal_never_takes_the_index_lock_cas_39f3() {
    use std::os::unix::fs::MetadataExt;
    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders = 1\n").unwrap();
    let repo = root.join("worktrees/worker-39f3");
    fixture_commit(&repo);
    std::fs::create_dir(repo.join("target")).unwrap();
    // Stat-dirty but content-clean: a plain `git status` would refresh
    // and rewrite the index here.
    std::fs::File::options()
        .write(true)
        .open(repo.join(".gitignore"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
        .unwrap();
    let index = repo.join(".git/index");
    let before = std::fs::metadata(&index).unwrap().ino();
    let slots = root.join("worker-check-slots");
    std::fs::create_dir_all(&slots).unwrap();
    let _held = acquire_slot(&slots, 1).unwrap();

    let args: Vec<String> = ["-p", "cas", "--lib"].iter().map(|arg| arg.to_string()).collect();
    let error = execute_at(&root, &args, &repo, Path::new("/nonexistent/cargo"))
        .expect_err("the only builder slot is held");
    assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
    assert!(!repo.join(".git/index.lock").exists(), "the refusal left an index.lock");
    assert_eq!(
        std::fs::metadata(&index).unwrap().ino(),
        before,
        "the runner rewrote the index (took the optional index lock)"
    );
    // cas-45cd (GH #2165): a capacity-wait retry of a named test at an
    // unchanged tip is refused before any changed-test classification.
    let named: Vec<String> = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(capacity_wait)"]
        .iter().map(|arg| arg.to_string()).collect();
    stability::rust::CLASSIFICATIONS.set(0);
    for _ in 0..2 {
        let error = execute_at(&root, &named, &repo, Path::new("/nonexistent/cargo"))
            .expect_err("the only builder slot is held");
        assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
    }
    assert_eq!(stability::rust::CLASSIFICATIONS.get(), 0, "capacity refusal classified changed tests first");
}

/// cas-a8dc: a slot is an flock on an open file description. A child
/// that another test thread forks holds a copy of every descriptor until
/// it execs (O_CLOEXEC closes it only then), so under a parallel
/// `cargo test` the slot could stay held past `drop(first)`. The body runs
/// alone in a re-executed test process, where nothing else forks.
#[test]
fn slots_enforce_cap_and_release_when_closed() {
    const CHILD: &str = "CAS_WORKER_SLOT_CAP_CHILD";
    const NAME: &str = "factory_worker_check::tests::capacity::slots_enforce_cap_and_release_when_closed";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire_slot(dir.path(), 2).unwrap();
        let second = acquire_slot(dir.path(), 2).unwrap();
        let refusal = acquire_slot(dir.path(), 2).unwrap_err().to_string();

        assert!(refusal.contains("max_concurrent_builders=2"), "{refusal}");
        drop(first);
        assert!(acquire_slot(dir.path(), 2).is_ok());
        drop(second);
        assert!(acquire_slot(dir.path(), 0).is_err());
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), NAME);
}

#[cfg(unix)]
#[test]
fn daemon_grandchild_cannot_retain_slot_after_runner_exit() {
    const FIXTURE: &str = "CAS_WORKER_SLOT_DAEMON_FIXTURE";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let root = PathBuf::from(root);
        let _slot = acquire_slot(&root, 1).unwrap();
        let lane = lock_file(&root.join("lane.lock")).unwrap();
        lane.lock_exclusive().unwrap();
        // Model a compiler wrapper which starts a long-lived daemon.
        let status = Command::new("sh")
            .args([
                "-c",
                "sleep 2 >/dev/null 2>&1 & echo $! > \"$1/grandchild.pid\"",
                "fixture",
            ])
            .arg(&root)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "factory_worker_check::tests::capacity::daemon_grandchild_cannot_retain_slot_after_runner_exit", "--nocapture"])
        .env(FIXTURE, dir.path()).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(
        &String::from_utf8_lossy(&output.stdout),
        "factory_worker_check::tests::capacity::daemon_grandchild_cannot_retain_slot_after_runner_exit",
    );
    let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal zero only observes the fixture's captured child PID.
    let live = unsafe { libc::kill(pid, 0) } == 0;
    let slot_available = acquire_slot(dir.path(), 1).is_ok();
    let lane = lock_file(&dir.path().join("lane.lock")).unwrap();
    let lane_available = lane.try_lock_exclusive().is_ok();
    // Stop only the grandchild PID captured by this fixture.
    let _ = Command::new("kill").arg(pid.to_string()).status();
    assert!(live, "daemon must still be live after the runner exits");
    assert!(slot_available, "daemon must not retain the builder slot");
    assert!(lane_available, "daemon must not retain the lane lock");
}
