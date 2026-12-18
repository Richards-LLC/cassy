// app-test #[test]
pub fn detect_epic_prefers_epic_with_active_subtasks_over_stale() {
    use cas_factory::{EpicState, TaskSummary};
    use cas_types::{Priority, TaskStatus, TaskType};

    let active_epic_id = "cas-active";
    let stale_epic_id = "cas-zzz-stale"; // Higher ID — would win with old heuristic

    let data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-ready".to_string(),
            title: "Ready subtask".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(active_epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: vec![TaskSummary {
            id: "task-ip".to_string(),
            title: "In-progress subtask".to_string(),
            status: TaskStatus::InProgress,
            priority: Priority::MEDIUM,
            assignee: Some("worker-1".to_string()),
            task_type: TaskType::Task,
            epic: Some(active_epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        epic_tasks: vec![
            TaskSummary {
                id: stale_epic_id.to_string(),
                title: "Stale Epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/stale".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
            TaskSummary {
                id: active_epic_id.to_string(),
                title: "Active Epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/active".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let state = super::detect_epic_state(&data, None);
    match state {
        EpicState::Active { epic_id, .. } => {
            assert_eq!(
                epic_id, active_epic_id,
                "Should prefer epic with in-progress subtasks, not stale epic with higher ID"
            );
        }
        other => panic!("Expected Active, got {other:?}"),
    }
}

// app-test #[test]
pub fn detect_epic_falls_back_to_ready_subtasks_when_no_in_progress() {
    use cas_factory::{EpicState, TaskSummary};
    use cas_types::{Priority, TaskStatus, TaskType};

    let active_epic_id = "cas-active";
    let stale_epic_id = "cas-zzz-stale";

    let data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-ready".to_string(),
            title: "Ready subtask".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(active_epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![
            TaskSummary {
                id: stale_epic_id.to_string(),
                title: "Stale Epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/stale".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
            TaskSummary {
                id: active_epic_id.to_string(),
                title: "Active Epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/active".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let state = super::detect_epic_state(&data, None);
    match state {
        EpicState::Active { epic_id, .. } => {
            assert_eq!(
                epic_id, active_epic_id,
                "Should prefer epic with ready subtasks over stale epic with no subtasks"
            );
        }
        other => panic!("Expected Active, got {other:?}"),
    }
}

// app-test #[test]
pub fn detect_epic_preferred_id_takes_priority_over_heuristic() {
    use cas_factory::{EpicState, TaskSummary};
    use cas_types::{Priority, TaskStatus, TaskType};

    let preferred_id = "cas-preferred";
    let unrelated_id = "cas-unrelated";

    let data = DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![
            TaskSummary {
                id: preferred_id.to_string(),
                title: "Preferred Epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/preferred".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
            TaskSummary {
                id: unrelated_id.to_string(),
                title: "Unrelated InProgress Epic".to_string(),
                status: TaskStatus::InProgress,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/unrelated".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    // Preferred epic should win even though another epic is explicitly InProgress.
    let state = super::detect_epic_state(&data, Some(preferred_id));
    match state {
        EpicState::Active { epic_id, .. } => {
            assert_eq!(
                epic_id, preferred_id,
                "preferred_epic_id should take priority over unrelated InProgress epics"
            );
        }
        other => panic!("Expected Active, got {other:?}"),
    }
}

// app-test #[test]
pub fn detect_epic_preferred_id_takes_priority_over_open_branch_subtask_heuristic() {
    let preferred_id = "cas-preferred";
    let heuristic_id = "cas-heuristic";

    let data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-ready",
            "Heuristic subtask",
            Some(heuristic_id),
            None,
        )],
        in_progress_tasks: vec![TaskSummary {
            status: TaskStatus::InProgress,
            epic_verification_owner: None,
            ..task_summary(
                "cas-ip",
                "Active heuristic subtask",
                Some(heuristic_id),
                None,
            )
        }],
        epic_tasks: vec![
            epic_summary(preferred_id, "Preferred Epic", TaskStatus::Open),
            epic_summary(heuristic_id, "Heuristic Epic", TaskStatus::Open),
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let state = super::detect_epic_state(&data, Some(preferred_id));
    match state {
        EpicState::Active { epic_id, .. } => assert_eq!(
            epic_id, preferred_id,
            "preferred_epic_id should beat the open-branch active-subtask heuristic"
        ),
        other => panic!("Expected Active, got {other:?}"),
    }
}

// app-test #[test]
pub fn persist_session_metadata_epic_id_roundtrips_existing_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut metadata = crate::factory::session::create_metadata(
        "test-session",
        12345,
        "supervisor",
        &["worker-1".to_string()],
        Some("cas-old"),
        Some("/tmp/project"),
        Some(4242),
    );
    metadata.team_name = Some("team-a".to_string());
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

    super::persist_session_metadata_epic_id_at(&path, "cas-new").unwrap();

    let updated: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(updated.epic_id, Some("cas-new".to_string()));
    assert_eq!(updated.name, "test-session");
    assert_eq!(updated.ws_port, Some(4242));
    assert_eq!(updated.team_name, Some("team-a".to_string()));
    assert_eq!(updated.project_dir, Some("/tmp/project".to_string()));
}

// app-test #[test]
pub fn preferred_epic_id_from_metadata_uses_pin_before_session_default() {
    let mut metadata = crate::factory::session::create_metadata(
        "test-session",
        12345,
        "supervisor",
        &[],
        Some("cas-session"),
        Some("/tmp/project"),
        None,
    );

    assert_eq!(
        super::preferred_epic_id_from_metadata(&metadata),
        Some("cas-session".to_string())
    );

    metadata.pinned_epic_id = Some("cas-pinned".to_string());
    assert_eq!(
        super::preferred_epic_id_from_metadata(&metadata),
        Some("cas-pinned".to_string())
    );
}

// app-test #[test]
pub fn preferred_epic_focus_from_metadata_tags_sources() {
    let mut metadata = crate::factory::session::create_metadata(
        "test-session",
        12345,
        "supervisor",
        &[],
        Some("cas-session"),
        Some("/tmp/project"),
        None,
    );

    let session_default = super::preferred_epic_focus_from_metadata(&metadata);
    assert_eq!(session_default.epic_id.as_deref(), Some("cas-session"));
    assert_eq!(
        session_default.source,
        Some(super::EpicFocusSource::SessionDefault)
    );

    metadata.pinned_epic_id = Some("cas-pinned".to_string());
    let pinned = super::preferred_epic_focus_from_metadata(&metadata);
    assert_eq!(pinned.epic_id.as_deref(), Some("cas-pinned"));
    assert_eq!(pinned.source, Some(super::EpicFocusSource::Pinned));

    metadata.pinned_epic_id = Some(" ".to_string());
    metadata.epic_id = Some("\t".to_string());
    assert_eq!(
        super::preferred_epic_focus_from_metadata(&metadata),
        super::SessionEpicFocus::default()
    );
}

// app-test #[test]
pub fn preferred_epic_id_from_session_metadata_named_filters_empty_missing_and_malformed() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);

    assert_eq!(
        super::preferred_epic_id_from_session_metadata_named("missing-session"),
        None,
        "missing metadata file should resolve no preferred epic"
    );

    let blank_path = crate::factory::session::metadata_path("blank-session");
    std::fs::create_dir_all(blank_path.parent().unwrap()).unwrap();
    let mut blank = crate::factory::session::create_metadata(
        "blank-session",
        12345,
        "supervisor",
        &[],
        Some("   "),
        Some("/tmp/project"),
        None,
    );
    blank.pinned_epic_id = Some("\t".to_string());
    std::fs::write(&blank_path, serde_json::to_string_pretty(&blank).unwrap()).unwrap();
    assert_eq!(
        super::preferred_epic_id_from_session_metadata_named("blank-session"),
        None,
        "empty or whitespace pin/default ids should be filtered"
    );

    let malformed_path = crate::factory::session::metadata_path("malformed-session");
    std::fs::create_dir_all(malformed_path.parent().unwrap()).unwrap();
    std::fs::write(&malformed_path, "{ not json").unwrap();
    assert_eq!(
        super::preferred_epic_id_from_session_metadata_named("malformed-session"),
        None,
        "malformed metadata should resolve no preferred epic"
    );
}

// app-test #[test]
pub fn explicit_focus_sources_render_unassigned_window_but_inference_zero_subtask_is_gated() {
    let focused_id = "cas-focused";
    let zero_id = "cas-zero";
    let data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-unassigned",
            "Unassigned open subtask",
            Some(focused_id),
            None,
        )],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![
            epic_summary(focused_id, "Focused Epic", TaskStatus::Open),
            epic_summary(zero_id, "Zero Subtask Epic", TaskStatus::InProgress),
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let pinned = super::resolve_epic_state_for_focus(
        &data,
        &super::SessionEpicFocus {
            epic_id: Some(focused_id.to_string()),
            source: Some(super::EpicFocusSource::Pinned),
        },
    );
    assert_eq!(pinned.epic_id(), Some(focused_id));

    let session_default = super::resolve_epic_state_for_focus(
        &data,
        &super::SessionEpicFocus {
            epic_id: Some(focused_id.to_string()),
            source: Some(super::EpicFocusSource::SessionDefault),
        },
    );
    assert_eq!(session_default.epic_id(), Some(focused_id));

    let zero_only = DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic_summary(
            zero_id,
            "Zero Subtask Epic",
            TaskStatus::InProgress,
        )],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    assert_eq!(
        super::resolve_epic_state_for_focus(&zero_only, &super::SessionEpicFocus::default())
            .epic_id(),
        None,
        "inference-derived zero-subtask focus should not reach renderers"
    );
}

// app-test #[test]
pub fn inferred_epic_displayability_requires_session_agent_subtask() {
    let epic_id = "cas-focused";
    let mut data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-foreign",
            "Foreign open subtask",
            Some(epic_id),
            Some("other-agent"),
        )],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic_summary(epic_id, "Focused Epic", TaskStatus::Open)],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::from([(
            "session-agent".to_string(),
            "worker-one".to_string(),
        )]),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    assert!(
        !super::inferred_epic_is_displayable(&data, epic_id),
        "foreign-assigned subtasks must not make an inferred epic displayable"
    );

    data.ready_tasks[0].assignee = Some("session-agent".to_string());
    assert!(
        super::inferred_epic_is_displayable(&data, epic_id),
        "session-id assignee should make the inferred epic displayable"
    );

    data.ready_tasks[0].assignee = Some("worker-one".to_string());
    assert!(
        super::inferred_epic_is_displayable(&data, epic_id),
        "session display-name assignee should make the inferred epic displayable"
    );
}

// app-test #[test]
pub fn epic_completed_clears_current_and_session_default_without_clearing_pin() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-complete-clear"),
    ]);
    let metadata_path = crate::factory::session::metadata_path("session-complete-clear");
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(
        "session-complete-clear",
        12345,
        "supervisor",
        &[],
        Some("cas-current"),
        Some("/tmp/project"),
        None,
    );
    metadata.pinned_epic_id = Some("cas-pin".to_string());
    std::fs::write(
        &metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();

    let mut app = super::FactoryApp::for_test();
    app.factory_session = Some("session-complete-clear".to_string());
    app.current_epic_id = Some("cas-current".to_string());
    app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
    app.epic_state = EpicState::Active {
        epic_id: "cas-current".to_string(),
        epic_title: "Current Epic".to_string(),
    };

    let changes = app.handle_epic_events(&[DirectorEvent::EpicCompleted {
        epic_id: "cas-current".to_string(),
    }]);
    assert_eq!(changes.len(), 1);
    assert_eq!(app.current_epic_id, None);
    assert_eq!(app.current_epic_source, None);

    let updated: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&metadata_path).unwrap()).unwrap();
    assert_eq!(updated.epic_id, None);
    assert_eq!(updated.pinned_epic_id, Some("cas-pin".to_string()));
    assert_eq!(
        super::preferred_epic_id_from_session_metadata_named("session-complete-clear"),
        Some("cas-pin".to_string()),
        "reload should not resurrect the completed session-default epic"
    );
}

// app-test #[test]
pub fn reset_epic_state_clears_current_and_session_default_without_clearing_pin() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-reset-clear"),
    ]);
    let metadata_path = crate::factory::session::metadata_path("session-reset-clear");
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(
        "session-reset-clear",
        12345,
        "supervisor",
        &[],
        Some("cas-current"),
        Some("/tmp/project"),
        None,
    );
    metadata.pinned_epic_id = Some("cas-pin".to_string());
    std::fs::write(
        &metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();

    let mut app = super::FactoryApp::for_test();
    app.factory_session = Some("session-reset-clear".to_string());
    app.current_epic_id = Some("cas-current".to_string());
    app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
    app.epic_state = EpicState::Active {
        epic_id: "cas-current".to_string(),
        epic_title: "Current Epic".to_string(),
    };

    app.reset_epic_state();

    assert_eq!(app.current_epic_id, None);
    assert_eq!(app.current_epic_source, None);
    assert!(matches!(app.epic_state, EpicState::Idle));

    let updated: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&metadata_path).unwrap()).unwrap();
    assert_eq!(updated.epic_id, None);
    assert_eq!(updated.pinned_epic_id, Some("cas-pin".to_string()));
}

// app-test #[test]
pub fn persist_session_metadata_pinned_epic_id_roundtrips_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let metadata = crate::factory::session::create_metadata(
        "test-session",
        12345,
        "supervisor",
        &["worker-1".to_string()],
        Some("cas-session"),
        Some("/tmp/project"),
        Some(4242),
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

    super::persist_session_metadata_pinned_epic_id_at(&path, Some("cas-pinned")).unwrap();
    let updated: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(updated.epic_id, Some("cas-session".to_string()));
    assert_eq!(updated.pinned_epic_id, Some("cas-pinned".to_string()));

    super::persist_session_metadata_pinned_epic_id_at(&path, None).unwrap();
    let cleared: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(cleared.epic_id, Some("cas-session".to_string()));
    assert_eq!(cleared.pinned_epic_id, None);
    assert_eq!(
        super::preferred_epic_id_from_metadata(&cleared),
        Some("cas-session".to_string())
    );
}

// app-test #[test]
pub fn locked_session_metadata_updates_preserve_concurrent_epic_and_pin_writes() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let metadata = crate::factory::session::create_metadata(
        "test-session",
        12345,
        "supervisor",
        &[],
        Some("cas-epic-initial"),
        Some("/tmp/project"),
        None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let epic_path = path.clone();
    let epic_barrier = barrier.clone();
    let epic_thread = thread::spawn(move || {
        epic_barrier.wait();
        for i in 0..100 {
            super::persist_session_metadata_epic_id_at(&epic_path, &format!("cas-epic-{i}"))
                .unwrap();
        }
    });

    let pin_path = path.clone();
    let pin_thread = thread::spawn(move || {
        barrier.wait();
        for i in 0..100 {
            super::persist_session_metadata_pinned_epic_id_at(
                &pin_path,
                Some(&format!("cas-pin-{i}")),
            )
            .unwrap();
        }
    });

    epic_thread.join().unwrap();
    pin_thread.join().unwrap();

    let updated: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(updated.epic_id, Some("cas-epic-99".to_string()));
    assert_eq!(updated.pinned_epic_id, Some("cas-pin-99".to_string()));
    assert!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
        "atomic write helper must not leave temp files behind"
    );
}

// app-test #[test]
pub fn session_metadata_collision_never_removes_unowned_tempfile() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("session.json");
    let occupied = dir.path().join(".session.json.cas-session.forced.tmp");
    std::fs::write(&occupied, "peer-owned").unwrap();

    let error = super::atomic_write_session_metadata_via_temp_path(&target, "mine", &occupied)
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        std::fs::read_to_string(&occupied).unwrap(),
        "peer-owned",
        "a writer that loses create_new must not delete the winner's tempfile"
    );
}

// app-test #[test]
pub fn session_metadata_atomic_write_supports_concurrent_writers() {
    use std::thread;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("session.json");
    let candidates: Vec<String> = (0..16).map(|index| format!("session-{index:03}")).collect();
    let handles: Vec<_> = candidates
        .iter()
        .map(|candidate| {
            let target = target.clone();
            let candidate = candidate.clone();
            thread::spawn(move || {
                for _ in 0..8 {
                    super::atomic_write_session_metadata(&target, &candidate).unwrap();
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }
    let contents = std::fs::read_to_string(&target).unwrap();
    assert!(
        candidates.contains(&contents),
        "unexpected contents: {contents:?}"
    );
    let stragglers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".cas-session.")
        })
        .collect();
    assert!(stragglers.is_empty(), "leftover tempfiles: {stragglers:?}");
}

// app-test #[test]
pub fn apply_session_metadata_focus_updates_current_id_and_epic_state() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-apply-pin"),
    ]);
    let metadata_path = crate::factory::session::metadata_path("session-apply-pin");
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(
        "session-apply-pin",
        12345,
        "supervisor",
        &[],
        Some("cas-session"),
        Some("/tmp/project"),
        None,
    );
    metadata.pinned_epic_id = Some("cas-pinned".to_string());
    std::fs::write(
        &metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();

    let mut app = super::FactoryApp::for_test();
    app.current_epic_id = Some("cas-session".to_string());
    app.current_epic_source = Some(super::EpicFocusSource::SessionDefault);
    app.epic_state = EpicState::Active {
        epic_id: "cas-session".to_string(),
        epic_title: "Session Epic".to_string(),
    };
    app.director_data = data_with_epics(vec![
        epic_summary("cas-session", "Session Epic", TaskStatus::Open),
        TaskSummary {
            branch: Some("epic/stacked-base".to_string()),
            ..epic_summary("cas-pinned", "Pinned Epic", TaskStatus::Open)
        },
    ]);

    app.apply_session_metadata_focus();

    assert_eq!(app.current_epic_id, Some("cas-pinned".to_string()));
    assert_eq!(
        app.current_epic_source,
        Some(super::EpicFocusSource::Pinned)
    );
    assert_eq!(
        app.epic_branch.as_deref(),
        Some("epic/stacked-base"),
        "focus_epic must update the spawn branch from task.branch"
    );
    match app.epic_state {
        EpicState::Active {
            ref epic_id,
            ref epic_title,
        } => {
            assert_eq!(epic_id, "cas-pinned");
            assert_eq!(epic_title, "Pinned Epic");
        }
        ref other => panic!("expected Active pinned epic, got {other:?}"),
    }
}

// app-test #[test]
pub fn apply_session_metadata_focus_short_circuits_when_metadata_matches_current() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-apply-same"),
    ]);
    let metadata_path = crate::factory::session::metadata_path("session-apply-same");
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(
        "session-apply-same",
        12345,
        "supervisor",
        &[],
        Some("cas-session"),
        Some("/tmp/project"),
        None,
    );
    metadata.pinned_epic_id = Some("cas-pinned".to_string());
    std::fs::write(
        &metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();

    let mut app = super::FactoryApp::for_test();
    app.current_epic_id = Some("cas-pinned".to_string());
    app.current_epic_source = Some(super::EpicFocusSource::Pinned);
    app.epic_state = EpicState::Active {
        epic_id: "cas-pinned".to_string(),
        epic_title: "Preserved Existing State".to_string(),
    };
    app.director_data = data_with_epics(vec![epic_summary(
        "cas-other",
        "Other InProgress Epic",
        TaskStatus::InProgress,
    )]);

    app.apply_session_metadata_focus();

    assert_eq!(app.current_epic_id, Some("cas-pinned".to_string()));
    match app.epic_state {
        EpicState::Active {
            ref epic_id,
            ref epic_title,
        } => {
            assert_eq!(epic_id, "cas-pinned");
            assert_eq!(epic_title, "Preserved Existing State");
        }
        ref other => panic!("expected preserved Active state, got {other:?}"),
    }
}

/// cas-6945 follow-up (raised in review): the event detector's
/// `EpicStarted` only fires on the epic's state *transition*
/// (Open→Open-with-branch or →InProgress). In the real supervisor
/// flow, the branch is auto-created at `task create` time — before any
/// worker has started a subtask — so `EpicStarted` fires and is
/// rejected for lack of a displayable subtask on that very first tick,
/// then never refires (proven by
/// `events::test_no_duplicate_epic_started_for_existing_open_with_branch`:
/// an unchanged Open-with-branch epic does not re-emit `EpicStarted`
/// even when the caller passes `current_epic_id: None`). Without a
/// periodic retry, AC1 ("worker starts a subtask -> epic becomes
/// visible, no supervisor action") would silently fail whenever epic
/// creation predates the first subtask start — the normal sequence.
/// This test drives `apply_session_metadata_focus` through exactly
/// that two-tick sequence and asserts the later tick still adopts.
// app-test #[test]
pub fn apply_session_metadata_focus_retries_inference_once_assignee_lands_on_a_later_tick() {
    let _guard = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
    let epic_id = "cas-late-assignee";
    let mut app = super::FactoryApp::for_test();

    // Tick 1: epic exists (Open, branch already set — as at creation
    // time), but no subtask has an assignee yet. Mirrors the detector
    // having already fired-and-been-rejected for this epic.
    app.director_data =
        data_with_epics(vec![epic_summary(epic_id, "Late Epic", TaskStatus::Open)]);
    app.apply_session_metadata_focus();
    assert_eq!(
        app.current_epic_id, None,
        "epic with no displayable subtask must stay unadopted"
    );

    // Tick 2 (later): a worker starts a subtask and gets an assignee
    // for free (cas-6945 lifecycle.rs fix). The epic's own Open/branch
    // state is unchanged since tick 1, so the event detector would NOT
    // refire `EpicStarted` for it — the periodic retry must still pick
    // it up.
    app.director_data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-late-assignee-1",
            "Subtask started by worker",
            Some(epic_id),
            Some("worker-one"),
        )],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic_summary(epic_id, "Late Epic", TaskStatus::Open)],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::from([("worker-one".to_string(), "worker-one".to_string())]),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    app.apply_session_metadata_focus();

    assert_eq!(app.current_epic_id.as_deref(), Some(epic_id));
    assert_eq!(
        app.current_epic_source,
        Some(super::EpicFocusSource::Inference)
    );
}

// app-test #[test]
pub fn detector_driven_adoption_without_metadata_keeps_inference_source() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-without-metadata"),
    ]);
    let epic_id = "cas-inferred";
    let mut app = super::FactoryApp::for_test();
    app.director_data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-session-task",
            "Session-owned task",
            Some(epic_id),
            Some("session-agent"),
        )],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic_summary(epic_id, "Inferred Epic", TaskStatus::Open)],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::from([(
            "session-agent".to_string(),
            "worker-one".to_string(),
        )]),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let changes = app.handle_epic_events(&[DirectorEvent::EpicStarted {
        epic_id: epic_id.to_string(),
        epic_title: "Inferred Epic".to_string(),
    }]);

    assert_eq!(changes.len(), 1);
    assert_eq!(app.current_epic_id.as_deref(), Some(epic_id));
    assert_eq!(
        app.current_epic_source,
        Some(super::EpicFocusSource::Inference),
        "detector adoption absent metadata must not be laundered into SessionDefault"
    );
}

// app-test #[test]
pub fn refresh_then_handle_same_foreign_epic_started_event_does_not_adopt_focus() {
    let _guard = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
    let epic_id = "cas-foreign";
    let mut app = super::FactoryApp::for_test();
    app.director_data = DirectorData {
        ready_tasks: vec![task_summary(
            "cas-foreign-task",
            "Foreign task",
            Some(epic_id),
            Some("other-agent"),
        )],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![epic_summary(epic_id, "Foreign Epic", TaskStatus::Open)],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::from([(
            "session-agent".to_string(),
            "worker-one".to_string(),
        )]),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let events = vec![DirectorEvent::EpicStarted {
        epic_id: epic_id.to_string(),
        epic_title: "Foreign Epic".to_string(),
    }];
    let changes = app.handle_epic_events(&events);

    assert!(changes.is_empty());
    assert_eq!(app.current_epic_id, None);
    assert_eq!(app.current_epic_source, None);
    assert!(matches!(app.epic_state, EpicState::Idle));
}

// app-test #[test]
pub fn session_metadata_without_pinned_epic_id_still_parses() {
    let old_json = r#"{
            "name": "test-session",
            "created_at": "2026-07-06T12:00:00Z",
            "daemon_pid": 12345,
            "socket_path": "/tmp/factory.sock",
            "supervisor": {
                "name": "supervisor",
                "pid": null,
                "worktree_path": null
            },
            "workers": [],
            "epic_id": "cas-session"
        }"#;

    let metadata: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(old_json).unwrap();
    assert_eq!(metadata.epic_id, Some("cas-session".to_string()));
    assert_eq!(metadata.pinned_epic_id, None);
}

/// Regression test for cas-4181: factory TUI epic hijack.
///
/// Two Open-with-branch epics exist:
///   - `epic-aaa` — lex-earlier, has both in-progress and ready subtasks.
///   - `epic-zzz` — lex-later, zero subtasks (the would-be hijacker).
///
/// Before this fix, the runtime `EpicStarted` detector used a
/// "greatest-lex-ID wins" tiebreak that disagreed with the init path's
/// subtask-count heuristic. That caused `epic-zzz` to hijack the factory
/// panel mid-session. After the fix both paths share
/// `pick_best_open_branch_epic` and the active `epic-aaa` wins init;
/// the strict-improvement gate then blocks `epic-zzz` from firing
/// `EpicStarted` at all while `epic-aaa` is already the tracked epic.
// app-test #[test]
pub fn runtime_detector_does_not_hijack_active_epic_with_stray_open_branch_epic() {
    use cas_factory::{EpicState, TaskSummary};
    use cas_types::{Priority, TaskStatus, TaskType};

    use super::{DirectorData, DirectorEvent, DirectorEventDetector};

    let active_id = "epic-aaa";
    let hijacker_id = "epic-zzz";

    let data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-ready".to_string(),
            title: "Ready subtask of active epic".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(active_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: vec![TaskSummary {
            id: "task-ip".to_string(),
            title: "In-progress subtask of active epic".to_string(),
            status: TaskStatus::InProgress,
            priority: Priority::MEDIUM,
            assignee: Some("worker-1".to_string()),
            task_type: TaskType::Task,
            epic: Some(active_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        epic_tasks: vec![
            TaskSummary {
                id: active_id.to_string(),
                title: "Active epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/active".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
            TaskSummary {
                id: hijacker_id.to_string(),
                title: "Stray zero-subtask epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/hijacker".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    // Init path: detect_epic_state must prefer the active (lex-earlier,
    // has subtasks) epic over the stray lex-later one.
    let state = super::detect_epic_state(&data, None);
    match &state {
        EpicState::Active { epic_id, .. } => {
            assert_eq!(
                epic_id, active_id,
                "detect_epic_state must prefer the epic with active subtasks \
                     regardless of lex-ID order (cas-4181 init path)"
            );
        }
        other => panic!("Expected Active, got {other:?}"),
    }

    // Runtime path: event detector sees both epics as new Open-with-branch.
    // With current_epic_id pointing at the active epic, the strict-improvement
    // gate must suppress any EpicStarted for the stray hijacker.
    let mut detector =
        DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
    detector.initialize(&DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    });

    let events = detector.detect_changes(&data, state.epic_id());

    let hijack_started = events.iter().any(|e| {
        matches!(
            e,
            DirectorEvent::EpicStarted { epic_id, .. } if epic_id == hijacker_id
        )
    });
    assert!(
        !hijack_started,
        "EpicStarted must NOT fire for the zero-subtask hijacker epic \
             while an active epic is already tracked (cas-4181 runtime path)"
    );

    // And the active epic itself should also not re-fire — it's already tracked.
    let active_refired = events.iter().any(|e| {
        matches!(
            e,
            DirectorEvent::EpicStarted { epic_id, .. } if epic_id == active_id
        )
    });
    assert!(
        !active_refired,
        "EpicStarted must not refire for the already-tracked active epic"
    );
}

/// If the currently-tracked epic is no longer present in `epic_tasks`
/// (closed, deleted, or cross-project filter drift) the strict-improvement
/// gate must treat the slot as vacant so a legitimate new Open-with-branch
/// epic can take over. Regression guard for the cas-4181 adversarial
/// "ghost current_epic_id freezes TUI" concern.
// app-test #[test]
pub fn runtime_detector_recovers_when_tracked_epic_disappears() {
    use cas_factory::TaskSummary;
    use cas_types::{Priority, TaskStatus, TaskType};

    use super::{DirectorData, DirectorEvent, DirectorEventDetector};

    let new_id = "epic-new";

    let data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-ready".to_string(),
            title: "Ready subtask of new epic".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(new_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![TaskSummary {
            id: new_id.to_string(),
            title: "New epic".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Epic,
            epic: None,
            branch: Some("epic/new".to_string()),
            updated_at: None,
            epic_verification_owner: None,
        }],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let mut detector =
        DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
    detector.initialize(&DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    });

    // current_epic_id points at a ghost epic not in data.epic_tasks.
    let events = detector.detect_changes(&data, Some("epic-ghost"));

    let started_for_new = events.iter().any(|e| {
        matches!(
            e,
            DirectorEvent::EpicStarted { epic_id, .. } if epic_id == new_id
        )
    });
    assert!(
        started_for_new,
        "EpicStarted must fire for the legitimate new epic when the \
             tracked current_epic_id refers to a ghost not in epic_tasks"
    );
}

/// Sibling sanity test: when no epic is currently tracked (init-time
/// detect_changes), the runtime detector must pick the *same* best
/// Open-with-branch epic as `detect_epic_state` — not the lex-greatest.
// app-test #[test]
pub fn runtime_detector_picks_same_epic_as_init_when_no_current_epic() {
    use cas_factory::TaskSummary;
    use cas_types::{Priority, TaskStatus, TaskType};

    use super::{DirectorData, DirectorEvent, DirectorEventDetector};

    let active_id = "epic-aaa";
    let hijacker_id = "epic-zzz";

    let data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-ready".to_string(),
            title: "Ready subtask".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(active_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![
            TaskSummary {
                id: active_id.to_string(),
                title: "Active epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/active".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
            TaskSummary {
                id: hijacker_id.to_string(),
                title: "Stray epic".to_string(),
                status: TaskStatus::Open,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type: TaskType::Epic,
                epic: None,
                branch: Some("epic/hijacker".to_string()),
                updated_at: None,
                epic_verification_owner: None,
            },
        ],
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let mut detector =
        DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
    detector.initialize(&DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    });

    let events = detector.detect_changes(&data, None);

    let started_for: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            DirectorEvent::EpicStarted { epic_id, .. } => Some(epic_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        started_for,
        vec![active_id],
        "with no current epic, EpicStarted must fire for the subtask-winning \
             epic, not the lex-greatest one (cas-4181)"
    );
}
