//! Exercise the real pending-spawn consumer/reset with an injected stalled child.
use super::super::imports::*;
use crate::factory::app::provisioning::{ProvisioningCancellation, launch_stalled_for_test};
use std::path::Path;

/// Wait until a fixture pane has printed its `ready` bytes, then age it past
/// the 5 s injection grace (`Pane::ready_for_injection`) without sleeping it
/// out. Returns the pane's received byte count.
pub(super) async fn await_ready_fixture_pane(daemon: &mut FactoryDaemon, name: &str) -> u64 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for pane in daemon.app.mux.panes_mut() {
                pane.drain_output();
            }
            if daemon.app.mux.pane_bytes_received(name).unwrap() >= b"ready".len() as u64 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fixture pane prints its ready bytes");
    daemon
        .app
        .mux
        .get_mut(name)
        .unwrap()
        .backdate_spawn_for_test(Duration::from_secs(6));
    crate::factory_tools_ready::record_tools_listed(daemon.app.cas_dir(), &daemon.session_name, name, std::process::id()).unwrap();
    daemon.app.mux.pane_bytes_received(name).unwrap()
}

pub fn daemon(cas_dir: &Path) -> FactoryDaemon {
    let app = FactoryApp::for_test_at(cas_dir.to_path_buf());
    let listener = UnixListener::bind(cas_dir.join("test.sock")).unwrap();
    let gui_listener = UnixListener::bind(cas_dir.join("gui.sock")).unwrap();
    let session_manager = SessionManager::new();
    FactoryDaemon {
        session_name: "provision-test".into(),
        app,
        listener,
        clients: HashMap::new(),
        next_client_id: 0,
        owner_client_id: None,
        owner_last_activity: Instant::now(),
        session_manager,
        shutdown: Arc::new(AtomicBool::new(false)),
        cols: 80,
        rows: 24,
        pending_resize: None,
        pending_resize_at: Instant::now(),
        compact_terminal: None,
        compact_cols: 0,
        compact_rows: 0,
        pending_spawns: VecDeque::new(),
        binding_intake: Default::default(),
        spawn_task: None,
        spawn_verifications: HashMap::new(),
        pane_buffers: HashMap::new(),
        session_summarizer: super::session_summarizer::SessionSummarizer::new(Default::default()),
        gui_listener,
        gui_clients: HashMap::new(),
        next_gui_client_id: 0,
        ws_listener: None,
        ws_clients: HashMap::new(),
        terminal_exchange: Default::default(),
        next_ws_client_id: 0,
        relay_token: None,
        teams: None,
        notify_rx: None,
        dead_workers: std::collections::HashSet::new(),
        recent_worker_exits: Vec::new(),
        autostaff: Default::default(),
        reported_unavailable_workers: std::collections::HashMap::new(),
        last_usage_limit_scan: None,
        open_operator_notices: std::collections::HashMap::new(),
        last_permission_request_scan: None,
        last_death_sweep: None,
        reported_permission_requests: std::collections::HashSet::new(),
        relay_jobs: Default::default(),
        last_commander_mirror_scan: None,
        work_events: Default::default(),
        queue_jobs: super::prompt_queue_jobs::QueueJobs::inline(),
        reported_auth_failed_workers: std::collections::HashMap::new(),
        last_auth_failure_scan: None,
        cancelled_spawns: std::collections::HashSet::new(),
        last_idle_message_times: HashMap::new(),
        stall_nudge_gate_checks: HashMap::new(),
        lifecycle_redelivery_attempts: HashMap::new(),
        lifecycle_redelivery_counts: HashMap::new(),
        inbox_deferred_writes: std::collections::HashMap::new(),
        urgent_wake_probes: HashMap::new(),
        urgent_injects: Default::default(),
        operator_refresh_requested: false,
        send_receipts: crate::factory::daemon::runtime::send_dedupe::SendReceipts::default(),
        deferred_commander_sends: Vec::new(),
        supervisor_commands: Default::default(),
        normal_delivery_probes: HashMap::new(),
        last_pane_output_bytes: HashMap::new(),
        pane_silent_since: HashMap::new(),
        gate_activity_recorded_at: HashMap::new(),
        last_prompt_poison_sweep: Some(Instant::now()),
        resumed_epic_ids: std::collections::HashSet::new(),
        spawn_started_at: None,
        build_skew: None,
        spawn_cancellation: None,
        last_spawn_queue_stall_scan: None,
        external_wake: Default::default(),
        reminder_scan_generation: 0,
        pending_ci_wakes: Vec::new(),
        reported_stalled_spawn_requests: std::collections::HashSet::new(),
    }
}

async fn stall(daemon: &mut FactoryDaemon, timeout: Duration) -> Arc<ProvisioningCancellation> {
    let entered = daemon.app.cas_dir().join("entered");
    let late_write = daemon.app.cas_dir().join("late-write");
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            "touch \"$1\"; (sleep 1; touch \"$2\") & sleep 30 & wait",
            "fixture",
        ])
        .arg(&entered)
        .arg(&late_write);
    let queue = crate::store::open_spawn_queue_store(daemon.app.cas_dir()).unwrap();
    let request_id = queue
        .enqueue_spawn(
            1,
            &["stalled-worker".into()],
            true,
            None,
            Some("provision-test"),
            Some("cas-stalled"),
        )
        .unwrap();
    let accepted = queue.poll("provision-test", 1).unwrap();
    assert_eq!(accepted[0].id, request_id);
    let (handle, stop) = launch_stalled_for_test(command, timeout);
    daemon.app.spawning_count += 1;
    daemon.app.add_pending_worker("stalled-worker".into(), true);
    daemon.spawn_task = Some((
        "stalled-worker".into(),
        Some(request_id),
        None,
        Some("cas-stalled".into()),
        handle,
    ));
    daemon.spawn_started_at = Some(Instant::now());
    daemon.spawn_cancellation = Some(stop.clone());
    let started = Instant::now();
    while !entered.exists() && started.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        entered.exists(),
        "fixture must enter provisioning before the action"
    );
    stop
}

fn setup() -> (tempfile::TempDir, FactoryDaemon) {
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-stalled".into(), "stalled task".into());
    task.assignee = Some("stalled-worker".into());
    store.add(&task).unwrap();
    let daemon = daemon(&cas_dir);
    (dir, daemon)
}

/// cas-dc08 (N1): dynamic (GUI/WebSocket) spawns check their names against the
/// worker and branch registry before anything is bound or launched. A supplied
/// name inside a registered worker's namespace is refused; a generated one is
/// redrawn past registered workers and factory branches.
#[tokio::test(flavor = "current_thread")]
pub async fn dynamic_spawn_names_keep_clear_of_other_namespaces_cas_dc08() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, mut daemon) = setup();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(dir.path()).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=f", "-c", "user.email=f@example.test", "commit", "--allow-empty", "-m", "base"]);
    git(&["update-ref", "refs/remotes/origin/factory/calm-lark-3-hotfix", "HEAD"]);
    // `brave-owl-88` has only a per-task branch of a known task (cas-stalled,
    // from setup); `keen-fox-1` has one named for no task.
    git(&["update-ref", "refs/remotes/origin/factory/brave-owl-88-cas-stalled", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/factory/keen-fox-1-scratch", "HEAD"]);
    crate::store::open_agent_store(daemon.app.cas_dir()).unwrap().register(
        &cas_types::Agent::new_with_role("swift-id".into(), "swift".into(), cas_types::AgentRole::Worker),
    ).unwrap();

    // The queue consumer: an explicit overlap starts no provisioner.
    let named = |name: &str| PendingSpawn::Named {
        request_id: None, name: name.into(), isolate: false, spec: None, task_id: None,
    };
    daemon.pending_spawns.push_back(named("swift-hawk-3"));
    daemon.app.spawning_count += 1;
    daemon.process_pending_spawns().await;
    assert!(daemon.spawn_task.is_none(), "an overlapping name must not start a provisioner");
    assert_eq!(daemon.app.spawning_count, 0);
    daemon.pending_spawns.push_back(named("quick-otter-12"));
    daemon.app.spawning_count += 1;
    daemon.process_pending_spawns().await;
    assert_eq!(daemon.spawn_task.as_ref().map(|task| task.0.as_str()), Some("quick-otter-12"));
    daemon.cancel_provisioning();

    // Generated names: redrawn past an overlap with registered `swift`, the
    // namespace of origin `factory/calm-lark-3-hotfix`, and a branch of no
    // known task; a known task's own branch does not block its name.
    let registry = crate::factory::app::render_and_ops::epic_workers::load_spawn_name_registry(
        daemon.app.cas_dir(), dir.path(), None,
    ).unwrap();
    let mut candidates = ["swift-falcon-7", "calm-lark-3", "keen-fox-1", "brave-owl-88"].into_iter();
    let context = daemon.app.snapshot_worker_spawn_with(
        None, false, None, registry, &mut || candidates.next().expect("bounded fixture candidates").to_owned(),
    ).unwrap();
    assert_eq!(context.worker_name, "brave-owl-88");
}

async fn drain_failure(daemon: &mut FactoryDaemon) {
    let started = Instant::now();
    while daemon.spawn_task.is_some() && started.elapsed() < Duration::from_secs(3) {
        daemon.process_pending_spawns().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        daemon.spawn_task.is_none(),
        "a single stalled spawn must retire"
    );
    assert_eq!(daemon.app.spawning_count, 0);
    assert!(!daemon.app.is_pending_worker("stalled-worker"));
    assert_eq!(
        crate::store::open_task_store_cached(daemon.app.cas_dir())
            .unwrap()
            .get("cas-stalled")
            .unwrap()
            .assignee,
        None
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn stalled_provisioner_keeps_loop_passes_and_reports_timeout() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    stall(&mut daemon, Duration::from_secs(1)).await;
    // The real consumer must return while the preparation is still blocked.
    for _ in 0..3 {
        let started = Instant::now();
        daemon.process_pending_spawns().await;
        assert!(started.elapsed() < Duration::from_millis(100));
    }
    assert!(daemon.spawn_task.is_some());
    drain_failure(&mut daemon).await;
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert!(
        queue
            .peek_all(20)
            .unwrap()
            .iter()
            .any(|row| row.prompt.contains("provision_timeout"))
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn restart_spawn_queue_cancels_stalled_provisioner_and_recovers() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    stall(&mut daemon, Duration::from_secs(30)).await;
    let next_request = crate::store::open_spawn_queue_store(daemon.app.cas_dir())
        .unwrap()
        .enqueue_spawn(
            1,
            &["next-worker".into()],
            false,
            None,
            Some("provision-test"),
            None,
        )
        .unwrap();
    crate::factory_daemon_health::request_reset(
        daemon.app.cas_dir(),
        "provision-test",
        "supervisor",
    )
    .unwrap();
    let reset =
        crate::factory_daemon_health::take_reset(daemon.app.cas_dir(), "provision-test").unwrap();
    let started = Instant::now();
    let report = daemon.apply_spawn_queue_reset(&reset);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(report.contains("stalled-worker"));
    assert!(daemon.spawn_task.is_none());
    assert!(daemon.spawn_cancellation.is_none());
    assert_eq!(daemon.app.spawning_count, 0);
    assert_eq!(
        crate::store::open_task_store_cached(daemon.app.cas_dir())
            .unwrap()
            .get("cas-stalled")
            .unwrap()
            .assignee,
        None
    );
    // A persistent request survives reset and becomes the next provisioner.
    daemon.enqueue_spawn_requests().unwrap();
    daemon.process_pending_spawns().await;
    assert_eq!(daemon.spawn_task.as_ref().unwrap().1, Some(next_request));
    assert_eq!(daemon.spawn_task.as_ref().unwrap().0, "next-worker");
    daemon.cancel_provisioning();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        !daemon.app.cas_dir().join("late-write").exists(),
        "reset must kill descendant writers"
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn targeted_shutdown_kills_stalled_provisioner_without_retiring_other_names() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    stall(&mut daemon, Duration::from_secs(30)).await;
    let survivor = daemon.app.cas_dir().join("independent-survivor");
    let mut independent = Command::new("sh")
        .args(["-c", "sleep 1; touch \"$1\"", "fixture"])
        .arg(&survivor)
        .spawn()
        .unwrap();
    daemon.pending_spawns.push_back(PendingSpawn::Shutdown {
        request_id: Some(2),
        count: None,
        names: vec!["other-worker".into()],
        force: true,
        expected_generation: None,
    });
    daemon.process_pending_spawns().await;
    assert!(
        daemon.spawn_task.is_some(),
        "unrelated shutdown must preserve this generation"
    );
    daemon.pending_spawns.push_back(PendingSpawn::Shutdown {
        request_id: Some(3),
        count: None,
        names: vec!["stalled-worker".into()],
        force: true,
        expected_generation: None,
    });
    let started = Instant::now();
    daemon.process_pending_spawns().await;
    assert!(started.elapsed() < Duration::from_millis(500));
    drain_failure(&mut daemon).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        !daemon.app.cas_dir().join("late-write").exists(),
        "shutdown must kill descendant writers"
    );
    assert!(independent.wait().unwrap().success());
    assert!(
        survivor.exists(),
        "cancelling a provisioner must preserve other process groups"
    );
    let notices = crate::store::open_prompt_queue_store(daemon.app.cas_dir())
        .unwrap()
        .peek_all(20)
        .unwrap();
    assert!(
        notices
            .iter()
            .any(|row| row.prompt.contains("Spawn cancelled by targeted shutdown"))
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn daemon_drop_cancels_stalled_provisioner() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    stall(&mut daemon, Duration::from_secs(30)).await;
    // Keep the running handle to prove cancellation rather than its abort.
    let (_, _, _, _, handle) = daemon.spawn_task.take().unwrap();
    drop(daemon);
    let error = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap()
        .err()
        .unwrap();
    assert!(error.to_string().contains("provision_cancelled"));
}

#[tokio::test(flavor = "current_thread")]
pub async fn daemon_provisioning_deadline_retires_only_stalled_generation() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    stall(&mut daemon, Duration::from_secs(30)).await;
    daemon.spawn_started_at = Some(Instant::now() - Duration::from_secs(301));
    daemon.pending_spawns.push_back(PendingSpawn::Named {
        request_id: Some(2),
        name: "next-worker".into(),
        isolate: false,
        spec: None,
        task_id: None,
    });
    daemon.app.spawning_count += 1;
    tokio::time::timeout(Duration::from_secs(5), daemon.process_pending_spawns())
        .await.expect("deadline handling must not await the stalled provisioner");
    assert!(daemon.spawn_task.is_none());
    assert!(daemon.spawn_cancellation.is_none());
    assert_eq!(daemon.app.spawning_count, 1);
    daemon.process_pending_spawns().await;
    assert_eq!(daemon.spawn_task.as_ref().unwrap().0, "next-worker");
    daemon.cancel_provisioning();
}

/// cas-d741 AC3: a spawn that fails in provisioning ends its request row
/// `failed` with the reason, so worker_status's "Recent spawn requests" says
/// FAILED and why, rather than "queued — UNCONFIRMED" with the cause only in
/// the session log. The supervisor is still told.
#[test]
pub fn provisioning_failure_marks_the_spawn_request_failed_with_its_reason_cas_d741() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = queue
        .enqueue_spawn(
            1,
            &["clever-panther-60".to_string()],
            true,
            None,
            Some("provision-test"),
            None,
        )
        .unwrap();
    let reason = "Worker 'clever-panther-60': worktree exists but git reports branch \
                  'factory/clever-panther-60-cas-9db0b'";
    let db = cas_dir.join("cas.db");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(db).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        conn.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        super::queue_and_events::report_provision_failure(
            &cas_dir,
            "provision-test",
            "supervisor",
            Some(request_id),
            "clever-panther-60",
            None,
            reason,
        );
    }
    blocker.join().unwrap();

    let row_state = || {
        rusqlite::Connection::open(cas_dir.join("cas.db"))
            .unwrap()
            .query_row(
                "SELECT spawn_state, spawn_detail FROM spawn_queue WHERE id = ?1",
                [request_id],
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .unwrap()
    };
    let failed = cas_store::SpawnLifecycleState::Failed.as_str();
    let deadline = Instant::now() + Duration::from_secs(15);
    while row_state().0.as_deref() != Some(failed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let (state, detail) = row_state();
    assert_eq!(state.as_deref(), Some(failed), "{detail:?}");
    assert_eq!(detail.as_deref(), Some(reason));

    let request = format!("request {request_id}");
    let notified = || {
        crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap()
            .iter()
            // pin: the supervisor notice must name the request id so it can be matched to worker_status.
            .any(|row| row.target == "supervisor" && row.prompt.contains(&request))
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    while !notified() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(notified(), "the supervisor is told the spawn failed");
    let notices = crate::store::open_prompt_queue_store(&cas_dir).unwrap().peek_all(10).unwrap();
    let notice = notices.iter().find(|row| row.target == "supervisor" && row.prompt.contains(&request)).unwrap();
    assert_eq!(notice.priority, cas_store::NotificationPriority::Critical);
    assert_eq!(notice.origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(FactoryDaemon::supervisor_wake_class(
        &super::queue_and_events::WakeSender::Daemon, "supervisor", &notice.source, &notice.prompt,
    ), Some(super::queue_and_events::SupervisorWakeClass::Blocker));
}

/// A mirror can hold the pooled connection after the loop has spent its
/// budget. The worker must still reach the provisioner with its queue bound.
#[test]
fn spawn_provisions_with_a_contended_shared_connection() {
    use cas_store::shared_db::{shared_connection, with_private_connections};
    use cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let (_dir, mut daemon) = setup();
    let root = daemon.app.cas_dir().to_path_buf();
    let worker = "stalled-worker";
    let tasks = ["cas-stalled".to_string(), "cas-next".to_string()];
    let request = crate::store::open_spawn_queue_store(&root)
        .unwrap()
        .enqueue_spawn_with_task_queue(
            1,
            &[worker.into()],
            false,
            None,
            Some(&daemon.session_name),
            Some(&tasks[0]),
            None,
            None,
            &tasks,
        )
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();

    // Contend only the loop's connection. The off-loop name registry can read
    // normally, so the failure is specifically at provisioning's queue bind.
    with_private_connections(|| {
        let conn = shared_connection(&root.join("cas.db")).unwrap();
        let _holder = conn.lock().unwrap();
        let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        runtime.block_on(daemon.process_pending_spawns());
    });

    let spawn = daemon
        .spawn_task
        .as_ref()
        .expect("worker entered provisioning");
    assert_eq!((spawn.0.as_str(), spawn.1), (worker, Some(request)));
    let queue = SqliteWorkerTaskQueueStore::open(&root)
        .unwrap()
        .get(&daemon.session_name, worker)
        .unwrap();
    assert_eq!(queue.revision, 1);
    assert_eq!(queue.current_task.as_ref(), Some(&tasks[0]));
    assert_eq!(queue.pending, tasks[1..]);
    daemon.cancel_provisioning();
}

/// cas-3766: a request accepted from the queue whose task-queue binding fails
/// used to be dropped by the consumer with no terminal state and no notice
/// (request 3368 vanished among five concurrent requests). It must end FAILED,
/// tell the supervisor which request failed, and not stop the next request.
#[tokio::test(flavor = "current_thread")]
pub async fn accepted_request_whose_binding_fails_ends_failed_and_notifies_cas_3766() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, mut daemon) = setup();
    let queue = crate::store::open_spawn_queue_store(daemon.app.cas_dir()).unwrap();
    let enqueue = |name: &str, task: Option<&str>| {
        queue
            .enqueue_spawn_with_task_queue(
                1,
                &[name.to_string()],
                false,
                None,
                Some("provision-test"),
                task,
                None,
                None,
                &task.map(|t| vec![t.to_string()]).unwrap_or_default(),
            )
            .unwrap()
    };
    let locked = enqueue("locked-worker", Some("cas-stalled"));
    let lost = enqueue("lost-worker", Some("cas-stalled"));
    let next = enqueue("next-worker", None);
    rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db"))
        .unwrap()
        .execute("UPDATE spawn_task_queues SET task_ids='not json' WHERE request_id=?1", [lost])
        .unwrap();

    daemon.enqueue_spawn_requests().unwrap();
    let writer = rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        daemon.process_pending_spawns().await;
    }
    writer.execute_batch("ROLLBACK").unwrap();
    assert!(daemon.spawn_task.is_none());
    assert_eq!(daemon.app.spawning_count, 2, "a persistent lock frees its slot");
    for _ in 0..2 {
        daemon.process_pending_spawns().await;
    }

    let state = |id: i64| {
        rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db"))
            .unwrap()
            .query_row("SELECT spawn_state FROM spawn_queue WHERE id=?1", [id], |row| {
                row.get::<_, Option<String>>(0)
            })
            .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    while [locked, lost].iter().any(|id| state(*id).as_deref() != Some("failed")) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state(locked).as_deref(), Some("failed"));
    let (detail, bound_worker): (String, Option<String>) = writer.query_row(
        "SELECT spawn_detail, bound_worker FROM spawn_queue JOIN spawn_task_queues ON request_id=id WHERE id=?1",
        [locked], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert!(!detail.trim().is_empty());
    assert_eq!(bound_worker, None);
    assert_eq!(state(lost).as_deref(), Some("failed"));
    let request = format!("request {lost}");
    let notices = crate::store::open_prompt_queue_store(daemon.app.cas_dir())
        .unwrap()
        .peek_all(20)
        .unwrap();
    let notice = notices
        .iter()
        .find(|row| row.target == daemon.app.supervisor_name() && row.prompt.contains(&request))
        .expect("the supervisor is told which request failed");
    let envelope = crate::prompt_revalidation::parse_blocker_envelope(&notice.prompt)
        .expect("the notice carries a blocker envelope");
    assert_eq!(envelope.task_id.as_deref(), Some("cas-stalled"));
    assert_eq!(envelope.worker, "lost-worker");
    assert_eq!(daemon.spawn_task.as_ref().map(|task| task.1), Some(Some(next)));
    assert_eq!(daemon.app.spawning_count, 1, "only the live spawn holds a slot");
    daemon.cancel_provisioning();
}

fn write_test_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn spawn_row_accounting(cas_dir: &Path, request_id: i64) -> (Option<String>, Option<String>) {
    rusqlite::Connection::open(cas_dir.join("cas.db"))
        .unwrap()
        .query_row(
            "SELECT spawn_state, spawn_completed_workers FROM spawn_queue WHERE id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

pub(super) async fn finish_spawn_with(
    daemon: &mut FactoryDaemon,
    worker: &str,
    request_id: Option<i64>,
    error: anyhow::Error,
) {
    let handle = tokio::spawn(async move { Err(error) });
    while !handle.is_finished() {
        tokio::task::yield_now().await;
    }
    daemon.app.add_pending_worker(worker.into(), false);
    daemon.spawn_task = Some((worker.into(), request_id, None, None, handle));
    daemon.spawn_started_at = Some(Instant::now());
}

pub(super) fn build_mismatch() -> anyhow::Error {
    crate::factory::app::provisioning::ProvisionBuildMismatch {
        daemon_build: crate::factory::session::build_hash().into(),
        provisioner_build: "different-build".into(),
        detail: format!(
            "provision_build_mismatch: daemon build {} differs from provisioner build different-build; run cas factory reexec after update",
            crate::factory::session::build_hash()
        ),
    }
    .into()
}

pub(super) async fn settle_build_skew(daemon: &mut FactoryDaemon) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        daemon.process_worker_control_tick().await;
        if daemon.spawn_task.is_none() && !daemon.build_skew_probing() {
            break;
        }
        assert!(Instant::now() < deadline, "build-skew recovery did not settle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(super::store_worker::global().wait_idle(Duration::from_secs(5)));
}

pub(super) fn active_notices(daemon: &FactoryDaemon) -> Vec<cas_store::QueuedPrompt> {
    crate::store::open_prompt_queue_store(daemon.app.cas_dir())
        .unwrap()
        .peek_all(30)
        .unwrap()
}

pub(super) fn assert_blocker_notice(notice: &cas_store::QueuedPrompt) {
    assert_eq!(notice.priority, cas_store::NotificationPriority::Critical);
    assert_eq!(notice.origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(
        FactoryDaemon::supervisor_wake_class(
            &super::queue_and_events::WakeSender::Daemon,
            "supervisor",
            &notice.source,
            &notice.prompt,
        ),
        Some(super::queue_and_events::SupervisorWakeClass::Blocker)
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn build_skew_accounts_two_worker_request_single_notice_and_recovers_under_older_provisioner_cas_cdf6()
{
    use super::queue_control_jobs::SpawnPollRequest;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, mut daemon) = setup();
    let named = |name: &str| PendingSpawn::Named {
        request_id: None,
        name: name.into(),
        isolate: false,
        spec: None,
        task_id: None,
    };

    // Negative control: an ordinary error quoting the marker stays ordinary.
    finish_spawn_with(
        &mut daemon,
        "quoted-worker",
        None,
        anyhow::anyhow!(
            "provision_build_mismatch: daemon build old differs from provisioner build next"
        ),
    )
    .await;
    daemon.pending_spawns.push_back(named("kept-worker"));
    daemon.app.spawning_count = 2;
    daemon.process_pending_spawns().await;
    assert!(daemon.build_skew.is_none());
    assert_eq!(daemon.pending_spawns.len(), 1);
    daemon.pending_spawns.clear();
    daemon.app.spawning_count = 0;

    let (dir, mut daemon) = setup();
    let older_provisioner = write_test_script(
        dir.path(),
        "older-provisioner",
        r#"if [ "$1" = "--internal-factory-build-id" ]; then printf 'older-build\n'; exit 0; fi
printf 'factory provisioner failed: provision_build_mismatch: older binary\n' >&2
exit 1"#,
    );
    let installed = write_test_script(
        dir.path(),
        "installed-cas",
        r#"if [ "$1" = "--internal-factory-build-id" ]; then printf 'installed-build\n'; exit 0; fi
exit 3"#,
    );
    env.set("CAS_PROVISIONER_TEST_BINARY", &older_provisioner);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &installed);

    let spawn_store = crate::store::open_spawn_queue_store(daemon.app.cas_dir()).unwrap();
    let req_expanded = spawn_store
        .enqueue_spawn(2, &[], false, None, Some("provision-test"), None)
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    assert_eq!(daemon.pending_spawns.len(), 2);
    assert_eq!(daemon.app.spawning_count, 2);

    let req_ingress = spawn_store
        .enqueue_spawn(2, &[], false, None, Some("provision-test"), None)
        .unwrap();
    let mut ingress = std::mem::take(&mut daemon.queue_jobs.spawn_ingress);
    ingress.advance(
        &mut daemon.queue_jobs,
        || SpawnPollRequest {
            cas_dir: daemon.app.cas_dir().to_path_buf(),
            session: "provision-test".into(),
            supervisor: daemon.app.supervisor_name().to_owned(),
            scan_stalls: false,
            reported: Default::default(),
        },
        Instant::now() + Duration::from_secs(1),
    );
    daemon.queue_jobs.spawn_ingress = ingress;
    assert_eq!(
        daemon.queue_jobs.spawn_ingress.undelivered_request_ids(),
        vec![req_ingress]
    );

    // Slot 1 runs real provisioning against the older provisioner, triggers build skew, and settles.
    daemon.process_pending_spawns().await;
    assert!(daemon.spawn_task.is_some());
    settle_build_skew(&mut daemon).await;

    assert!(daemon.pending_spawns.is_empty());
    assert_eq!(daemon.app.spawning_count, 0);
    assert!(daemon.queue_jobs.spawn_ingress.undelivered_request_ids().is_empty());
    assert_eq!(
        spawn_row_accounting(daemon.app.cas_dir(), req_expanded),
        (Some("failed".into()), None),
        "expanded 2-worker request must leave no [null] slot"
    );
    assert_eq!(
        spawn_row_accounting(daemon.app.cas_dir(), req_ingress),
        (Some("failed".into()), None),
        "ingress 2-worker request must leave no [null] slot"
    );
    assert!(
        spawn_store
            .starting_workers(chrono::Utc::now() - chrono::Duration::hours(1))
            .unwrap()
            .is_empty()
    );

    let notices = active_notices(&daemon);
    assert_eq!(notices.len(), 1, "expected 1 active notice: {notices:#?}");
    assert_blocker_notice(&notices[0]);
    for expected in [
        format!("request {req_expanded}"),
        format!("request {req_ingress}"),
        "--session=provision-test".into(),
    ] {
        assert!(
            notices[0].prompt.contains(&expected),
            "missing {expected} in {}",
            notices[0].prompt
        );
    }

    // Later 2-worker request while Refusing and provisioner unchanged is refused in one pass.
    let req_later = spawn_store
        .enqueue_spawn(2, &[], false, None, Some("provision-test"), None)
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    assert_eq!(daemon.pending_spawns.len(), 2);
    daemon.process_pending_spawns().await;
    assert!(super::store_worker::global().wait_idle(Duration::from_secs(5)));
    assert!(daemon.spawn_task.is_none());
    assert!(daemon.pending_spawns.is_empty());
    assert_eq!(daemon.app.spawning_count, 0);
    assert_eq!(
        spawn_row_accounting(daemon.app.cas_dir(), req_later),
        (Some("failed".into()), None)
    );
    assert!(
        spawn_store
            .starting_workers(chrono::Utc::now() - chrono::Duration::hours(1))
            .unwrap()
            .is_empty()
    );
    let notices = active_notices(&daemon);
    assert_eq!(notices.len(), 2, "2-worker refusal must add 1 notice: {notices:#?}");
    assert_blocker_notice(&notices[1]);

    // Changing the provisioner executable in Refusing allows spawns to provision again.
    let updated_provisioner = write_test_script(
        dir.path(),
        "updated-provisioner",
        "sleep 30",
    );
    env.set("CAS_PROVISIONER_TEST_BINARY", &updated_provisioner);
    daemon.pending_spawns.push_back(named("recovered-worker"));
    daemon.app.spawning_count = 1;
    daemon.process_pending_spawns().await;
    assert!(daemon.build_skew.is_none());
    assert!(daemon.spawn_task.is_some());
    daemon.cancel_provisioning();
}

#[tokio::test(flavor = "current_thread")]
pub async fn build_skew_survives_changing_provisioner_during_probe_and_bounds_stalled_probe_cas_cdf6()
{
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let named = |name: &str| PendingSpawn::Named {
        request_id: None,
        name: name.into(),
        isolate: false,
        spec: None,
        task_id: None,
    };

    // Case A: provisioner and installed binary change during probe -> bounded 1 re-probe, 1 notice.
    let (dir, mut daemon) = setup();
    let p1 = write_test_script(dir.path(), "p1", "exit 1");
    let p2 = write_test_script(dir.path(), "p2", "exit 1");
    let p3 = write_test_script(dir.path(), "p3", "exit 1");
    let probe1_entered = dir.path().join("probe1-entered");
    let probe1_release = dir.path().join("probe1-release");
    let probe2_entered = dir.path().join("probe2-entered");
    let probe2_release = dir.path().join("probe2-release");
    let i1 = write_test_script(
        dir.path(),
        "installed-1",
        &format!(
            "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nprintf 'build-v1\\n'\nexit 0",
            probe1_entered.display(),
            probe1_release.display(),
        ),
    );
    let i2 = write_test_script(
        dir.path(),
        "installed-2",
        &format!(
            "if [ \"$1\" = \"--internal-factory-build-id\" ]; then\n  touch '{}'\n  while [ ! -f '{}' ]; do sleep 0.01; done\n  printf 'build-v2\\n'\n  exit 0\nfi\nexit 3",
            probe2_entered.display(),
            probe2_release.display(),
        ),
    );
    let candidate = write_test_script(
        dir.path(),
        "manual-candidate",
        r#"printf '{"supported_schemas":[1],"post_reexec_notice":true}\n'"#,
    );
    env.set("CAS_PROVISIONER_TEST_BINARY", &p1);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &i1);

    finish_spawn_with(&mut daemon, "initial-worker", None, build_mismatch()).await;
    daemon.app.spawning_count = 1;
    daemon.process_worker_control_tick().await;
    assert!(daemon.build_skew_probing());

    let deadline = Instant::now() + Duration::from_secs(5);
    while !probe1_entered.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(probe1_entered.exists());

    // Change both provisioner and installed binary while probe 1 is running; add another spawn.
    env.set("CAS_PROVISIONER_TEST_BINARY", &p2);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &i2);
    daemon.pending_spawns.push_back(named("held-worker"));
    daemon.app.spawning_count = 1;
    daemon.process_worker_control_tick().await;
    assert!(
        daemon.build_skew_probing(),
        "provisioner change during probe must not discard the incident"
    );
    assert_eq!(daemon.pending_spawns.len(), 1);
    assert!(active_notices(&daemon).is_empty());

    assert!(
        daemon
            .reexec(&candidate, "next", None, "during-probe")
            .await
            .is_err()
    );
    assert!(daemon.build_skew_probing());
    assert_eq!(daemon.pending_spawns.len(), 1);

    std::fs::write(&probe1_release, "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !probe2_entered.exists() && Instant::now() < deadline {
        daemon.process_worker_control_tick().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(probe2_entered.exists(), "changed provisioner must trigger 1 re-probe");
    assert!(active_notices(&daemon).is_empty());

    // Mutate provisioner again during probe 2; re-probe budget is spent, so it settles cleanly.
    env.set("CAS_PROVISIONER_TEST_BINARY", &p3);
    std::fs::write(&probe2_release, "go").unwrap();
    settle_build_skew(&mut daemon).await;
    assert!(daemon.pending_spawns.is_empty());
    assert_eq!(daemon.app.spawning_count, 0);
    let notices = active_notices(&daemon);
    assert_eq!(notices.len(), 1, "single notice after bounded re-probe: {notices:#?}");
    assert_blocker_notice(&notices[0]);
    for expected in ["initial-worker", "held-worker", "build-v2"] {
        assert!(
            notices[0].prompt.contains(expected),
            "missing {expected} in {}",
            notices[0].prompt
        );
    }

    // Case B: provisioner and installed binary revert to daemon build during probe -> Idle, held spawn runs.
    let (dir, mut daemon) = setup();
    let p_old = write_test_script(dir.path(), "p-old", "exit 1");
    let recover_entered = dir.path().join("recover-entered");
    let recover_release = dir.path().join("recover-release");
    let i_old = write_test_script(
        dir.path(),
        "i-old",
        &format!(
            "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nprintf 'other-build\\n'\nexit 0",
            recover_entered.display(),
            recover_release.display(),
        ),
    );
    let matching = write_test_script(
        dir.path(),
        "matching-cas",
        &format!(
            "if [ \"$1\" = \"--internal-factory-build-id\" ]; then printf '%s\\n' '{}'; exit 0; fi\nsleep 30",
            crate::factory::session::build_hash()
        ),
    );
    env.set("CAS_PROVISIONER_TEST_BINARY", &p_old);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &i_old);
    finish_spawn_with(&mut daemon, "failed-before-revert", None, build_mismatch()).await;
    daemon.pending_spawns.push_back(named("queued-after-revert"));
    daemon.app.spawning_count = 2;
    daemon.process_worker_control_tick().await;
    assert!(daemon.build_skew_probing());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !recover_entered.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(recover_entered.exists());
    env.set("CAS_PROVISIONER_TEST_BINARY", &matching);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &matching);
    std::fs::write(&recover_release, "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while daemon.build_skew_probing() {
        daemon.process_worker_control_tick().await;
        assert!(
            Instant::now() < deadline,
            "build-skew revert probe did not settle"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(super::store_worker::global().wait_idle(Duration::from_secs(5)));
    assert!(daemon.build_skew.is_none(), "matching provisioner must clear build_skew");
    let notices = active_notices(&daemon);
    assert_eq!(notices.len(), 1, "{notices:#?}");
    assert!(notices[0].prompt.contains("failed-before-revert"));
    assert_eq!(
        daemon.spawn_task.as_ref().map(|t| t.0.as_str()),
        Some("queued-after-revert"),
        "held spawn must resume provisioning once matching provisioner clears build_skew"
    );
    daemon.cancel_provisioning();

    // Case C: stalled installed-build probe stays off the control loop and hits its bounded deadline.
    let (dir, mut daemon) = setup();
    let stalled = write_test_script(dir.path(), "stalled-cas", "sleep 30");
    env.set("CAS_PROVISIONER_TEST_BINARY", &stalled);
    env.set("CAS_SELF_REEXEC_TEST_BINARY", &stalled);
    finish_spawn_with(&mut daemon, "stalled-probe-worker", None, build_mismatch()).await;
    daemon.app.spawning_count = 1;
    daemon.process_worker_control_tick().await;
    assert!(daemon.build_skew_probing());
    for _ in 0..3 {
        let tick_start = Instant::now();
        daemon.process_worker_control_tick().await;
        assert!(tick_start.elapsed() < Duration::from_millis(100));
    }
    assert!(daemon.build_skew_probing());
    settle_build_skew(&mut daemon).await;
    let notices = active_notices(&daemon);
    assert_eq!(notices.len(), 1, "{notices:#?}");
    assert_blocker_notice(&notices[0]);
}
