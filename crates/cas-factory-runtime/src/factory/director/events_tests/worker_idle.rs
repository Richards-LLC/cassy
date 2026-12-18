use super::*;

// app-test #[test]
pub fn test_detect_worker_idle() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: worker has task.
    detector.initialize(&working_data_for(
        "agent-1",
        "swift-fox",
        "task-1",
        "Test Task",
    ));

    // Tick 1 of sustained idle — must NOT emit (debounce threshold is 2 ticks).
    let idle = idle_data_for("agent-1", "swift-fox");
    let events_tick1 = detector.detect_changes(&idle, None);
    assert!(
        !events_tick1
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "WorkerIdle must not fire after a single idle tick — debouncing prevents spurious \
         idle prompts during close-X → start-Y transitions"
    );

    // Tick 2 of sustained idle — now emit.
    let events_tick2 = detector.detect_changes(&idle, None);
    assert!(
        events_tick2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "WorkerIdle must fire once the agent has been idle for the consecutive-tick threshold"
    );

    // Tick 3 of sustained idle — already emitted, do not re-emit every tick.
    let events_tick3 = detector.detect_changes(&idle, None);
    assert!(
        !events_tick3
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "WorkerIdle must not re-fire on every tick of a sustained idle streak"
    );
}

// app-test #[test]
pub fn test_just_registered_worker_is_suppressed_during_spawn_assignment_window() {
    let registered_at = chrono::Utc::now();
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());
    let mut data = idle_data_for("agent-1", "swift-fox");
    data.agents[0].registered_at = registered_at;
    data.agents[0].last_heartbeat = None;
    detector.initialize(&data);
    let base_instant = std::time::Instant::now();

    let mut saw_idle = false;
    for offset_secs in [2, 4, 6, 8] {
        saw_idle |= detector
            .detect_changes_at(
                &data,
                None,
                base_instant + std::time::Duration::from_secs(offset_secs as u64),
                registered_at + chrono::Duration::seconds(offset_secs),
            )
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. }));
    }

    assert!(
        !saw_idle,
        "a newly registered worker is expected to be taskless during spawn -> assignment"
    );
}

// app-test #[test]
pub fn test_finished_worker_still_emits_once_after_spawn_grace() {
    let registered_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    let now = chrono::Utc::now();
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());
    let mut working = working_data_for("agent-1", "swift-fox", "task-1", "Finished task");
    working.agents[0].registered_at = registered_at;
    detector.initialize(&working);

    let mut idle = idle_data_for("agent-1", "swift-fox");
    idle.agents[0].registered_at = registered_at;
    idle.agents[0].last_heartbeat = None;
    let base_instant = std::time::Instant::now();
    let first = detector.detect_changes_at(&idle, None, base_instant, now);
    let second = detector.detect_changes_at(
        &idle,
        None,
        base_instant + std::time::Duration::from_secs(2),
        now + chrono::Duration::seconds(2),
    );
    let third = detector.detect_changes_at(
        &idle,
        None,
        base_instant + std::time::Duration::from_secs(4),
        now + chrono::Duration::seconds(4),
    );

    assert!(
        !first
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
    );
    assert_eq!(
        second
            .iter()
            .filter(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
            .count(),
        1,
        "a worker that finished real work must remain actionable after the spawn grace"
    );
    assert!(
        !third
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
        "the actionable idle signal must still emit exactly once per idle streak"
    );
}

// app-test #[test]
pub fn test_worker_idle_payload_includes_close_rejected_task_state() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    let mut agent = make_agent("agent-1", "swift-fox", None);
    agent.last_heartbeat = None;
    agent.active_lease = Some(ActiveLeaseSummary {
        task_id: "cas-1234".to_string(),
        task_title: "Fix close gate".to_string(),
        task_status: TaskStatus::InProgress,
        close_rejected_reason: Some("MERGE REQUIRED".to_string()),
    });

    let data = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![agent],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data);

    let _ = detector.detect_changes(&data, None);
    let events = detector.detect_changes(&data, None);
    let idle = events
        .iter()
        .find(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
        .expect("sustained idle should emit WorkerIdle");
    let payload = idle.to_json();

    assert_eq!(payload["worker"], "swift-fox");
    assert_eq!(payload["task_id"], "cas-1234");
    assert_eq!(payload["task_state"], "in_progress");
    assert_eq!(payload["close_rejected"], true);
    assert_eq!(payload["close_rejected_reason"], "MERGE REQUIRED");
    assert!(idle.description().contains("close rejected"));
    assert!(!idle.description().to_lowercase().contains("finished"));
}

/// cas-627f/cas-728b: a MERGE REQUIRED close parks the task as
/// `AwaitingMerge` and releases the worker's lease (cas-8d5b). The worker
/// then sits genuinely idle — `current_task` is `None` (parking doesn't set
/// `InProgress`) for as long as the task stays parked. cas-627f made
/// `active_lease` resolve the parked task again (fallback by assignee +
/// status), so `WorkerIdle` carries the close-rejected payload once the
/// idle streak crosses `IDLE_CONSECUTIVE_TICKS` — same as the InProgress
/// case above. What this test adds: proving `idle_already_emitted` already
/// debounces this to ONE notification per sustained idle streak, not one
/// per 2s tick, WITHOUT any additional Blocked/AwaitingMerge-specific
/// suppression. A prior version of cas-728b's Fix 5 unconditionally
/// suppressed this notification for parked states — that re-hid the exact
/// notification cas-627f fixed; this test locks in the debounce-without-
/// silencing behavior that replaced it.
// app-test #[test]
pub fn test_worker_idle_awaiting_merge_close_rejected_debounces_after_first_fire() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    let mut agent = make_agent("agent-1", "swift-fox", None);
    agent.last_heartbeat = None;
    agent.active_lease = Some(ActiveLeaseSummary {
        task_id: "cas-1234".to_string(),
        task_title: "Fix close gate".to_string(),
        task_status: TaskStatus::AwaitingMerge,
        close_rejected_reason: Some("MERGE REQUIRED".to_string()),
    });

    let data = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![agent],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data);

    let tick1 = detector.detect_changes(&data, None);
    assert!(
        !tick1
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
        "IDLE_CONSECUTIVE_TICKS == 2, so tick-1 must still be suppressed: {tick1:?}"
    );

    let tick2 = detector.detect_changes(&data, None);
    let idle = tick2
        .iter()
        .find(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
        .expect("sustained idle streak should emit WorkerIdle once threshold is crossed");
    let payload = idle.to_json();
    assert_eq!(payload["task_id"], "cas-1234");
    assert_eq!(payload["task_state"], "awaiting_merge");
    assert_eq!(payload["close_rejected_reason"], "MERGE REQUIRED");

    // Same sustained idle streak, task still parked, nothing changed: ticks
    // 3-5 must NOT re-emit WorkerIdle. This is the debounce-after-first-fire
    // guarantee — `idle_already_emitted` stays set until `current_task`
    // becomes `Some` again (worker picks up new work), not merely a
    // few-tick cooldown.
    for _ in 0..3 {
        let repeat = detector.detect_changes(&data, None);
        assert!(
            !repeat
                .iter()
                .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
            "repeated ticks within the same idle streak must not re-fire WorkerIdle \
             for a still-parked task: {repeat:?}"
        );
    }
}

/// Regression test for cas-f9e8.
///
/// Reproduces the close-X → start-Y race that caused spurious "Worker X is
/// idle" prompts: a worker finishes one task and immediately claims another,
/// but a single director refresh lands inside the sub-second window where
/// `agent_tasks[worker] = None`. Before the fix, the old transition-based
/// detector emitted `WorkerIdle` as soon as it observed that None, delivering
/// a stale "idle" prompt to the supervisor after the worker had already
/// resumed work. The consecutive-tick debounce must suppress this.
// app-test #[test]
pub fn test_no_worker_idle_on_transient_close_then_start() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initialize: worker is working on task-1.
    detector.initialize(&working_data_for(
        "agent-1",
        "swift-fox",
        "task-1",
        "First task",
    ));

    // Transient idle: one refresh tick catches the close-X → start-Y gap.
    let events_transient = detector.detect_changes(&idle_data_for("agent-1", "swift-fox"), None);
    assert!(
        !events_transient
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "WorkerIdle must not fire from a single transient idle tick — this is exactly the \
         close-X → start-Y race described in cas-f9e8"
    );

    // Next refresh: worker has claimed task-2. Idle streak should be reset.
    let events_claimed = detector.detect_changes(
        &working_data_for("agent-1", "swift-fox", "task-2", "Second task"),
        None,
    );
    assert!(
        !events_claimed
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "WorkerIdle must not fire once the worker has resumed work on a new task"
    );

    // Sanity: a subsequent sustained idle still emits after the threshold,
    // so the reset didn't break normal idle detection.
    let idle = idle_data_for("agent-1", "swift-fox");
    let _ = detector.detect_changes(&idle, None); // tick 1
    let events_tick2 = detector.detect_changes(&idle, None); // tick 2
    assert!(
        events_tick2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "Sustained idle after a reset must still emit WorkerIdle once the threshold is met"
    );
}

// app-test #[test]
pub fn test_idle_events_suppressed_for_removed_workers() {
    let mut detector = DirectorEventDetector::new(
        vec!["swift-fox".to_string(), "calm-owl".to_string()],
        "supervisor".to_string(),
    );

    // Initial state: both workers have tasks
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![
            make_task("task-1", "Task 1", TaskStatus::InProgress, Some("agent-1")),
            make_task("task-2", "Task 2", TaskStatus::InProgress, Some("agent-2")),
        ],
        epic_tasks: vec![],
        agents: vec![
            make_agent("agent-1", "swift-fox", Some("task-1")),
            make_agent("agent-2", "calm-owl", Some("task-2")),
        ],
        activity: vec![],
        agent_id_to_name: [
            ("agent-1".to_string(), "swift-fox".to_string()),
            ("agent-2".to_string(), "calm-owl".to_string()),
        ]
        .into_iter()
        .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // Shut down swift-fox
    detector.mark_worker_hold("swift-fox");
    detector.remove_worker("swift-fox");
    assert!(
        !detector.is_worker_held("swift-fox"),
        "removing a worker must also clear its in-memory hold"
    );

    // New state: both workers idle (swift-fox's agent might still linger in data)
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![
            make_agent("agent-1", "swift-fox", None),
            make_agent("agent-2", "calm-owl", None),
        ],
        activity: vec![],
        agent_id_to_name: [
            ("agent-1".to_string(), "swift-fox".to_string()),
            ("agent-2".to_string(), "calm-owl".to_string()),
        ]
        .into_iter()
        .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    // Two idle ticks are required to cross the consecutive-tick debounce.
    let _ = detector.detect_changes(&data2, None);
    let events = detector.detect_changes(&data2, None);

    // calm-owl idle event should be emitted
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "calm-owl"
        )),
        "Expected idle event for calm-owl"
    );

    // swift-fox idle event should be suppressed (removed worker)
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "Expected no idle event for removed worker swift-fox"
    );
}

// app-test #[test]
pub fn test_idle_rate_limit_longer_than_general_debounce() {
    use std::time::Duration;

    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: worker has task
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![make_task(
            "task-1",
            "Test Task",
            TaskStatus::InProgress,
            Some("agent-1"),
        )],
        epic_tasks: vec![],
        agents: vec![make_agent("agent-1", "swift-fox", Some("task-1"))],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // Worker goes idle - first event should emit
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![make_agent("agent-1", "swift-fox", None)],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    // Two idle ticks are required to cross the consecutive-tick debounce.
    let _ = detector.detect_changes(&data2, None);
    let events = detector.detect_changes(&data2, None);
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "First idle event should emit"
    );

    // Simulate: worker gets task and goes idle again after 60 seconds
    // (past the 30s general debounce but within the 5-minute idle rate limit).
    // We drive this through detect_changes rather than poking last_state directly
    // so the consecutive-idle counters reset the way they would in production.
    let _ = detector.detect_changes(&data1, None);

    // Manually advance the idle debounce time to 60s ago (past 30s general debounce)
    let key = "idle:swift-fox".to_string();
    if let Some(time) = detector.last_prompt_times.get_mut(&key) {
        *time = std::time::Instant::now() - Duration::from_secs(60);
    }

    let events2 = detector.detect_changes(&data2, None);
    assert!(
        !events2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "Idle event should be rate-limited (within 5-minute window)"
    );
}

/// Regression test for cas-afb7: spawn race where `WorkerIdle` fires before
/// the prompt queue is drained on first poll.
///
/// A freshly spawned worker appears task-less before it has polled its first
/// assignment from the prompt queue. The idle detector must not emit
/// `WorkerIdle` as long as `pending_messages > 0`. Once the queue is drained
/// (pending_messages == 0), normal debounce-threshold idle detection resumes.
// app-test #[test]
pub fn test_no_worker_idle_while_pending_messages_in_queue() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Fresh worker: no task, one pending message (task assignment queued).
    let data_with_pending = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![AgentSummary {
            id: "agent-1".to_string(),
            name: "swift-fox".to_string(),
            status: AgentStatus::Active,
            registered_at: chrono::Utc::now(),
            current_task: None,
            latest_activity: None,
            last_heartbeat: Some(chrono::Utc::now()),
            pending_messages: 1,
            pending_supervisor_messages: 0,
            latest_supervisor_message_at: None,
            active_lease: None,
            effort: None,
            qa_reviewer_between_rounds: false,
        }],
        activity: vec![],
        agent_id_to_name: [("agent-1".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data_with_pending);

    // Two consecutive ticks with pending_messages == 1: must NOT emit WorkerIdle.
    let events_tick1 = detector.detect_changes(&data_with_pending, None);
    let events_tick2 = detector.detect_changes(&data_with_pending, None);
    assert!(
        !events_tick1
            .iter()
            .chain(events_tick2.iter())
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "WorkerIdle must not fire while the worker has unread prompt-queue messages (spawn race)"
    );

    // Once the queue drains (pending_messages == 0), idle detection resumes.
    // IDLE_CONSECUTIVE_TICKS == 2, so tick-1 must still be suppressed.
    let idle = idle_data_for("agent-1", "swift-fox");
    let events_after_drain_tick1 = detector.detect_changes(&idle, None);
    assert!(
        !events_after_drain_tick1
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "First idle tick after queue drained must not fire (debounce threshold not yet reached)"
    );
    // Tick-2 crosses the threshold: WorkerIdle must now fire.
    let events_after_drain_tick2 = detector.detect_changes(&idle, None);
    assert!(
        events_after_drain_tick2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "WorkerIdle must fire once pending messages are gone and idle threshold is met"
    );
}

/// cas-acb4: `DirectorData` agent visibility is decided by the *process-global*
/// `CAS_FACTORY_SESSION`, read at two different moments — and that is why any
/// test touching `DirectorData::load_with_stores` must pin it.
///
/// - `AgentStore::register` stamps an agent's `factory_session` from the env
///   var when the agent carries none (agent_store/ops_agent.rs).
/// - `DirectorData::load_with_stores` then filters agents through
///   `visible_to_factory_session(env)`, and `Some(session)` demands an exact
///   match (director.rs).
///
/// Consistent value at both moments → the agent is visible. A value that
/// CHANGES in between → every agent registered under the old value vanishes
/// from the snapshot, and any assertion about worker state fails with a
/// message about the worker being absent, pointing nowhere near the cause.
///
/// This is the production rule and it is deliberate (strict same-session
/// isolation); the hazard is purely that a test can observe a flip caused by a
/// *different* test mutating the same variable. Pinned here so the next reader
/// of a "worker is present in director data" failure finds the mechanism
/// instead of re-deriving it.
// app-test #[test]
pub fn factory_session_flip_between_registration_and_load_hides_the_agent() {
    use crate::test_env_guard::TestEnvGuard;

    let temp_dir = tempfile::tempdir().unwrap();
    let stores = DirectorStores::open(temp_dir.path()).unwrap();
    stores.task_store.init().unwrap();
    stores.agent_store.init().unwrap();
    stores.event_store.init().unwrap();

    // One guard for the whole test: it owns the shared env lock, so the flip
    // below is ours and cannot be interleaved with another test's.
    let mut env = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);

    let worker = Agent::new_with_role(
        "worker-session".to_string(),
        "flip-worker".to_string(),
        AgentRole::Worker,
    );
    stores.agent_store.register(&worker).unwrap();

    // Same value at both moments: visible.
    let data = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        data.agents.iter().any(|a| a.id == "worker-session"),
        "an agent registered and loaded under the same session value must be visible"
    );

    // The flip a concurrent test would cause: registration happened with no
    // session, the load now sees one.
    env.set("CAS_FACTORY_SESSION", "someone-elses-session");
    let data = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        !data.agents.iter().any(|a| a.id == "worker-session"),
        "a session-scoped load must not see agents from another session — this is \
         the exact disappearance that made the idle-suppression test flaky"
    );
}

// app-test #[test]
pub fn long_backoff_supervisor_message_does_not_permanently_suppress_worker_idle() {
    // cas-acb4: pin `CAS_FACTORY_SESSION` for the whole test. This test
    // registers agents and then loads a `DirectorData` snapshot, and both
    // steps read that process-global variable (see
    // `factory_session_flip_between_registration_and_load_hides_the_agent`).
    // Unpinned, a concurrent test mutating it between the two reads erased
    // every agent from the snapshot and this test failed with "worker is
    // present in director data" — nothing to do with idle suppression, which
    // is what made the failure so misleading. The guard also owns the shared
    // env lock for the duration, so no other test can mutate it mid-body.
    let _env =
        crate::test_env_guard::TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);

    let temp_dir = tempfile::tempdir().unwrap();
    let stores = DirectorStores::open(temp_dir.path()).unwrap();
    stores.task_store.init().unwrap();
    stores.agent_store.init().unwrap();
    stores.event_store.init().unwrap();
    let prompt_queue = stores.prompt_queue_store.as_ref().unwrap();
    prompt_queue.init().unwrap();

    let supervisor = Agent::new_with_role(
        "supervisor-session".to_string(),
        "supervisor".to_string(),
        AgentRole::Supervisor,
    );
    stores.agent_store.register(&supervisor).unwrap();
    let worker = Agent::new_with_role(
        "worker-session".to_string(),
        "backed-off-worker".to_string(),
        AgentRole::Worker,
    );
    stores.agent_store.register(&worker).unwrap();

    let prompt_id = prompt_queue
        .enqueue("supervisor", "backed-off-worker", "assigned work")
        .unwrap();
    let mut retry_at = chrono::Utc::now();
    for _ in 0..6 {
        let disposition = prompt_queue
            .record_retry(
                prompt_id,
                PendingReason::TargetUnavailable,
                Some("pane unavailable"),
            )
            .unwrap();
        let cas_store::PromptRetryDisposition::Scheduled {
            retry_at: scheduled_at,
            ..
        } = disposition
        else {
            panic!("six failed deliveries must remain retryable");
        };
        retry_at = scheduled_at;
    }
    assert!(
        retry_at > chrono::Utc::now() + chrono::Duration::seconds(4),
        "fixture must reach the 5s retry ceiling"
    );

    let data = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    let worker_summary = data
        .agents
        .iter()
        .find(|agent| agent.id == "worker-session")
        .expect("worker is present in director data");
    assert_eq!(
        worker_summary.pending_messages, 0,
        "a row beyond the idle horizon must not look immediately deliverable"
    );
    assert_eq!(worker_summary.pending_supervisor_messages, 0);

    let mut detector = DirectorEventDetector::new(
        vec!["backed-off-worker".to_string()],
        "supervisor".to_string(),
    );
    detector.initialize(&data);
    let clock = Instant::now();
    let utc = worker_summary.registered_at + chrono::Duration::seconds(11);

    let tick_1 = detector.detect_changes_at(&data, None, clock, utc);
    assert!(
        !tick_1
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
    );
    let tick_2 = detector.detect_changes_at(&data, None, clock + Duration::from_secs(2), utc);
    assert!(tick_2.iter().any(|event| matches!(
        event,
        DirectorEvent::WorkerIdle { worker, .. } if worker == "backed-off-worker"
    )));
}

// app-test #[test]
pub fn cas_521d_failed_qa_reviewer_is_not_paged_between_rounds() {
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{NewQaPass, open_qa_pass, claim_qa_pass, resolve_qa_pass};

    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "qa-between-rounds")]);
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 2\n").unwrap();
    let stores = DirectorStores::open(temp_dir.path()).unwrap();
    stores.task_store.init().unwrap();
    stores.agent_store.init().unwrap();
    stores.event_store.init().unwrap();

    let now = chrono::Utc::now();
    let mut reviewer = Agent::new_with_role(
        "reviewer-session".into(),
        "reviewer-worker".into(),
        AgentRole::Worker,
    );
    reviewer.factory_session = Some("qa-between-rounds".into());
    reviewer.registered_at = now - chrono::Duration::minutes(5);
    reviewer.last_heartbeat = now - chrono::Duration::minutes(5);
    stores.agent_store.register(&reviewer).unwrap();

    let mut delivery = Task::new("cas-521d-delivery".into(), "Awaiting a fix round".into());
    delivery.status = TaskStatus::AwaitingMerge;
    delivery.assignee = Some("implementer-session".into());
    stores.task_store.add(&delivery).unwrap();
    let head = "a".repeat(40);
    let pass = open_qa_pass(
        temp_dir.path(),
        &NewQaPass {
            task_id: &delivery.id,
            implementer_agent_id: "implementer-session",
            branch: "factory/implementer",
            bound_head: &head,
            deadline_at: now + chrono::Duration::hours(1),
            max_rounds: 3,
        },
        now,
    )
    .unwrap();
    let pass_id = match pass {
        cas_store::QaPassOpen::Dispatched(pass) => pass.id,
        other => panic!("first QA round should dispatch: {other:?}"),
    };
    // qa_caller_identity supplies the registered name to qa_record.
    claim_qa_pass(temp_dir.path(), &delivery.id, &reviewer.name, now).unwrap();
    let rejected = resolve_qa_pass(
        temp_dir.path(),
        &delivery.id,
        &reviewer.name,
        QaVerdict::Rejected,
        "fix needed",
        None,
        "/tmp/LEDGER.md",
        now,
    )
    .unwrap();

    let routed = integration::host().route_qa_rejection(temp_dir.path(), &rejected, &reviewer.name);
    let reopened = stores.task_store.get(&delivery.id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Open, "{routed}");
    assert_eq!(reopened.assignee, delivery.assignee);

    let before = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    let mut detector = DirectorEventDetector::new(
        vec!["reviewer-worker".into()],
        "supervisor".into(),
    );
    detector.initialize(&before);
    let base = std::time::Instant::now();
    for tick in 0..3 {
        let events = detector.detect_changes_at(
            &before,
            None,
            base + std::time::Duration::from_secs(tick * 2),
            now + chrono::Duration::seconds((tick * 2) as i64),
        );
        assert!(
            !events.iter().any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
            "a reviewer between a rejected pass and the next round is not idle for assignment: {events:?}"
        );
    }

    let mut fixing = stores.task_store.get(&delivery.id).unwrap();
    fixing.status = TaskStatus::InProgress;
    stores.task_store.update(&fixing).unwrap();
    let fixing = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        fixing.agents.iter().find(|agent| agent.id == reviewer.id)
            .unwrap().qa_reviewer_between_rounds
    );

    // Exhausting the configured limit must release the reviewer even while
    // the delivery remains non-terminal.
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 1\n").unwrap();
    let exhausted = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        !exhausted.agents.iter().find(|agent| agent.id == reviewer.id)
            .unwrap().qa_reviewer_between_rounds
    );
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 2\n").unwrap();

    // The suppression is scoped to the interval between rounds. Once the
    // delivery is terminal, the former reviewer becomes an ordinary idle worker.
    let mut completed = stores.task_store.get(&delivery.id).unwrap();
    completed.status = TaskStatus::Closed;
    completed.closed_at = Some(now + chrono::Duration::seconds(10));
    completed.terminal_outcome = Some(TaskTerminalOutcome::Delivered);
    stores.task_store.update(&completed).unwrap();
    let after = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    let first = detector.detect_changes_at(
        &after,
        None,
        base + std::time::Duration::from_secs(10),
        now + chrono::Duration::seconds(10),
    );
    let second = detector.detect_changes_at(
        &after,
        None,
        base + std::time::Duration::from_secs(12),
        now + chrono::Duration::seconds(12),
    );
    assert!(
        first.iter().chain(&second).any(|event| matches!(
            event,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "reviewer-worker"
        )),
        "the reviewer must become eligible again when the delivery leaves the failed-round gap"
    );
    assert!(!pass_id.is_empty());
}

// app-test #[test]
pub fn delivered_supervisor_message_keeps_current_idle_streak_suppressed() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());
    detector.initialize(&working_data_for(
        "agent-1",
        "swift-fox",
        "task-1",
        "Work Item",
    ));

    let clock = Instant::now();
    let utc = chrono::Utc::now();
    let idle = idle_data_for("agent-1", "swift-fox");
    detector.detect_changes_at(&idle, None, clock, utc);

    let mut contacted = idle.clone();
    contacted.agents[0].pending_messages = 1;
    contacted.agents[0].pending_supervisor_messages = 1;
    contacted.agents[0].latest_supervisor_message_at = Some(utc + chrono::Duration::seconds(1));
    detector.detect_changes_at(
        &contacted,
        None,
        clock + Duration::from_secs(1),
        utc + chrono::Duration::seconds(1),
    );

    contacted.agents[0].pending_messages = 0;
    contacted.agents[0].pending_supervisor_messages = 0;
    for seconds in 2..8 {
        let events = detector.detect_changes_at(
            &contacted,
            None,
            clock + Duration::from_secs(seconds),
            utc + chrono::Duration::seconds(seconds as i64),
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
            "delivered supervisor contact must handle the current idle streak: {events:?}"
        );
    }

    detector.detect_changes_at(
        &working_data_for("agent-1", "swift-fox", "task-2", "Next Work"),
        None,
        clock + Duration::from_secs(10),
        utc + chrono::Duration::seconds(10),
    );
    let later_idle_tick_1 = detector.detect_changes_at(
        &contacted,
        None,
        clock + Duration::from_secs(20),
        utc + chrono::Duration::seconds(20),
    );
    let later_idle_tick_2 = detector.detect_changes_at(
        &contacted,
        None,
        clock + Duration::from_secs(21),
        utc + chrono::Duration::seconds(21),
    );
    assert!(
        !later_idle_tick_1
            .iter()
            .any(|event| matches!(event, DirectorEvent::WorkerIdle { .. }))
    );
    assert!(later_idle_tick_2.iter().any(|event| matches!(
        event,
        DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
    )));
}

// ---------------------------------------------------------------------------
// cas-4038: WorkerIdle must not fire for a live, recently-active worker
// ---------------------------------------------------------------------------

/// Build an agent snapshot with `latest_activity` set to `activity_ago_secs` seconds
/// before `base_utc`, and heartbeat `heartbeat_ago_secs` seconds before `base_utc`.
fn make_agent_active(
    id: &str,
    name: &str,
    heartbeat_ago_secs: i64,
    activity_ago_secs: i64,
    base_utc: chrono::DateTime<chrono::Utc>,
) -> AgentSummary {
    use chrono::Duration as CDuration;
    AgentSummary {
        id: id.to_string(),
        name: name.to_string(),
        status: AgentStatus::Active,
        registered_at: base_utc - CDuration::minutes(5),
        current_task: None, // task-less between turns
        latest_activity: Some((
            "tool_call".to_string(),
            base_utc - CDuration::seconds(activity_ago_secs),
        )),
        last_heartbeat: Some(base_utc - CDuration::seconds(heartbeat_ago_secs)),
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    }
}

fn active_agent_data(agent: AgentSummary) -> DirectorData {
    let id = agent.id.clone();
    let name = agent.name.clone();
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![agent],
        activity: vec![],
        agent_id_to_name: [(id, name)].into_iter().collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

/// A worker with current_task=None but a fresh heartbeat and recent activity
/// must NOT trigger WorkerIdle, even after the consecutive-tick threshold.
/// This is the "between turns / mid-work" scenario from the cas-4038 description
/// (e.g. agile-cobra-92 flagged idle while it had uncommitted work).
// app-test #[test]
pub fn test_no_worker_idle_for_recently_active_worker() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Worker has fresh heartbeat (5s old) and recent activity (30s old). No current_task.
    let agent = make_agent_active("agent-1", "swift-fox", 5, 30, base_utc);
    let data = active_agent_data(agent);

    detector.initialize(&data);

    // Run enough ticks to exceed IDLE_CONSECUTIVE_TICKS with a frozen now_utc
    // (heartbeat and activity still appear fresh from the detector's perspective).
    for _ in 0..5 {
        let events = detector.detect_changes_at(&data, None, t0, base_utc);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
            "WorkerIdle must NOT fire for a worker with fresh heartbeat + recent activity: {events:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// cas-b67d: never nudge supervisor/lead as an idle worker
// ---------------------------------------------------------------------------

/// The supervisor must NEVER appear as the `worker` field in a WorkerIdle
/// event. In cas-fb94 the director sent "Worker fierce-puma-23 is idle…"
/// to the primary agent because is_factory_agent includes the supervisor.
/// After the fix, supervisor agents are silently skipped in idle detection.
// app-test #[test]
pub fn test_supervisor_never_emits_worker_idle() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Both a worker and the supervisor appear in data.agents with no task.
    let data_both_idle = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![
            make_agent("agent-w", "swift-fox", None),
            make_agent("agent-s", "supervisor", None),
        ],
        activity: vec![],
        agent_id_to_name: [
            ("agent-w".to_string(), "swift-fox".to_string()),
            ("agent-s".to_string(), "supervisor".to_string()),
        ]
        .into_iter()
        .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data_both_idle);

    // Run enough ticks to cross IDLE_CONSECUTIVE_TICKS for both agents.
    let _ = detector.detect_changes(&data_both_idle, None);
    let events = detector.detect_changes(&data_both_idle, None);

    // Worker may emit WorkerIdle — supervisor must NOT.
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "supervisor"
        )),
        "Supervisor must never appear as an idle WORKER in WorkerIdle events: {events:?}"
    );
}

/// Once the worker's heartbeat goes stale (no heartbeat for > threshold), the
/// fresh-heartbeat gate is inactive and normal idle detection fires after the
/// consecutive-tick threshold.
// app-test #[test]
pub fn test_worker_idle_fires_when_heartbeat_stale() {
    let base_utc = chrono::Utc::now();
    let t0 = std::time::Instant::now();

    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Worker initially had a task (to establish the streak-reset baseline).
    detector.initialize(&working_data_for("agent-1", "swift-fox", "task-1", "Work"));

    // Worker now has stale heartbeat (120s old) — beyond the fresh-heartbeat window.
    let agent = make_agent_active("agent-1", "swift-fox", 120, 300, base_utc);
    let data = active_agent_data(agent);

    // now_utc == base_utc, so heartbeat appears 120s old.
    // Tick 1: not yet at threshold.
    let ev1 = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        !ev1.iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "Tick 1 with stale heartbeat must not fire (still below consecutive threshold): {ev1:?}"
    );

    // Tick 2: crosses IDLE_CONSECUTIVE_TICKS — WorkerIdle must fire.
    let ev2 = detector.detect_changes_at(&data, None, t0, base_utc);
    assert!(
        ev2.iter().any(|e| matches!(
            e,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"
        )),
        "WorkerIdle must fire for genuinely-idle worker (stale heartbeat) after threshold: {ev2:?}"
    );
}

// ── cas-c790 regression tests ─────────────────────────────────────────────────

/// cas-c790: WorkerIdle must NEVER fire for the supervisor, even when the
/// supervisor's name has been added to worker_names via `add_worker`.
///
/// The original recurrence (cas-c790 / cas-b67d) was traced to a path where
/// the supervisor name could enter worker_names during resume/reconnect, causing
/// `is_worker_agent_name` to return true for the lead. Two guards now close the
/// gap: `add_worker` rejects the supervisor's own name, and `is_worker_agent_name`
/// explicitly excludes the supervisor even if the list is corrupted.
// app-test #[test]
pub fn test_c790_worker_idle_never_fires_for_supervisor() {
    let supervisor = "team-lead-zen";
    let t0 = std::time::Instant::now();
    let base_utc = chrono::Utc::now();

    // Detector with no workers — single-session run.
    let mut detector = DirectorEventDetector::new(vec![], supervisor.to_string());

    // Attempt to add the supervisor to worker_names via the mutator.
    // add_worker must silently reject this (the guard closes the race window).
    detector.add_worker(supervisor.to_string());

    // Initialize with the supervisor as the sole agent, no task assigned.
    let data = idle_data_for("sup-session-id", supervisor);
    detector.initialize(&data);

    // Run 2 ticks (> IDLE_CONSECUTIVE_TICKS=2 threshold) to give it every
    // opportunity to fire.
    let ev1 = detector.detect_changes_at(&data, None, t0, base_utc);
    let ev2 = detector.detect_changes_at(&data, None, t0, base_utc);

    let fired = ev1
        .iter()
        .chain(ev2.iter())
        .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. }));

    assert!(
        !fired,
        "cas-c790: WorkerIdle must never fire for the supervisor, even after add_worker \
         attempted to add them to the worker list. Events: {ev1:?}, {ev2:?}"
    );
}

/// cas-c790: Legitimate workers must still produce WorkerIdle events — the
/// supervisor guard must not accidentally suppress real workers.
// app-test #[test]
pub fn test_c790_worker_idle_still_fires_for_real_workers() {
    let t0 = std::time::Instant::now();
    let base_utc = chrono::Utc::now();

    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initialize with the worker active and then immediately idle.
    detector.initialize(&working_data_for("agent-1", "swift-fox", "task-1", "Work"));
    let data = idle_data_for("agent-1", "swift-fox");

    // 2 ticks to cross the threshold.
    let ev1 = detector.detect_changes_at(&data, None, t0, base_utc);
    let ev2 = detector.detect_changes_at(&data, None, t0, base_utc);

    let fired = ev1
        .iter()
        .chain(ev2.iter())
        .any(|e| matches!(e, DirectorEvent::WorkerIdle { worker, .. } if worker == "swift-fox"));

    assert!(
        fired,
        "cas-c790: WorkerIdle must still fire for a legitimate worker after the supervisor \
         guard is added. Events: {ev1:?}, {ev2:?}"
    );
}

/// AC (c): a worker explicitly put on hold must never be flagged
/// `WorkerIdle`, no matter how many ticks it sits idle — the hold is a
/// deliberate supervisor pause, not idle-needing-work.
// app-test #[test]
pub fn test_09d0_held_worker_never_flags_idle() {
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.mark_worker_hold("lively-crow");
    assert!(detector.is_worker_held("lively-crow"));

    let data = idle_data_for("agent-1", "lively-crow");
    detector.initialize(&data);

    // Drive several ticks past IDLE_CONSECUTIVE_TICKS — a non-held worker
    // would have fired WorkerIdle by now (see the idle-detection tests
    // above using the same `idle_data_for` fixture).
    let mut saw_idle = false;
    for _ in 0..5 {
        let events = detector.detect_changes(&data, None);
        if events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. }))
        {
            saw_idle = true;
        }
    }
    assert!(!saw_idle, "a held worker must never emit WorkerIdle");
}

/// Clearing a hold resumes normal idle detection on subsequent ticks.
// app-test #[test]
pub fn test_09d0_clearing_hold_resumes_idle_detection() {
    let mut detector =
        DirectorEventDetector::new(vec!["lively-crow".to_string()], "supervisor".to_string());
    detector.mark_worker_hold("lively-crow");

    let data = idle_data_for("agent-1", "lively-crow");
    detector.initialize(&data);
    for _ in 0..3 {
        detector.detect_changes(&data, None);
    }

    detector.clear_worker_hold("lively-crow");
    assert!(!detector.is_worker_held("lively-crow"));

    // IDLE_CONSECUTIVE_TICKS is 2 — two ticks after release must emit.
    detector.detect_changes(&data, None);
    let events = detector.detect_changes(&data, None);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DirectorEvent::WorkerIdle { .. })),
        "idle detection must resume once the hold is cleared: {events:?}"
    );
}
