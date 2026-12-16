use super::spawn_verification::enqueue_spawn_outcome_notice;

// app-test #[test]
pub fn spawn_binding_retries_one_wait_budget_miss_gh1640() {
    use super::spawn_verification::retry_once_on_contention;
    use cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore;

    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let queues = SqliteWorkerTaskQueueStore::open(&root).unwrap();
    let request = crate::store::open_spawn_queue_store(&root).unwrap().enqueue_spawn_with_task_queue(
        1, &["worker".into()], false, None, Some("session"), Some("first"),
        None, None, &["first".into(), "second".into()],
    ).unwrap();
    let writer = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let _spent = cas_store::wait_budget::bound_waits_for(std::time::Duration::ZERO);
    let mut attempts = 0;
    retry_once_on_contention(|| {
        attempts += 1;
        let result = queues.bind_spawn(request, "session", "worker");
        if attempts == 1 {
            assert!(result.is_err(), "the competing transaction must block binding");
            writer.execute_batch("ROLLBACK").unwrap();
        }
        result
    }).unwrap();
    assert_eq!(attempts, 2);
    assert!(cas_store::wait_budget::wait_budget_exhausted());
    let bound = queues.get("session", "worker").unwrap();
    assert_eq!(bound.revision, 1);
    assert_eq!(bound.current_task.as_deref(), Some("first"));
    assert_eq!(bound.pending, ["second"]);

    let mut calls = 0;
    let err = retry_once_on_contention::<()>(|| {
        calls += 1;
        Err(cas_store::wait_budget::budget_exhausted_store_error("shared SQLite connection held by another thread"))
    });
    assert!(err.is_err());
    assert_eq!(calls, 2, "only one retry");
}

// app-test #[test]
pub fn claude_startup_submit_owns_only_unsent_composer_cas_aa10() {
    for (composer, footer, expected) in [
        ("❯ [cas #42 agent-authored 5s first] startup", "", true),
        ("❯ [Pasted text #1 +120 lines]", "", true),
        ("❯ [cas #41 agent-authored 5s first] other input", "", false),
        ("❯ operator draft", "", false),
        ("❯", "", false),
        ("❯ [cas #42 agent-authored 5s first] startup", "Enter to confirm · Esc to cancel", false),
        ("❯ [cas #42 agent-authored 5s first] startup", "esc to interrupt", false),
    ] {
        let rows = vec!["────────────────────".into(), composer.into(), "────────────────────".into(), footer.into()];
        assert_eq!(super::delivery_probes::startup_composer_unsent(&rows, 42), expected, "{rows:?}");
    }
    assert!(!super::delivery_probes::startup_composer_unsent(&["❯ [cas #42 first] shell echo".into()], 42));
    assert!(super::injection_status_reached_transport("awaiting_turn"));
}

// app-test #[test]
pub fn retired_spawn_failure_is_quiet_gh2040() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut worker = cas_types::Agent::new_with_role("old-worker".into(), "old-worker".into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some("factory-session".into());
    worker.status = cas_types::AgentStatus::Shutdown;
    crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
    assert!(super::spawn_verification::enqueue_spawn_outcome_notice(&root, "supervisor", "factory-session", None,
        &worker.name, None, "register", false, "boot failed").unwrap().is_none());
    assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap().is_empty());
    let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
    let mut task = cas_types::Task::new("cas-replaced".into(), "replacement active".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("replacement".into());
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let request = spawns.enqueue_spawn(1, &["never-registered".into()], false, None,
        Some("factory-session"), Some(&task.id)).unwrap();
    for stage in ["register", "preassign"] {
        assert!(super::spawn_verification::enqueue_spawn_outcome_notice(&root, "supervisor", "factory-session", Some(request),
            "never-registered", None, stage, false, "boot failed").unwrap().is_none());
    }
}

// app-test #[test]
pub fn held_cleanup_logs_without_a_supervisor_prompt_cas_af63() {
    use crate::factory::app::render_and_ops::epic_workers::{WorkerCleanupJob, CrashCleanupOutcome, WORKER_CLEANUP_WARN_AFTER};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = crate::factory::daemon::runtime::provisioning_tests::daemon(&root);
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let (held, release) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let _ = release.recv();
        CrashCleanupOutcome { worktree: None }
    });
    let job = WorkerCleanupJob::new("slow-worker".into(), handle);
    let started = job.started;
    daemon.app.register_worker_cleanup(job);
    daemon.poll_worker_cleanup_jobs_at(started + WORKER_CLEANUP_WARN_AFTER - std::time::Duration::from_millis(1));
    assert!(queue.peek_all(10).unwrap().is_empty());
    daemon.poll_worker_cleanup_jobs_at(started + WORKER_CLEANUP_WARN_AFTER);
    daemon.poll_worker_cleanup_jobs_at(started + WORKER_CLEANUP_WARN_AFTER * 2);
    // cas-3e412 row 8: a slow cleanup is logged, never sent to the supervisor.
    assert!(queue.peek_all(10).unwrap().is_empty());
    drop(held);
    daemon.app.join_worker_worktree_cleanups();
}
