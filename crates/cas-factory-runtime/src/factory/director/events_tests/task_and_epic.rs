use super::*;

// app-test #[test]
pub fn test_detect_task_assigned() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: task unassigned
    let data1 = DirectorData {
        ready_tasks: vec![make_task("task-1", "Test Task", TaskStatus::Open, None)],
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
    detector.initialize(&data1);

    // New state: task assigned to swift-fox
    let data2 = DirectorData {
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

    let events = detector.detect_changes(&data2, None);

    assert!(events.iter().any(|e| matches!(
        e,
        DirectorEvent::TaskAssigned { task_id, worker, .. }
            if task_id == "task-1" && worker == "swift-fox"
    )));
}

// app-test #[test]
pub fn test_detect_task_completed() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: task in progress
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

    // New state: task completed (no longer in in_progress_tasks)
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

    let events = detector.detect_changes(&data2, None);

    assert!(events.iter().any(|e| matches!(
        e,
        DirectorEvent::TaskCompleted { task_id, worker, .. }
            if task_id == "task-1" && worker == "swift-fox"
    )));
}

// app-test #[test]
pub fn test_ignore_non_factory_agents() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state
    let data1 = DirectorData {
        ready_tasks: vec![make_task("task-1", "Test Task", TaskStatus::Open, None)],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // New state: task assigned to agent not in factory
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![make_task(
            "task-1",
            "Test Task",
            TaskStatus::InProgress,
            Some("other-agent"),
        )],
        epic_tasks: vec![],
        agents: vec![make_agent("other-agent", "other-agent", Some("task-1"))],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    // Should not detect assignment since "other-agent" is not in factory
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::TaskAssigned { .. }))
    );
}

// app-test #[test]
pub fn test_debouncing() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: task unassigned
    let data1 = DirectorData {
        ready_tasks: vec![make_task("task-1", "Test Task", TaskStatus::Open, None)],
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
    detector.initialize(&data1);

    // First assignment - should emit event
    let data2 = DirectorData {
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

    let events1 = detector.detect_changes(&data2, None);
    assert_eq!(events1.len(), 1);
    assert!(matches!(
        &events1[0],
        DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1"
    ));

    // Re-initialize and try again immediately - should be debounced
    detector.last_state = DirectorState::from_data(&data1);
    let events2 = detector.detect_changes(&data2, None);
    assert!(
        events2.is_empty(),
        "Expected debounced event, but got {events2:?}"
    );
}

// app-test #[test]
pub fn test_debounce_key_uniqueness() {
    // Different event types should have different keys
    let assigned = DirectorEvent::TaskAssigned {
        task_id: "task-1".to_string(),
        task_title: "Title".to_string(),
        worker: "worker-1".to_string(),
    };
    let completed = DirectorEvent::TaskCompleted {
        task_id: "task-1".to_string(),
        task_title: "Title".to_string(),
        worker: "worker-1".to_string(),
    };

    assert_ne!(assigned.debounce_key(), completed.debounce_key());

    // Same event type with different tasks should have different keys
    let assigned2 = DirectorEvent::TaskAssigned {
        task_id: "task-2".to_string(),
        task_title: "Title".to_string(),
        worker: "worker-1".to_string(),
    };

    assert_ne!(assigned.debounce_key(), assigned2.debounce_key());

    // Same event type with same task but different worker should have different keys
    let assigned3 = DirectorEvent::TaskAssigned {
        task_id: "task-1".to_string(),
        task_title: "Title".to_string(),
        worker: "worker-2".to_string(),
    };

    assert_ne!(assigned.debounce_key(), assigned3.debounce_key());
}

// app-test #[test]
pub fn test_detect_epic_started() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: epic is open
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::Open)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // New state: epic started (in progress)
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::InProgress)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    assert!(events.iter().any(|e| matches!(
        e,
        DirectorEvent::EpicStarted { epic_id, epic_title }
            if epic_id == "epic-1" && epic_title == "Test Epic"
    )));
}

// app-test #[test]
pub fn test_detect_epic_completed() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: epic is in progress
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::InProgress)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // New state: epic completed
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::Closed)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    assert!(events.iter().any(|e| matches!(
        e,
        DirectorEvent::EpicCompleted { epic_id } if epic_id == "epic-1"
    )));
}

// app-test #[test]
pub fn test_no_epic_event_when_unchanged() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: epic is in progress
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::InProgress)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // Same state: epic still in progress
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic("epic-1", "Test Epic", TaskStatus::InProgress)],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    // No epic events should be emitted
    assert!(!events.iter().any(|e| matches!(
        e,
        DirectorEvent::EpicStarted { .. } | DirectorEvent::EpicCompleted { .. }
    )));
}

// app-test #[test]
pub fn test_detect_epic_started_open_with_branch() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: no epics
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // New state: an Open epic with a branch appears (auto-created by supervisor)
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic_with_branch(
            "epic-1",
            "New Epic",
            TaskStatus::Open,
            "epic/new-epic",
        )],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::EpicStarted { epic_id, epic_title }
                if epic_id == "epic-1" && epic_title == "New Epic"
        )),
        "Open-with-branch epic should fire EpicStarted"
    );
}

// app-test #[test]
pub fn test_no_duplicate_epic_started_for_existing_open_with_branch() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: already has an Open epic with branch
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic_with_branch(
            "epic-1",
            "Existing Epic",
            TaskStatus::Open,
            "epic/existing",
        )],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // Same state: epic still Open with branch
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![make_epic_with_branch(
            "epic-1",
            "Existing Epic",
            TaskStatus::Open,
            "epic/existing",
        )],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::EpicStarted { .. })),
        "Should not fire EpicStarted for already-tracked Open-with-branch epic"
    );
}

// app-test #[test]
pub fn test_in_progress_epic_takes_priority_over_open_with_branch() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial state: no epics
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    detector.initialize(&data1);

    // Both an Open-with-branch and an InProgress epic appear
    let data2 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![
            make_epic_with_branch("epic-open", "Open Epic", TaskStatus::Open, "epic/open"),
            make_epic("epic-active", "Active Epic", TaskStatus::InProgress),
        ],
        agents: vec![],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = detector.detect_changes(&data2, None);

    // InProgress should win
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::EpicStarted { epic_id, .. } if epic_id == "epic-active"
        )),
        "InProgress epic should take priority over Open-with-branch"
    );
}

// ---------------------------------------------------------------------------
// cas-177f: terminal-status guard on TaskAssigned dispatch
// ---------------------------------------------------------------------------

/// A recently-closed task must not produce a fresh TaskAssigned event, even
/// when an idle worker happens to appear on the same refresh tick. This is
/// the exact shape of the cas-177f repro — solid-jay-17 closed cas-953d and
/// kept getting re-dispatched.
// app-test #[test]
pub fn test_closed_task_not_redispatched_to_idle_worker() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial: task in progress for swift-fox
    let data1 = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![make_task(
            "task-1",
            "Closed Task",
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

    // Worker closes task → disappears from active sets, worker goes idle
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

    let events = detector.detect_changes(&data2, None);

    // TaskCompleted is fine and expected; TaskAssigned for task-1 must NOT fire
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1"
        )),
        "Closed task must not produce a TaskAssigned event: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "task-1"
        )),
        "Expected TaskCompleted when in-progress task disappears"
    );
}

/// Defensive guard: if a Closed task somehow leaks into `ready_tasks` (e.g.
/// future refactor of the data-loading filter in
/// `crates/cas-factory/src/director.rs`), `detect_changes` must still refuse
/// to fire TaskAssigned for it. This is the "belt-and-suspenders" scenario
/// the cas-177f acceptance criteria asks for.
// app-test #[test]
pub fn test_closed_task_leaked_into_ready_tasks_not_dispatched() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial: empty
    let data1 = DirectorData {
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
    detector.initialize(&data1);

    // Synthetic: closed task with an assignee pushed into ready_tasks. In the
    // current code path this can't happen because the data loader filters by
    // status, but the events module must not rely on that invariant.
    let data2 = DirectorData {
        ready_tasks: vec![make_task(
            "task-1",
            "Leaked Closed Task",
            TaskStatus::Closed,
            Some("agent-1"),
        )],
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

    let events = detector.detect_changes(&data2, None);

    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1"
        )),
        "Closed task in ready_tasks must not produce TaskAssigned: {events:?}"
    );
}

/// A Blocked task (which currently shares the `ready_tasks` bucket with Open
/// per `crates/cas-factory/src/director.rs:228`) must not be dispatched to a
/// worker. This extends the older `bugfix_director_dispatches_blocked_tasks`
/// memory by pinning the behavior in the events module.
// app-test #[test]
pub fn test_blocked_task_not_dispatched() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    let data1 = DirectorData {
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
    detector.initialize(&data1);

    // Supervisor sets a Blocked task's assignee to swift-fox. The data loader
    // puts blocked tasks into `ready_tasks`, which is how they reach the
    // detector today.
    let data2 = DirectorData {
        ready_tasks: vec![make_task(
            "task-1",
            "Blocked Task",
            TaskStatus::Blocked,
            Some("agent-1"),
        )],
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

    let events = detector.detect_changes(&data2, None);

    // TaskBlocked is expected (separate dispatch concern, routed to
    // supervisor not worker); TaskAssigned must NOT fire.
    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1"
        )),
        "Blocked task must not produce TaskAssigned: {events:?}"
    );
}

// app-test #[test]
pub fn cas_521d_open_gate_blocking_epic_suppresses_epic_close_prompt() {
    use crate::test_env_guard::TestEnvGuard;

    let _env = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
    for blocking_gate in [true, false] {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let mut epic = Task::new("cas-521d-epic".into(), "Rollout epic".into());
        epic.task_type = TaskType::Epic;
        stores.task_store.add(&epic).unwrap();

        let mut child = Task::new("cas-521d-child".into(), "Last implementation task".into());
        child.status = TaskStatus::InProgress;
        stores.task_store.add(&child).unwrap();
        stores
            .task_store
            .add_dependency(&Dependency::new(
                child.id.clone(),
                epic.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        if blocking_gate {
            let mut gate = Task::new("cas-521d-gate".into(), "Operator rollout gate".into());
            gate.task_type = TaskType::Gate;
            stores.task_store.add(&gate).unwrap();
            // A rollout decision can block epic completion without being a child task.
            stores
                .task_store
                .add_dependency(&Dependency::new(
                    epic.id.clone(),
                    gate.id.clone(),
                    DependencyType::Blocks,
                ))
                .unwrap();
        }

        let before = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        let mut detector = DirectorEventDetector::new(Vec::new(), "supervisor".into());
        detector.initialize(&before);

        let mut completed = stores.task_store.get(&child.id).unwrap();
        completed.status = TaskStatus::Closed;
        completed.closed_at = Some(chrono::Utc::now());
        completed.terminal_outcome = Some(TaskTerminalOutcome::Delivered);
        stores.task_store.update(&completed).unwrap();

        let after = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        let events = detector.detect_changes_at(
            &after,
            Some(&epic.id),
            std::time::Instant::now(),
            chrono::Utc::now(),
        );
        assert_eq!(
            events.iter().any(|event| matches!(
                event,
                DirectorEvent::EpicAllSubtasksClosed { epic_id, .. } if epic_id == &epic.id
            )),
            !blocking_gate,
            "only an open rollout gate suppresses the epic close prompt: {events:?}"
        );
        assert_eq!(
            supervisor_actionable_state(
                &after,
                Some(&epic.id),
                "supervisor",
                &HashSet::new(),
                |_| None,
            )
            .is_none(),
            blocking_gate,
            "the assembly/close nudge must follow the same gate boundary"
        );
    }
}

/// Covariance with cas-3bd4: a Closed task can still carry a stale
/// `assignee` field (supervisor-close path historically didn't clear it).
/// If that task ever reaches the event detector — via a future refactor of
/// the ready_tasks filter, a stale cache, or a cross-session data race —
/// the terminal-status guard must fire BEFORE the lingering assignee is
/// reinterpreted as an active assignment. Explicitly pin that behavior.
// app-test #[test]
pub fn test_closed_task_with_stale_assignee_not_redispatched() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial: empty. Detector's last_state has no knowledge of task-1.
    let data1 = DirectorData {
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
    detector.initialize(&data1);

    // A Closed task is synthesized into ready_tasks with a stale assignee
    // (matches the cas-3bd4 close-path condition). The data loader should
    // never produce this, but the detector must not depend on that —
    // specifically because supervisor-close once left assignee populated
    // on Closed rows. The guard must fire regardless of what last_state
    // looked like before the task appeared.
    let data2 = DirectorData {
        ready_tasks: vec![make_task(
            "task-1",
            "Closed With Stale Assignee",
            TaskStatus::Closed,
            Some("agent-1"),
        )],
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

    let events = detector.detect_changes(&data2, None);

    assert!(
        !events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1"
        )),
        "Closed task with stale assignee must not produce TaskAssigned: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// cas-55dc: TaskCompleted edge-trigger + state-guard
// ---------------------------------------------------------------------------

/// Regression for cas-55dc facet A: TaskCompleted must fire at most ONCE per
/// genuine completion, never re-fire on active-set churn/oscillation.
///
/// Scenario:
///   1. Task is InProgress → disappears → TaskCompleted emitted.
///   2. Task reappears (lease oscillation / active-set churn).
///   3. Task disappears again → TaskCompleted must NOT re-fire.
// app-test #[test]
pub fn test_task_completed_no_refire_on_oscillation() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial: task is in-progress.
    detector.initialize(&working_data_for(
        "agent-1",
        "swift-fox",
        "task-1",
        "Work Item",
    ));

    // Tick: task disappears (closed / completed). Should emit TaskCompleted once.
    let events1 = detector.detect_changes(&idle_data_for("agent-1", "swift-fox"), None);
    assert!(
        events1.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "task-1"
        )),
        "TaskCompleted must fire when InProgress task leaves active sets: {events1:?}"
    );

    // Tick: task reappears (oscillation — lease re-acquired, task back in InProgress).
    detector.detect_changes(
        &working_data_for("agent-1", "swift-fox", "task-1", "Work Item"),
        None,
    );

    // Tick: task disappears again. Must NOT re-emit TaskCompleted.
    let events3 = detector.detect_changes(&idle_data_for("agent-1", "swift-fox"), None);
    assert!(
        !events3.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "task-1"
        )),
        "TaskCompleted must not re-fire on active-set churn/oscillation: {events3:?}"
    );
}

/// Regression for cas-55dc facet B: the state-guard must block re-emission even
/// after the 30s debounce window expires. Uses an injectable clock so the test
/// does NOT rely on the debounce timer — it isolates the HashSet guard.
///
/// Calls `detect_changes_at` with a synthetic `now` that is 31 s ahead of the
/// first emission, bypassing the debounce window. Without the state-guard the
/// second emission would sneak through; with the guard it must not.
// app-test #[test]
pub fn test_task_completed_state_guard_independent_of_debounce() {
    use std::time::{Duration, Instant};

    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // t=0: task InProgress.
    detector.initialize(&working_data_for(
        "agent-1",
        "swift-fox",
        "task-1",
        "Work Item",
    ));

    let t0 = Instant::now();
    let t0_utc = chrono::Utc::now();

    // t=0: task disappears → first TaskCompleted.
    let events1 =
        detector.detect_changes_at(&idle_data_for("agent-1", "swift-fox"), None, t0, t0_utc);
    assert!(
        events1.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "task-1"
        )),
        "TaskCompleted must fire on first disappearance: {events1:?}"
    );

    // Oscillation: task reappears.
    detector.detect_changes_at(
        &working_data_for("agent-1", "swift-fox", "task-1", "Work Item"),
        None,
        t0 + Duration::from_secs(1),
        t0_utc + chrono::Duration::seconds(1),
    );

    // t+31s: task disappears again. Debounce would allow re-emission (31s > 30s
    // DEBOUNCE_DURATION) but the state-guard must block it.
    let events3 = detector.detect_changes_at(
        &idle_data_for("agent-1", "swift-fox"),
        None,
        t0 + Duration::from_secs(31),
        t0_utc + chrono::Duration::seconds(31),
    );
    assert!(
        !events3.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "task-1"
        )),
        "State-guard must block TaskCompleted re-emission even past debounce window: {events3:?}"
    );
}

/// cas-8563b (audit L3 P3): a pre-assigned spawn is told its task by the
/// spawn brief, so the director must not send a second `TaskAssigned` for the
/// same (task, worker) — while a different task for that worker still fires.
// app-test #[test]
pub fn test_spawn_brief_suppresses_duplicate_task_assigned() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());
    detector.initialize(&idle_data_for("agent-1", "swift-fox"));

    detector.note_assignment_briefed("task-1", "swift-fox");
    let events = detector.detect_changes(
        &working_data_for("agent-1", "swift-fox", "task-1", "Work Item"),
        None,
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-1")),
        "a briefed pre-assignment must not also emit TaskAssigned: {events:?}"
    );

    detector.detect_changes(&idle_data_for("agent-1", "swift-fox"), None);
    let events = detector.detect_changes(
        &working_data_for("agent-1", "swift-fox", "task-2", "Next Item"),
        None,
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DirectorEvent::TaskAssigned { task_id, .. } if task_id == "task-2")),
        "an unbriefed assignment still emits TaskAssigned: {events:?}"
    );
}

/// Regression for cas-55dc: TaskAssigned must also carry an oscillation guard —
/// once announced for (task_id, worker), do not re-announce when the same
/// assignment reappears after transient active-set churn.
// app-test #[test]
pub fn test_task_assigned_no_refire_on_oscillation() {
    let mut detector =
        DirectorEventDetector::new(vec!["swift-fox".to_string()], "supervisor".to_string());

    // Initial: task unassigned.
    let unassigned = DirectorData {
        ready_tasks: vec![make_task("task-1", "Work Item", TaskStatus::Open, None)],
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
    detector.initialize(&unassigned);

    // Tick: task assigned to swift-fox → must emit TaskAssigned once.
    let assigned = working_data_for("agent-1", "swift-fox", "task-1", "Work Item");
    let events1 = detector.detect_changes(&assigned, None);
    assert!(
        events1.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, worker, .. }
                if task_id == "task-1" && worker == "swift-fox"
        )),
        "TaskAssigned must fire on first assignment: {events1:?}"
    );

    // Tick: task temporarily disappears from active sets (lease oscillation).
    detector.detect_changes(&idle_data_for("agent-1", "swift-fox"), None);

    // Tick: task reappears with the SAME assignee.
    let events3 = detector.detect_changes(&assigned, None);
    assert!(
        !events3.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskAssigned { task_id, worker, .. }
                if task_id == "task-1" && worker == "swift-fox"
        )),
        "TaskAssigned must not re-fire when same assignment reappears after oscillation: {events3:?}"
    );
}
