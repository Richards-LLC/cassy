//! `crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/spawn_lifecycle_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::queue_and_events::spawn_verification::deliver_worker_task_brief;
use cas_types::{Task, TaskStatus};
use crate::ui::factory::daemon::SpawnVerification;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use std::time::{Duration, Instant};

/// Communication contract v2, P3.7 (cas-ee68): the worker's spawn message
/// quotes the newest supervisor spawn brief stored on its task, and only
/// that brief, so the worker has it before it can start the task.
#[tokio::test]
async fn ct2_p3_spawn_message_carries_the_supervisor_brief() {
    use crate::ui::factory::daemon::runtime::lifecycle::worker_attention_tests::record_bound_rejection;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    assert!(crate::bounded_process::Command::new("git").current_dir(temp.path())
        .args(["init", "-q", "-b", "main"]).status().unwrap().success());
    assert!(crate::bounded_process::Command::new("git").current_dir(temp.path())
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
            "commit", "--allow-empty", "-qm", "initial checkout"]).status().unwrap().success());
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let focus = "visible chunks first";
    std::fs::write(cas_dir.join("config.toml"), format!(
        "[project]\ncanonical_id='reviewed-initial-queue'\n[factory]\nfocus_mode='{focus}'\n",
    )).unwrap();
    let mut task = cas_types::Task::new("cas-brief2".into(), "Fix the sweep".into());
    task.description = "Apply rule-177 to the SMS send path.".into();
    task.execution_note = Some("no-code".into());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:reviewed-initial-queue".into(),
        target_branch: "main".into(),
    });
    // cas-d8295: only a stakeholder rule's citation asks for markers.
    let mut rule = cas_types::Rule::new("rule-177".into(), "Only SMS sends".into());
    rule.paths = "**/*.rs".into();
    rule.stakeholder = Some(cas_types::StakeholderAttribution {
        approval: None,
        name: "Ben".into(), quote: "Only SMS sends".into(), scope: "Only SMS sends".into(),
    });
    crate::store::open_rule_store(&cas_dir).unwrap().add(&rule).unwrap();
    let at = chrono::Utc::now();
    task.notes = [
        crate::ui::factory::daemon::runtime::queue_and_events::spawn_brief_note("Old brief, superseded.", at),
        "[2026-10-15 10:00] 📝 PROGRESS unrelated progress".to_string(),
        crate::ui::factory::daemon::runtime::queue_and_events::spawn_brief_note("Rebase onto the epic.\n\nThen run the named tests.", at),
        "[2026-10-15 11:00] 💡 DISCOVERY a later note".to_string(),
    ]
    .join("\n\n");
    task.assignee = Some("worker-1".into());
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    tasks.add(&task).unwrap();

    let assignment_id = deliver_worker_task_brief(
        &cas_dir,
        "factory-session",
        "worker-1",
        "cas-brief2",
        "Fix the sweep",
        cas_mux::SupervisorCli::Claude,
        None,
    )
    .unwrap();
    let prompt = crate::store::open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_all(10)
        .unwrap()
        .remove(0)
        .prompt;
    assert!(prompt.contains(focus), "{prompt}");
    assert!(prompt.contains(&cas_mux::claude_worker_contract("worker-1")), "the single spawn message carries the worker contract: {prompt}");
    deliver_worker_task_brief(&cas_dir, "factory-session", "worker-1", &task.id,
        &task.title, cas_mux::SupervisorCli::Claude, None).unwrap();
    let mut worker = cas_types::Agent::new_with_role("worker-id".into(), "worker-1".into(),
        cas_types::AgentRole::Worker);
    worker.factory_session = Some("factory-session".into());
    worker.metadata.insert("clone_path".into(), temp.path().display().to_string());
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.register(&worker).unwrap();
    crate::task_assignment::enqueue(&cas_dir, &task).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("supervisor-id".into(), "supervisor".into(),
        cas_types::AgentRole::Supervisor);
    supervisor.factory_session = worker.factory_session.clone();
    agents.register(&supervisor).unwrap();
    record_bound_rejection(&cas_dir, &task.id, "ver-first");
    record_bound_rejection(&cas_dir, &task.id, "ver-second");
    let review = subdir_hooks().publish_test_review(
        &cas_dir, &task.id, &supervisor.id,
    ).await;
    let inspect_queue = subdir_hooks().queue_inspector(&cas_dir, supervisor.id);
    let queues = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&cas_dir).unwrap();
    let mut queue = queues.get("factory-session", &worker.name).unwrap();
    queue.pending = vec![task.id.clone()];
    queues.save("factory-session", &worker.name, &mut queue).unwrap();
    crate::worker_task_queue::reconcile_worker_task_queues(&cas_dir, "factory-session").await.unwrap();
    let queue_state = inspect_queue(&worker.name);
    let task = tasks.get(&task.id).unwrap();
    assert_eq!(task.status, cas_types::TaskStatus::InProgress, "{queue_state}");
    let cursor = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&cas_dir).unwrap()
        .get("factory-session", &worker.name).unwrap();
    assert!(cursor.current_started && !cursor.starting, "{cursor:?}");
    assert_eq!(cursor.current_task.as_deref(), Some(task.id.as_str()));
    assert_eq!(cursor.dispatch_review_artifact.as_deref(), Some(review.as_str()));
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let rows = queue.peek_all(10).unwrap();
    let worker_rows = rows.iter().filter(|row| row.target == worker.name).collect::<Vec<_>>();
    assert_eq!(worker_rows.len(), 1, "worker assignment must be reused: {rows:?}");
    // cas-3e412 row 1: a queued start no longer relays task_started.
    assert!(!rows.iter().any(|row| row.target == "supervisor" && row.source.starts_with(cas_notices::provenance::LIFECYCLE_SOURCE_PREFIX)), "{rows:?}");
    let row = worker_rows[0];
    assert_eq!(row.id, assignment_id);
    assert!(row.prompt.contains(&review), "{}", row.prompt);
    assert!(crate::prompt_revalidation::assignment_stale_task(
        &row.prompt, task.status, task.assignee.as_deref(), &worker.name,
    ).is_none(), "an initial assignment still waiting for transport must become a continuation");
    queue.record_recipient_transport_delivered(row.id, &worker.name).unwrap();
    queue.mark_transport_delivered(row.id).unwrap();
    let repair_brief = cas_landing::repair_hold::mismatch_brief(&review);
    crate::task_assignment::enqueue_queued(&cas_dir, &task, cursor.dispatch_revision, true, &repair_brief).unwrap();
    assert!(queue.peek_all(10).unwrap().iter().all(|row| row.target != worker.name),
        "a handed-off startup must not create another worker turn");
    // pin: the header tells the worker the brief must be read before it starts.
    assert!(prompt.contains("read it before you start"), "{prompt}");
    assert!(
        // pin: the supervisor's brief reaches the worker verbatim, blank lines included.
        prompt.contains("Rebase onto the epic.\n\nThen run the named tests."),
        "{prompt}"
    );
    // pin: only the newest brief is quoted, never an older one.
    assert!(!prompt.contains("Old brief"), "{prompt}");
    // pin: a note after the brief is not part of it.
    assert!(!prompt.contains("a later note"), "{prompt}");
    subdir_hooks().emit_verification_dispatch_handoff(
        &cas_dir, queue.as_ref(), "vd-focus", &task.id, "supervisor",
        chrono::Utc::now() + chrono::Duration::minutes(10), &worker.name, None, None, None,
    ).unwrap();
    let handoff = queue.peek_all(10).unwrap().into_iter()
        .find(|row| row.source == format!("{}vd-focus", subdir_hooks().verification_dispatch_source_prefix())).unwrap();
    assert_eq!(handoff.target, "supervisor");
    assert!(handoff.prompt.contains(focus), "{}", handoff.prompt);
    assert_eq!(crate::ui::factory::daemon::runtime::queue_and_events::latest_spawn_brief("no brief here"), None);
}

/// GH #1420: canary refusal preserves boot evidence even without an Agent.
#[tokio::test]
async fn canary_failure_retains_boot_diagnostics_cas_4cdd() {
    if let Ok(root) = std::env::var("CAS_4CDD_DIAG_ROOT") {
        subdir_hooks().execute_is_wedged(
            Some(std::path::Path::new(&root)),
            &std::env::var("CAS_4CDD_DIAG_SELECTOR").unwrap(), true,
        ).unwrap();
        unreachable!();
    }
    if !crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::fixture_child(
        "factory_app_tests::queue_and_events::canary_failure_retains_boot_diagnostics_cas_4cdd",
    ) { return; }
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&cas_dir);
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for has_pane in [true, false] {
        let worker = if has_pane { "canary-reaped" } else { "canary-unconfirmed" };
        let task_id = if has_pane { "cas-boot1" } else { "cas-boot2" };
        let mut task = Task::new(task_id.into(), "boot fixture".into());
        task.assignee = Some(worker.into());
        tasks.add(&task).unwrap();
        let request = queue.enqueue_spawn(1, &[], false, None,
            Some(&daemon.session_name), Some(task_id)).unwrap();
        queue.record_spawn_state(request, cas_store::SpawnLifecycleState::Launched,
            Some(worker), None).unwrap();
        daemon.app.mux.set_worker_spec(worker, cas_mux::WorkerSpec::builtin_default());
        let output = format!("{}\nBOOT_FIXTURE_E_SETTINGS token=fixture-secret-4cdd\n", "x".repeat(2_100));
        if has_pane {
            let pty = cas_mux::Pty::spawn(worker, cas_mux::PtyConfig {
                command: "sh".into(), args: vec!["-c".into(), "read line".into()],
                cwd: Some(temp.path().to_path_buf()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
            }).unwrap();
            daemon.app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
                worker, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Claude,
            ).unwrap());
        }
        let mut pane = crate::ui::factory::daemon::runtime::relay::PaneBuffer::default();
        pane.append(output.as_bytes());
        daemon.pane_buffers.insert(worker.into(), pane);
        daemon.spawn_verifications.insert(worker.into(), SpawnVerification {
            request_id: Some(request), launched_at: Instant::now() - Duration::from_secs(61),
            registered_at: None, task_id: Some(task_id.into()),
            assignment_unsettled: false,
            launched_wall: std::time::SystemTime::now() - Duration::from_secs(61),
        });
        daemon.reconcile_spawn_verifications().await;
        assert!(!daemon.spawn_verifications.contains_key(worker));
        assert!(daemon.dead_workers.contains(worker));
        assert!(!daemon.pane_buffers.contains_key(worker));
        assert!(crate::store::open_agent_store(&cas_dir).unwrap().list(None).unwrap().is_empty());
        let row = queue.recent_spawn_lifecycle(&daemon.session_name, 20).unwrap()
            .into_iter().find(|row| row.id == request).unwrap();
        assert_eq!(row.state, cas_store::SpawnLifecycleState::Failed);
        assert_eq!(row.worker_name.as_deref(), Some(worker));
        assert_eq!(row.task_id.as_deref(), Some(task_id));
        let detail = row.detail.unwrap();
        assert!(detail.contains("BOOT_FIXTURE_E_SETTINGS"), "{worker}: {detail}");
        assert!(!detail.contains(&"x".repeat(2_100)));
        assert!(!detail.contains("fixture-secret-4cdd"));
        let task = tasks.get(task_id).unwrap();
        assert_eq!(task.status, TaskStatus::Open);
        assert_eq!(task.assignee.as_deref(), if has_pane { None } else { Some(worker) });
        assert!(subdir_hooks().execute_debug(Some(&cas_dir), worker, 20).is_ok());
        assert!(subdir_hooks().execute_debug(Some(&cas_dir), &request.to_string(), 20).is_ok());
        for selector in [worker.to_string(), request.to_string()] {
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "factory_app_tests::queue_and_events::canary_failure_retains_boot_diagnostics_cas_4cdd", "--nocapture"])
                .env("CAS_4CDD_DIAG_ROOT", &cas_dir)
                .env("CAS_4CDD_DIAG_SELECTOR", selector)
                .output().unwrap();
            assert_eq!(output.status.code(), Some(4), "{}", String::from_utf8_lossy(&output.stderr));
            let value: serde_json::Value = String::from_utf8_lossy(&output.stdout).lines()
                .find_map(|line| serde_json::from_str(line).ok()).unwrap();
            assert_eq!(value["state"], "unverified");
            assert_eq!(value["boot_state"], "failed");
            assert_eq!(value["request_id"], request);
            assert_eq!(value["worker"], worker);
            assert_eq!(value["task_id"], task_id);
            assert!(value["pid_alive"].is_null());
            assert!(value["detail"].as_str().unwrap().contains("BOOT_FIXTURE_E_SETTINGS"));
            assert!(!output.stdout.windows(b"fixture-secret-4cdd".len())
                .any(|bytes| bytes == b"fixture-secret-4cdd"));
        }
    }
}
