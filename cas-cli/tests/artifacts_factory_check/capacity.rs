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

/// cas-23114 (cas-2965): CAS_FACTORY_BUILD_GUARD=off admits a supervisor's
/// capped build under memory PSI, but never a worker's: the worker role, or a
/// live worker owning the checkout when the role was not inherited, refuses.
#[cfg(unix)]
#[test]
fn worker_builds_ignore_the_guard_override_under_memory_psi_cas_23114() {
    use crate::store::open_agent_store;
    use cas_types::{Agent, AgentRole};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    assert_eq!(std::env::var("CAS_FACTORY_BUILD_GUARD").as_deref(), Ok("off"));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let proc = dir.path().join("proc");
    std::fs::create_dir_all(proc.join("pressure")).unwrap();
    std::fs::write(proc.join("pressure/memory"), "some avg10=95.00 avg60=95.00 avg300=0.00 total=1\n").unwrap();
    let _host = crate::factory_build_guard::host_fixture::HostFixture::new(&root, &proc);
    let fake = dir.path().join("fake-cargo");
    fake_cargo(&fake, "exit 0");
    let args = ["-p", "cas", "--lib"].map(str::to_string);

    execute_at(&root, &args, &repo, &fake).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
    assert!(refused.contains("memory PSI"), "{refused}");
    env.remove("CAS_AGENT_ROLE");
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let mut worker = Agent::new_with_role("psi-worker".into(), "worker".into(), AgentRole::Worker);
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    agents.register(&worker).unwrap();
    let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
    assert!(refused.contains("memory PSI"), "{refused}");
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
