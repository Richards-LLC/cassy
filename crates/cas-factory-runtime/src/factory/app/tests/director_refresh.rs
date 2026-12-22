use crate::factory::daemon::runtime::queue_and_events::commander_tests::answer_ask;

fn data_with_changes(git_loaded: bool, changes: Vec<SourceChangesInfo>) -> DirectorData {
    DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes,
        git_loaded,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

fn data_with_epics(epics: Vec<TaskSummary>) -> DirectorData {
    DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: Vec::new(),
        epic_tasks: epics,
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

/// cas-728b simplify pass: hoisted from two byte-identical local copies
/// (one per cas_dbbe test) so this fixture builder isn't pasted a third
/// time by whichever test needs it next.
fn task(id: &str, epic: &str, assignee: &str) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: format!("Subtask {id}"),
        status: TaskStatus::InProgress,
        priority: Priority::MEDIUM,
        assignee: Some(assignee.to_string()),
        task_type: TaskType::Task,
        epic: Some(epic.to_string()),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

/// Epic-kind `TaskSummary` fixture, branch-focused (see `epic_summary`
/// above for the title/status-focused variant used elsewhere).
fn epic(id: &str, branch: Option<&str>) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: format!("Epic {id}"),
        status: TaskStatus::InProgress,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: branch.map(str::to_string),
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn epic_summary(id: &str, title: &str, status: TaskStatus) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status,
        priority: Priority::MEDIUM,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some(format!("epic/{id}")),
        updated_at: None,
        epic_verification_owner: None,
    }
}

/// cas-a91b review finding: `director.rs::load_with_stores` pushes EVERY
/// epic into `epic_tasks` regardless of status, including `Closed` —
/// unlike `ready_tasks`/`in_progress_tasks`, which the bucketing switch
/// already excludes Closed from. `non_closed_task_ids` must filter
/// `epic_tasks` itself rather than trusting it's already non-closed, or
/// a task blocked by an already-closed epic stays gated forever (over-
/// excluding a task `TaskStore::list_ready()` would correctly show ready).
// app-test #[test]
pub fn test_a91b_non_closed_task_ids_excludes_closed_epics() {
    let data = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![
            epic_summary("epic-open", "Open Epic", TaskStatus::Open),
            epic_summary("epic-closed", "Closed Epic", TaskStatus::Closed),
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

    let ids = non_closed_task_ids(&data);
    assert!(
        ids.contains("epic-open"),
        "an Open epic must count as non-closed"
    );
    assert!(
        !ids.contains("epic-closed"),
        "a Closed epic must NOT count as non-closed — its blockees should be treated \
             as ready, matching TaskStore::list_ready()'s blocker.status != 'closed' check"
    );
}

fn task_summary(
    id: &str,
    title: &str,
    epic: Option<&str>,
    assignee: Option<&str>,
) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: assignee.map(str::to_string),
        task_type: TaskType::Task,
        epic: epic.map(str::to_string),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

// ── task_belongs_to_current_session (cas-889d / cas-9eae) ────────────────
//
// Locks in the invariant that ultimately gates the director's "has
// closed task" broadcast: an in-progress task must never be dropped
// from the director's visible set (and thus mistaken for a completion)
// just because its `assignee` uses a different representation
// (session ID vs display name) than the one being checked.
pub mod task_belongs_to_current_session_tests {
    use std::collections::HashSet;

    use cas_factory::TaskSummary;
    use cas_types::{Priority, TaskStatus, TaskType};

    use super::super::task_belongs_to_current_session;

    fn task(epic: Option<&str>, assignee: Option<&str>) -> TaskSummary {
        TaskSummary {
            id: "cas-test1".to_string(),
            title: "Test task".to_string(),
            status: TaskStatus::InProgress,
            priority: Priority::MEDIUM,
            assignee: assignee.map(str::to_string),
            task_type: TaskType::Bug,
            epic: epic.map(str::to_string),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The bug-report scenario: task is correctly tagged to the active
    /// epic, but its assignee is a session ID that happens not to be in
    /// EITHER lookup set (e.g. a worker that just crashed/reconnected).
    /// Epic membership alone must be sufficient — assignee format must
    /// never exclude an epic-tagged in-progress task.
    // app-test #[test]
    pub fn epic_tagged_task_is_visible_regardless_of_assignee_shape() {
        let t = task(Some("cas-ff98"), Some("sess-id-abc123"));
        assert!(task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&[]),
            &set(&[]),
        ));
    }

    /// cas-889d: task has no epic link yet (read race) and its assignee
    /// is a session ID — must be visible via `allowed_session_ids`, not
    /// just `allowed_names`. Before cas-889d this was dropped, which is
    /// the root cause of the false "has closed task" broadcast in
    /// cas-9eae: the task disappeared from the director's tracked set
    /// while still genuinely `InProgress`.
    // app-test #[test]
    pub fn epic_less_task_visible_via_session_id_assignee() {
        let t = task(None, Some("sess-id-abc123"));
        assert!(task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&["swift-fox"]),      // display names only
            &set(&["sess-id-abc123"]), // session IDs (the fix)
        ));
    }

    /// Same read-race case, but assignee is display-name keyed (legacy
    /// manual assignment path) — must still be visible via
    /// `allowed_names`.
    // app-test #[test]
    pub fn epic_less_task_visible_via_display_name_assignee() {
        let t = task(None, Some("swift-fox"));
        assert!(task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&["swift-fox"]),
            &set(&["sess-id-abc123"]),
        ));
    }

    /// Negative control: no epic link and an assignee absent from both
    /// lookup sets (cross-project leakage / a worker from a different
    /// session) must stay excluded.
    // app-test #[test]
    pub fn epic_less_task_with_unknown_assignee_is_excluded() {
        let t = task(None, Some("sess-id-other-session"));
        assert!(!task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&["swift-fox"]),
            &set(&["sess-id-abc123"]),
        ));
    }

    /// Negative control: task belongs to a DIFFERENT epic than the one
    /// currently tracked — must stay excluded even if the assignee is a
    /// current-session worker (prevents cross-epic task leakage).
    // app-test #[test]
    pub fn task_tagged_to_a_different_epic_is_excluded() {
        let t = task(Some("cas-other-epic"), Some("sess-id-abc123"));
        assert!(!task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&["swift-fox"]),
            &set(&["sess-id-abc123"]),
        ));
    }

    /// Negative control: no epic link and no assignee at all — nothing
    /// to match against, must stay excluded.
    // app-test #[test]
    pub fn epic_less_unassigned_task_is_excluded() {
        let t = task(None, None);
        assert!(!task_belongs_to_current_session(
            &t,
            "cas-ff98",
            &set(&["swift-fox"]),
            &set(&["sess-id-abc123"]),
        ));
    }
}

// app-test #[test]
pub fn epic_state_update_before_filter_retains_new_epic_tasks() {
    use cas_factory::{EpicState, TaskSummary};
    use cas_types::{Priority, TaskStatus, TaskType};

    use super::{DirectorEvent, DirectorEventDetector};

    let old_epic_id = "epic-old";
    let new_epic_id = "epic-new";
    let new_epic_title = "New Feature Epic";

    // Simulate director_data with a new Open-with-branch epic and its subtasks
    let mut data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "task-1".to_string(),
            title: "Subtask of new epic".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(new_epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: vec![TaskSummary {
            id: "task-2".to_string(),
            title: "In-progress subtask".to_string(),
            status: TaskStatus::InProgress,
            priority: Priority::MEDIUM,
            assignee: Some("worker-1".to_string()),
            task_type: TaskType::Task,
            epic: Some(new_epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        epic_tasks: vec![TaskSummary {
            id: new_epic_id.to_string(),
            title: new_epic_title.to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Epic,
            epic: None,
            branch: Some("epic/new-feature".to_string()),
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

    // Start with stale epic_state pointing to old epic
    let mut epic_state = EpicState::Active {
        epic_id: old_epic_id.to_string(),
        epic_title: "Old Epic".to_string(),
    };

    // Event detector sees the new epic and fires EpicStarted
    let mut detector =
        DirectorEventDetector::new(vec!["worker-1".to_string()], "supervisor".to_string());
    // Initialize with empty state so detector sees the new epic as new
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

    // Verify EpicStarted was fired
    let epic_started = events.iter().any(
        |e| matches!(e, DirectorEvent::EpicStarted { epic_id, .. } if epic_id == new_epic_id),
    );
    assert!(epic_started, "EpicStarted event should fire for new epic");

    // THE FIX: Update epic_state from events BEFORE filtering
    for event in &events {
        if let DirectorEvent::EpicStarted {
            epic_id,
            epic_title,
        } = event
        {
            epic_state = EpicState::Active {
                epic_id: epic_id.clone(),
                epic_title: epic_title.clone(),
            };
        }
    }

    // Filter tasks to active epic (simulating filter_director_agents_to_current_session)
    if let Some(eid) = epic_state.epic_id() {
        let eid = eid.to_string();
        data.ready_tasks.retain(|t| t.epic.as_deref() == Some(&eid));
        data.in_progress_tasks
            .retain(|t| t.epic.as_deref() == Some(&eid));
        data.epic_tasks.retain(|t| t.id == eid);
    }

    // Tasks should be retained because epic_state now points to new epic
    assert_eq!(
        data.ready_tasks.len(),
        1,
        "ready_tasks should not be empty after filter"
    );
    assert_eq!(
        data.in_progress_tasks.len(),
        1,
        "in_progress_tasks should not be empty after filter"
    );
    assert_eq!(
        data.epic_tasks.len(),
        1,
        "epic_tasks should have the new epic"
    );
}

/// cas-dbbe: pins the exact mechanism behind the director's false "has
/// closed task X" broadcast, observed live when two epics are worked
/// concurrently in the same factory session (repro task IDs cas-fc44 /
/// cas-9dc0 on epic cas-6d83, cas-7baa / cas-c0f9 / cas-972c on epic
/// cas-604d — both epics active in the same session, different workers).
///
/// `filter_director_agents_to_current_session` mutates `director_data`
/// in place, epic-scoping it to whatever epic the director currently
/// tracks. On a tick where nothing changed in the DB (`db_changed =
/// false`) but the git-refresh interval elapsed, `director_data` is NOT
/// reloaded — it stays as that filtered leftover. Feeding THAT into
/// `detect_changes` makes every task belonging to the OTHER
/// (untracked) epic look like it vanished, firing a fabricated
/// `TaskCompleted` even though the task never closed.
///
/// First half proves the bug: feeding the detector the filtered
/// snapshot on the second tick fires a false completion for the
/// other-epic task. Second half proves the fix: feeding it the
/// preserved unfiltered snapshot (what `FactoryApp.unfiltered_director_data`
/// now holds) does not.
// app-test #[test]
pub fn cas_dbbe_stale_filtered_snapshot_falsely_completes_other_epic_task() {
    use super::{DirectorEvent, DirectorEventDetector};

    let tracked_epic = "epic-604d";
    let other_epic = "epic-6d83";

    // Full, unfiltered snapshot: both epics' in-progress tasks visible —
    // this is what a fresh `DirectorData::load_with_stores` returns, and
    // what `FactoryApp.unfiltered_director_data` is meant to always hold.
    let full_data = DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: vec![
            task("cas-972c", tracked_epic, "jolly-koala-50"),
            task("cas-9dc0", other_epic, "strong-jaguar-64"),
        ],
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: true,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    // Simulate `filter_director_agents_to_current_session` scoping the
    // display copy to `tracked_epic` only — exactly what happens to
    // `FactoryApp.director_data` at the end of a `db_changed` tick.
    let mut filtered_data = full_data.clone();
    filtered_data
        .in_progress_tasks
        .retain(|t| t.epic.as_deref() == Some(tracked_epic));
    assert_eq!(
        filtered_data.in_progress_tasks.len(),
        1,
        "sanity: filter should drop the other-epic task"
    );

    // --- Proves the bug: feeding the STALE FILTERED snapshot on the
    // next tick (simulating db_changed=false, git_due=true leaving
    // director_data un-reloaded) fires a false TaskCompleted for the
    // other-epic task, which never actually closed.
    let mut buggy_detector = DirectorEventDetector::new(
        vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()],
        "supervisor".to_string(),
    );
    buggy_detector.initialize(&full_data);
    let buggy_events = buggy_detector.detect_changes(&filtered_data, Some(tracked_epic));
    assert!(
        buggy_events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "cas-9dc0"
        )),
        "bug reproduction failed: expected a fabricated TaskCompleted for the \
             other-epic task when fed the stale-filtered snapshot; got {buggy_events:?}"
    );

    // --- Proves the fix: feeding the PRESERVED UNFILTERED snapshot on
    // the next tick (what `unfiltered_director_data` now guarantees)
    // must not report the other-epic task as completed — it's still
    // genuinely InProgress.
    let mut fixed_detector = DirectorEventDetector::new(
        vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()],
        "supervisor".to_string(),
    );
    fixed_detector.initialize(&full_data);
    let fixed_events = fixed_detector.detect_changes(&full_data, Some(tracked_epic));
    assert!(
        !fixed_events.iter().any(|e| matches!(
            e,
            DirectorEvent::TaskCompleted { task_id, .. } if task_id == "cas-9dc0"
        )),
        "false completion survived the fix: other-epic task cas-9dc0 must not be \
             reported completed while still InProgress; got {fixed_events:?}"
    );
}

/// cas-dbbe: `filter_director_agents_to_current_session()` must mutate
/// only `director_data` (the TUI display copy) and must never touch
/// `unfiltered_director_data` — the canonical snapshot that change
/// detection and the `TaskCompleted` safety net rely on to see tasks
/// belonging to a second epic worked concurrently in the same session.
// app-test #[test]
pub fn cas_dbbe_filter_leaves_unfiltered_snapshot_untouched() {
    use cas_factory::EpicState;

    let tracked_epic = "epic-604d";
    let other_epic = "epic-6d83";

    let data = DirectorData {
        ready_tasks: Vec::new(),
        in_progress_tasks: vec![
            task("cas-972c", tracked_epic, "jolly-koala-50"),
            task("cas-9dc0", other_epic, "strong-jaguar-64"),
        ],
        epic_tasks: Vec::new(),
        agents: Vec::new(),
        activity: Vec::new(),
        agent_id_to_name: HashMap::new(),
        changes: Vec::new(),
        git_loaded: true,
        reminders: Vec::new(),
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let mut app = super::FactoryApp::for_test();
    app.worker_names = vec!["jolly-koala-50".to_string(), "strong-jaguar-64".to_string()];
    app.epic_state = EpicState::Active {
        epic_id: tracked_epic.to_string(),
        epic_title: "Isolate concurrent factory sessions".to_string(),
    };
    app.director_data = data.clone();
    app.unfiltered_director_data = data;

    app.filter_director_agents_to_current_session();

    assert_eq!(
        app.director_data.in_progress_tasks.len(),
        1,
        "director_data (display copy) should be scoped to the tracked epic"
    );
    assert_eq!(
        app.unfiltered_director_data.in_progress_tasks.len(),
        2,
        "unfiltered_director_data must retain the other epic's in-progress task \
             untouched by the display filter"
    );
    assert!(
        app.unfiltered_director_data
            .in_progress_tasks
            .iter()
            .any(|t| t.id == "cas-9dc0"),
        "other-epic task must still be present in the unfiltered snapshot"
    );
}

/// cas-eb7f (review finding, cas-ebc1 final): `branch_visible_epics_for_ahead_behind`
/// had zero direct or indirect test coverage. Covers: current epic
/// included even with no referencing task; epics referenced only via
/// ready/in-progress tasks are also included; an epic with no branch is
/// silently dropped; an epic_tasks entry not referenced by anything
/// (current epic, ready, or in-progress) is excluded.
// app-test #[test]
pub fn branch_visible_epics_for_ahead_behind_selects_current_and_referenced_epics_with_branches() {
    use cas_factory::TaskSummary;
    use cas_types::{Priority, TaskStatus, TaskType};

    fn subtask(id: &str, epic_id: &str, status: TaskStatus) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            title: format!("Subtask {id}"),
            status,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some(epic_id.to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }
    }

    let mut app = super::FactoryApp::for_test();
    app.current_epic_id = Some("epic-current".to_string());
    app.director_data = DirectorData {
        ready_tasks: vec![subtask("cas-1", "epic-ready-ref", TaskStatus::Open)],
        in_progress_tasks: vec![subtask(
            "cas-2",
            "epic-inprogress-ref",
            TaskStatus::InProgress,
        )],
        epic_tasks: vec![
            // Current epic: included even though no task references it.
            epic("epic-current", Some("epic/current")),
            // Referenced only via a ready task's `epic` field.
            epic("epic-ready-ref", Some("epic/ready-ref")),
            // Referenced only via an in-progress task's `epic` field.
            epic("epic-inprogress-ref", Some("epic/inprogress-ref")),
            // Referenced (by current_epic_id would not apply) but has NO
            // branch — must be silently dropped, not (id, "").
            epic("epic-no-branch", None),
            // Not referenced by current_epic_id, ready, or in_progress —
            // must be excluded entirely.
            epic("epic-unrelated", Some("epic/unrelated")),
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
    // "epic-no-branch" has no task referencing it either, so it must be
    // reachable only via the current_epic_id path to prove the
    // no-branch filter specifically (not just absence from the set).
    app.director_data
        .ready_tasks
        .push(subtask("cas-3", "epic-no-branch", TaskStatus::Open));

    let mut visible = app.branch_visible_epics_for_ahead_behind();
    visible.sort();

    let mut expected = vec![
        ("epic-current".to_string(), "epic/current".to_string()),
        ("epic-ready-ref".to_string(), "epic/ready-ref".to_string()),
        (
            "epic-inprogress-ref".to_string(),
            "epic/inprogress-ref".to_string(),
        ),
    ];
    expected.sort();

    assert_eq!(
        visible, expected,
        "must include current epic + ready/in-progress-referenced epics with a \
             branch, and must exclude branch-less and unrelated epics"
    );
}

/// Duplicate references (current_epic_id also referenced by a ready
/// task's `epic` field) must not produce a duplicate entry — the
/// underlying HashSet dedupes before the epic_tasks filter runs.
// app-test #[test]
pub fn branch_visible_epics_for_ahead_behind_dedupes_current_epic_referenced_by_a_task() {
    use cas_factory::TaskSummary;
    use cas_types::{Priority, TaskStatus, TaskType};

    let mut app = super::FactoryApp::for_test();
    app.current_epic_id = Some("epic-shared".to_string());
    app.director_data = DirectorData {
        ready_tasks: vec![TaskSummary {
            id: "cas-1".to_string(),
            title: "Subtask".to_string(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            assignee: None,
            task_type: TaskType::Task,
            epic: Some("epic-shared".to_string()),
            branch: None,
            updated_at: None,
            epic_verification_owner: None,
        }],
        in_progress_tasks: Vec::new(),
        epic_tasks: vec![TaskSummary {
            id: "epic-shared".to_string(),
            title: "Shared epic".to_string(),
            status: TaskStatus::InProgress,
            priority: Priority::HIGH,
            assignee: None,
            task_type: TaskType::Epic,
            epic: None,
            branch: Some("epic/shared".to_string()),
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

    let visible = app.branch_visible_epics_for_ahead_behind();

    assert_eq!(
        visible,
        vec![("epic-shared".to_string(), "epic/shared".to_string())],
        "current epic referenced by both current_epic_id and a task's epic \
             field must yield exactly one entry, not a duplicate"
    );
}

/// cas-eb7f (review finding, cas-ebc1 final): `set_factory_session`'s
/// rfc3339 `created_at` parsing had no test for the missing-file,
/// malformed-JSON, or non-RFC3339 cases — all of which currently
/// silently degrade to `None` via `.ok()`. Also proves the happy path
/// actually populates `session_created_at`, so a future format drift
/// between the metadata writer and this parser has a failing test.
///
/// Builds `SessionMetadata` via the real struct + `serde_json::to_string`
/// (not a hand-written JSON literal) so this test can't drift from the
/// struct's actual required-field shape as fields are added.
///
/// Uses the canonical `TestEnvGuard` to override `HOME`, so parallel tests
/// cannot interleave process-global environment writes.
// app-test #[test]
pub fn set_factory_session_handles_missing_malformed_and_valid_created_at() {
    use crate::factory::protocol::{AgentInfo, SessionMetadata};

    fn sample_metadata(name: &str, created_at: &str) -> SessionMetadata {
        SessionMetadata {
            worker_host: None,
            name: name.to_string(),
            created_at: created_at.to_string(),
            daemon_pid: 1,
            daemon_build_hash: None,
            supervisor_launch: None,
            daemon_pid_starttime: None,
            socket_path: "socket".to_string(),
            ws_port: None,
            log_dir: None,
            daemon_log_path: None,
            daemon_trace_log_path: None,
            server_log_path: None,
            server_trace_log_path: None,
            tui_log_path: None,
            panic_log_path: None,
            supervisor: AgentInfo {
                name: "supervisor".to_string(),
                pid: None,
                worktree_path: None,
            },
            workers: Vec::new(),
            epic_id: None,
            pinned_epic_id: None,
            delivery_mode: cas_types::DeliveryMode::PushBranch,
            held_workers: Vec::new(),
            last_supervisor_mcp_call_at: None,
            supervisor_stall: Default::default(),
            project_dir: None,
            cas_root: None,
            team_name: None,
        }
    }

    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);
    let sessions_dir = home.path().join(".cas").join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    let mut app = super::FactoryApp::for_test();

    // Missing metadata file entirely.
    app.set_factory_session("no-such-session".to_string());
    assert_eq!(
        app.session_created_at, None,
        "missing metadata file must degrade to None, not panic"
    );

    // Malformed JSON.
    std::fs::write(sessions_dir.join("bad-json.json"), "{not valid json").unwrap();
    app.set_factory_session("bad-json".to_string());
    assert_eq!(
        app.session_created_at, None,
        "malformed JSON must degrade to None, not panic"
    );

    // Valid JSON (real struct shape), but created_at is not RFC3339.
    let bad_date = sample_metadata("bad-date", "not-a-date");
    std::fs::write(
        sessions_dir.join("bad-date.json"),
        serde_json::to_string(&bad_date).unwrap(),
    )
    .unwrap();
    app.set_factory_session("bad-date".to_string());
    assert_eq!(
        app.session_created_at, None,
        "non-RFC3339 created_at must degrade to None, not panic"
    );

    // Valid JSON with a valid RFC3339 created_at — the happy path.
    let good = sample_metadata("good", "2026-01-01T12:30:00Z");
    std::fs::write(
        sessions_dir.join("good.json"),
        serde_json::to_string(&good).unwrap(),
    )
    .unwrap();
    app.set_factory_session("good".to_string());
    assert_eq!(
        app.session_created_at,
        Some(
            chrono::DateTime::parse_from_rfc3339("2026-01-01T12:30:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
        ),
        "valid RFC3339 created_at must populate session_created_at"
    );
}

/// cas-60dd: exercise the production bridge between the supervisor's
/// persisted control state and the detector's live hold gate. Direct
/// detector tests alone cannot prove the MCP-written state is consumed.
// app-test #[test]
pub fn session_worker_holds_reconcile_into_detector_and_clear_on_removal() {
    let home = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[("HOME", home.path().to_str().unwrap())]);
    let session = "worker-hold-reconcile";
    let worker = "lively-crow";
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        session,
        1,
        "supervisor",
        &[worker.to_string()],
        None,
        None,
        None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();
    // cas-c5ab: the held worker's reminder is suspended; removal re-arms it.
    // cas-5f4b: its agent record is already gone; the director snapshot
    // still names it.
    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
    let after = chrono::Utc::now() + chrono::Duration::hours(1);
    let time = cas_store::ReminderTriggerType::Time;
    reminders.create("worker-id", None, "red run done", time, Some(after), None, None, 3600, Some(session)).unwrap();
    assert_eq!(reminders.suspend_pending_for_target("worker-id").unwrap(), 1);

    let mut app = super::FactoryApp::for_test_at(cas_dir);
    app.worker_names = vec![worker.to_string()];
    app.unfiltered_director_data.agent_id_to_name.insert("worker-id".into(), worker.into());
    app.event_detector.add_worker(worker.to_string());
    app.set_factory_session(session.to_string());
    assert!(
        app.event_detector.is_worker_held(worker),
        "set_factory_session must rehydrate a hold before the first refresh tick"
    );

    super::persist_session_metadata_worker_hold_at(&path, worker, false).unwrap();
    app.apply_session_metadata_worker_holds();
    assert!(
        !app.event_detector.is_worker_held(worker),
        "release state must reconcile into the live gate"
    );

    super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();
    app.apply_session_metadata_worker_holds();
    app.remove_worker_from_event_detector_with_known_ids(
        worker,
        &["worker-id".to_string()],
    );
    assert!(!app.event_detector.is_worker_held(worker));
    let metadata: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        metadata.held_workers.is_empty(),
        "worker removal must clear durable state so a reused name cannot inherit it"
    );
    assert!(reminders.list_pending_for_target("worker-id").unwrap().is_empty());
    assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);
}

/// A normal worker shutdown deletes the agent row before its final
/// director refresh and reminder cleanup. The pre-shutdown ID must survive
/// that order so its held reminder is cancelled.
// app-test #[test]
pub fn normal_worker_shutdown_cancels_held_reminder_after_agent_deletion() {
    use crate::store::{ReminderStore, ReminderTriggerType};
    use crate::types::{Agent, AgentRole};

    let home = tempfile::tempdir().unwrap();
    let session = "worker-shutdown-hold";
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", session),
    ]);
    let worker = "lively-crow";
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        session,
        1,
        "supervisor",
        &[worker.to_string()],
        None,
        None,
        None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut agent = Agent::new("worker-id".into(), worker.into());
    agent.role = AgentRole::Worker;
    agent.factory_session = Some(session.into());
    agents.register(&agent).unwrap();

    let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
    let after = chrono::Utc::now() + chrono::Duration::hours(1);
    reminders
        .create(
            "worker-id",
            None,
            "red run done",
            ReminderTriggerType::Time,
            Some(after),
            None,
            None,
            3600,
            Some(session),
        )
        .unwrap();
    assert_eq!(
        reminders.suspend_pending_for_target("worker-id").unwrap(),
        1
    );

    let mut app = super::FactoryApp::for_test_at(cas_dir);
    app.worker_names = vec![worker.to_string()];
    app.event_detector.add_worker(worker.to_string());
    app.set_factory_session(session.to_string());
    assert!(
        app.event_detector.is_worker_held(worker),
        "set_factory_session must rehydrate a hold before the first refresh tick"
    );

    app.refresh_data().unwrap();
    assert!(
        app.unfiltered_director_data
            .agent_id_to_name
            .contains_key("worker-id")
    );
    let captured_ids = vec![agent.id.clone()];
    agents.graceful_shutdown(&agent.id).unwrap();
    agents.unregister(&agent.id).unwrap();
    assert!(
        agents.get(&agent.id).is_err(),
        "SessionEnd removes the agent row"
    );

    // Match shutdown_worker_inner: the row is gone before its refresh and
    // the cleanup that clears the hold and cancels reminders.
    app.last_db_fingerprint = None;
    app.refresh_data().unwrap();
    assert!(
        !app.unfiltered_director_data
            .agent_id_to_name
            .contains_key("worker-id")
    );
    app.remove_worker_from_event_detector_with_known_ids(worker, &captured_ids);
    assert!(!app.event_detector.is_worker_held(worker));
    let metadata: crate::factory::protocol::SessionMetadata =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        metadata.held_workers.is_empty(),
        "worker removal must clear durable state so a reused name cannot inherit it"
    );
    assert_eq!(
        reminders
            .list_pending_for_target("worker-id")
            .unwrap()
            .len(),
        0
    );
    assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);

    // Keep the captured ID live in the test so it documents the value the
    // production shutdown path must pass after the snapshot loses the row.
    assert_eq!(captured_ids, ["worker-id"]);
}

/// Same-name cache entries from another factory session must not release
/// that session's held reminders.
// app-test #[test]
pub fn worker_removal_does_not_cancel_same_named_foreign_session_reminder() {
    use crate::store::{ReminderStore, ReminderTriggerType};
    use crate::types::{Agent, AgentRole};

    let home = tempfile::tempdir().unwrap();
    let session = "current-reminder-session";
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "other-reminder-session"),
    ]);
    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let worker = "lively-crow";
    for (id, factory_session) in [
        ("current-worker-id", session),
        ("foreign-worker-id", "other-reminder-session"),
    ] {
        let mut agent = Agent::new(id.into(), worker.into());
        agent.role = AgentRole::Worker;
        agent.factory_session = Some(factory_session.into());
        agents.register(&agent).unwrap();
    }

    let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
    let after = chrono::Utc::now() + chrono::Duration::hours(1);
    for id in ["current-worker-id", "foreign-worker-id"] {
        reminders
            .create(
                id,
                None,
                "red run done",
                ReminderTriggerType::Time,
                Some(after),
                None,
                None,
                3600,
                Some(session),
            )
            .unwrap();
        assert_eq!(reminders.suspend_pending_for_target(id).unwrap(), 1);
    }

    let mut app = super::FactoryApp::for_test_at(cas_dir);
    app.worker_names = vec![worker.to_string()];
    app.set_factory_session(session.to_string());
    // Load a stale director snapshot scoped to a different session. The
    // same-name foreign row must not be treated as this app's worker.
    app.refresh_data().unwrap();
    assert!(app.unfiltered_director_data.agent_id_to_name.contains_key("foreign-worker-id"));
    assert!(!app.unfiltered_director_data.agent_id_to_name.contains_key("current-worker-id"));

    app.remove_worker_from_event_detector(worker);

    assert_eq!(
        reminders
            .list_pending_for_target("current-worker-id")
            .unwrap()
            .len(),
        0
    );
    assert!(
        reminders
            .list_pending_for_target("foreign-worker-id")
            .unwrap()
            .is_empty()
    );
    assert_eq!(reminders.list_suspended(None).unwrap().len(), 1);
}

/// A session shutdown cancels every held worker's reminders.
// app-test #[test]
pub fn session_shutdown_cancels_held_workers_reminders_cas_5f4b() {
    use crate::types::{Agent, AgentRole};

    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let reminders = crate::store::open_reminder_store(&cas_dir).unwrap();
    let after = chrono::Utc::now() + chrono::Duration::hours(1);
    let time = cas_store::ReminderTriggerType::Time;
    for (id, name) in [
        ("crow-id", "lively-crow"),
        ("wren-id", "quiet-wren"),
    ] {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = AgentRole::Worker;
        agent.factory_session = Some("shutdown-5f4b".into());
        agents.register(&agent).unwrap();
        reminders.create(id, None, "red run done", time, Some(after), None, None, 3600, Some("shutdown-5f4b")).unwrap();
        reminders.suspend_pending_for_target(id).unwrap();
    }

    let mut app = super::FactoryApp::for_test_at(cas_dir);
    app.worker_names = vec!["lively-crow".into(), "quiet-wren".into()];
    app.cancel_worker_reminders_at_shutdown("shutdown-5f4b");

    assert_eq!(reminders.list_suspended(None).unwrap().len(), 0);
    assert_eq!(reminders.list_pending_for_target("wren-id").unwrap().len(), 0);
}

/// A hold update touches session metadata, not cas.db. The ordinary
/// unchanged-DB refresh must still synchronize it before the detector can
/// produce its next idle event.
// app-test #[test]
pub fn unchanged_db_refresh_reconciles_worker_holds_before_idle_detection() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "worker-hold-fast-path"),
    ]);
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let worker = "lively-crow";
    let session = "worker-hold-fast-path";
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        session,
        1,
        "supervisor",
        &[worker.to_string()],
        None,
        None,
        None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas_dir.clone();
    app.factory_session = Some(session.to_string());
    app.worker_names = vec![worker.to_string()];
    app.event_detector.add_worker(worker.to_string());
    app.director_data.git_loaded = true;
    app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
    app.last_git_refresh = std::time::Instant::now();

    assert!(app.refresh_data().unwrap().is_empty());
    assert!(
        app.event_detector.is_worker_held(worker),
        "unchanged-DB refresh must apply the durable hold before idle detection"
    );
}

/// cas-3b16 (C2 review round 2, L1): the session metadata the hold gate
/// and the supervisor-stall check use is read by the snapshot job. The
/// loop applies that read; it never reads the file itself.
// app-test #[test]
pub fn c3b16_snapshot_applies_the_session_metadata_its_job_read() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", "session-read-off-loop"),
    ]);
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let worker = "lively-crow";
    let session = "session-read-off-loop";
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        session,
        1,
        "supervisor",
        &[worker.to_string()],
        None,
        None,
        None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    super::persist_session_metadata_worker_hold_at(&path, worker, true).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas_dir.clone();
    app.factory_session = Some(session.to_string());
    app.worker_names = vec![worker.to_string()];
    app.event_detector.add_worker(worker.to_string());
    app.director_data.git_loaded = true;
    app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
    app.last_git_refresh = std::time::Instant::now();

    // The job reads the hold; the file moves on before the loop applies.
    let load = app.director_refresh_request().read(None);
    super::persist_session_metadata_worker_hold_at(&path, worker, false).unwrap();
    assert!(app.apply_director_refresh(load).unwrap().is_empty());
    assert!(
        app.event_detector.is_worker_held(worker),
        "the loop applied the job's read, not a read of its own"
    );
    // The next snapshot job reads the release.
    let load = app.director_refresh_request().read(None);
    app.apply_director_refresh(load).unwrap();
    assert!(!app.event_detector.is_worker_held(worker));
}

/// cas-df315: the project identity is corrected while the factory runs.
/// The next snapshot read re-resolves it off the loop, the loop adopts it
/// as the project scope, and the pinned epic of the corrected project
/// replaces the old project's in-progress epic, without a restart.
// app-test #[test]
pub fn df315_corrected_identity_rescopes_the_live_factory_to_its_pinned_epic() {
    assert_corrected_identity_rescopes_the_live_factory(true);
}

// app-test #[test]
pub fn df315_corrected_identity_rescopes_the_unattended_factory_to_its_pinned_epic() {
    assert_corrected_identity_rescopes_the_live_factory(false);
}

fn assert_corrected_identity_rescopes_the_live_factory(viewers_attached: bool) {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let session = "identity-corrected";
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", session),
    ]);
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let pin = |canonical: &str| {
        std::fs::write(cas_dir.join("config.toml"), format!("[project]\ncanonical_id = {canonical:?}\n")).unwrap()
    };
    pin("richards-llc-accounting");
    let store = crate::store::open_task_store_local(&cas_dir).unwrap();
    for (id, origin, status) in [
        ("cas-6e2a", "richards-llc-accounting", TaskStatus::InProgress),
        ("cas-1229", "accounting-personal", TaskStatus::Open),
    ] {
        let mut epic = Task::new(id.into(), format!("epic {id}"));
        epic.task_type = TaskType::Epic;
        epic.status = status;
        epic.origin_project = Some(origin.into());
        store.add(&epic).unwrap();
    }
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut metadata = crate::factory::session::create_metadata(session, 1, "supervisor", &[], None, None, None);
    metadata.pinned_epic_id = Some("cas-1229".into());
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas_dir.clone();
    app.factory_session = Some(session.to_string());
    app.viewers_attached = viewers_attached;
    app.git_refresh_interval = std::time::Duration::ZERO;
    app.director_stores = Some(
        crate::factory::director::DirectorStores::open(&cas_dir)
            .unwrap()
            .with_project_id(crate::cloud::resolve_canonical_id(&cas_dir)),
    );
    let load = app.director_refresh_request().read(app.director_stores.as_ref());
    app.apply_director_refresh(load).unwrap();
    assert_eq!(app.epic_state.epic_id(), Some("cas-6e2a"), "the pinned foreign epic is out of scope");

    app.last_db_fingerprint = Some(super::CasDbFingerprint::from_cas_dir(&cas_dir));
    let before = app.last_db_fingerprint;
    pin("accounting-personal");
    assert_eq!(Some(super::CasDbFingerprint::from_cas_dir(&cas_dir)), before, "only the project pin changed");
    let load = app.director_refresh_request().read(app.director_stores.as_ref());
    app.apply_director_refresh(load).unwrap();
    assert_eq!(app.project_scope().as_deref(), Some("accounting-personal"));
    assert_eq!(app.epic_state.epic_id(), Some("cas-1229"), "the pin now resolves in the corrected project");
    if !viewers_attached {
        assert!(!app.director_data.git_loaded, "unattended identity correction must not load panel git data");
    }
}

/// cas-4491f: applying a full snapshot reads nothing on the loop. The
/// registered agents (session mappings, phantom panes) and the session's
/// epic focus arrive with the snapshot job, and a phantom pane's teardown
/// request waits to be queued off the loop.
// app-test #[test]
pub fn c4491f_applying_a_snapshot_reads_no_store_on_the_loop() {
    use cas_store::{lane_guard, wait_budget};
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let session = "apply-off-loop";
    let _guard = TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        ("CAS_FACTORY_SESSION", session),
    ]);
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        session, 1, "supervisor", &[], None, None, None,
    );
    std::fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();
    // A worker pane whose only registry row is shut down: a phantom.
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut gone = cas_types::Agent::new("gone-id".into(), "gone-worker".into());
    gone.role = cas_types::AgentRole::Worker;
    agents.register(&gone).unwrap();
    gone.status = cas_types::AgentStatus::Shutdown;
    agents.update(&gone).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas_dir.clone();
    app.factory_session = Some(session.to_string());
    app.worker_names = vec!["gone-worker".to_string()];

    // The job reads; then the loop applies.
    let load = app.director_refresh_request().read(None);
    let store = wait_budget::store_access_violations();
    let lane = lane_guard::thread_violations();
    {
        let _forbid = wait_budget::forbid_store_access();
        let _control = lane_guard::enter_lane(lane_guard::Lane::Control);
        app.apply_director_refresh(load).unwrap();
    }
    assert_eq!(
        wait_budget::store_access_violations(),
        store,
        "applying the snapshot read the store on the loop: {:?}",
        wait_budget::last_store_access_violation()
    );
    assert_eq!(lane_guard::thread_violations(), lane, "{:?}", lane_guard::last_thread_violation());
    assert_eq!(
        app.session_to_pane.get("gone-id").map(String::as_str),
        Some("gone-worker"),
        "session mappings came from the job's agents"
    );
    let (_, queued_for, workers) = app.take_phantom_teardowns().expect("a phantom pane");
    assert_eq!((queued_for.as_str(), workers.into_iter().map(|target| target.name).collect::<Vec<_>>()), (session, vec!["gone-worker".to_string()]));
}

/// cas-728b simplify pass: hoisted from two near-identical PTY scaffolds
/// (one per test below). `cas_mux::Pane` has no non-PTY Worker
/// constructor, so these tests spawn a trivial real `cat` process to get
/// one — mirrors the environment-tolerant pattern in
/// `crates/cas-pty/src/pty.rs`'s own tests. `pty_id` and `pane_id` are
/// separate because production panes use a display id distinct from the
/// underlying PTY's spawn id. Returns `None` on either spawn or
/// pane-construction failure; callers print their own skip message and
/// return early (a shared helper can't `return` out of the caller's
/// test fn).
fn spawn_cat_worker_pane(pty_id: &str, pane_id: &str) -> Option<cas_mux::Pane> {
    let pty_config = cas_mux::PtyConfig {
        command: "cat".to_string(),
        args: vec![],
        cwd: None,
        env: vec![],
        env_remove: vec![],
        rows: 24,
        cols: 80,
    };
    let pty = cas_mux::Pty::spawn(pty_id, pty_config).ok()?;
    cas_mux::Pane::with_pty(
        pane_id,
        cas_mux::PaneKind::Worker,
        pty,
        24,
        80,
        cas_mux::SupervisorCli::Claude,
    )
    .ok()
}

/// cas-eb7f (review finding, cas-ebc1 final): `sync_worker_pane_branch_titles`
/// and its epic_workers.rs call sites had no test proving the
/// `mux.panes_mut()` filter only touches `cas_mux::PaneKind::Worker` panes. Gives
/// both a Worker and a Director pane a distinct starting title, runs the
/// sync, and asserts the Worker pane's title changed while the Director
/// pane's did not — proving the wiring (not just that *a* title update
/// happened somewhere).
// app-test #[test]
pub fn sync_worker_pane_branch_titles_only_touches_worker_panes() {
    let Some(mut worker_pane) = spawn_cat_worker_pane("test-worker-1", "worker-1") else {
        eprintln!("skipping: `cat`/PTY-backed pane unavailable in this environment");
        return;
    };
    worker_pane.set_title("STALE-WORKER-TITLE");

    let Ok(mut director_pane) = cas_mux::Pane::director("director", 24, 80) else {
        eprintln!("skipping: director pane construction failed");
        return;
    };
    director_pane.set_title("STALE-DIRECTOR-TITLE");

    let mut app = super::FactoryApp::for_test();
    app.worker_names = vec!["worker-1".to_string()];
    app.mux.add_pane(worker_pane);
    app.mux.add_pane(director_pane);

    app.sync_worker_pane_branch_titles();

    let mut saw_worker = false;
    let mut saw_director = false;
    for pane in app.mux.panes_mut() {
        match pane.kind() {
            cas_mux::PaneKind::Worker => {
                saw_worker = true;
                assert_ne!(
                    pane.title(),
                    "STALE-WORKER-TITLE",
                    "Worker pane title must be rewritten by sync_worker_pane_branch_titles"
                );
            }
            cas_mux::PaneKind::Director => {
                saw_director = true;
                assert_eq!(
                    pane.title(),
                    "STALE-DIRECTOR-TITLE",
                    "non-Worker panes must not be touched by sync_worker_pane_branch_titles"
                );
            }
            _ => {}
        }
    }
    assert!(
        saw_worker && saw_director,
        "both fixture panes must still be present"
    );
}

/// cas-eb7f (review finding, cas-ebc1 final): the status bar's
/// branch-label integration point (`app.focused_pane_branch()` feeding
/// `StatusBar::branch_label_for_width`) only had unit coverage on the
/// pure formatting helper — no test rendered the status bar against a
/// real `FactoryApp`/focused pane to prove the wiring itself. Placed
/// here (not in status_bar.rs) because `FactoryApp`'s `project_dir` and
/// `branch_visibility` fields are private to this module.
// app-test #[test]
pub fn render_status_bar_surfaces_focused_worker_pane_branch_label() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let Some(worker_pane) = spawn_cat_worker_pane("status-bar-worker", "worker-1") else {
        eprintln!("skipping: `cat`/PTY-backed pane unavailable in this environment");
        return;
    };

    let mut app = super::FactoryApp::for_test();
    app.mux.add_pane(worker_pane);
    assert!(app.mux.focus("worker-1"), "fixture pane must be focusable");
    // worktree_manager is None in for_test(), so focused_pane_branch()
    // falls back to project_dir for a focused Worker pane.
    app.branch_visibility
        .insert_path_branch(app.project_dir.clone(), "factory/status-branch");

    let backend = TestBackend::new(120, 3);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            crate::factory::status_bar::StatusBar::render(frame, frame.area(), &app)
        })
        .unwrap();

    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(
        text.contains("branch factory/status-branch"),
        "status bar must surface the focused pane's branch label; got: {text}"
    );
}

/// cas-ee0a: overnight a ready backlog alone woke supervisors every 10-30
/// minutes with "spawn worker(s) for ready/open task(s)". Ready work is
/// the operator's call, not a stall; only the focused epic's exit steps
/// (merge, then assembly) wake a silent supervisor, and a covering
/// reminder or open operator ask still quiets them.
// app-test #[test]
pub fn director_refresh_stalls_on_exit_steps_not_ready_backlog_cas_ee0a() {
    use cas_store::{AgentStore, ReminderStore, TaskStore};
    use cas_types::{Agent, AgentRole, Dependency, DependencyType};
    use crate::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

    let mut env = TestEnvGuard::temp_home();
    let session = "stall-snapshot";
    env.set("CAS_FACTORY_SESSION", session);
    let project = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let now = chrono::Utc::now();
    let last_call = now - chrono::Duration::minutes(30);
    let mut metadata = crate::factory::session::create_metadata(
        session, 1, "supervisor", &["idle-worker".into()], None, None, None,
    );
    metadata.pinned_epic_id = Some("cas-epic".into());
    metadata.last_supervisor_mcp_call_at = Some(last_call);
    metadata.supervisor_stall = SupervisorStallTracker {
        actionable_idle_secs: 600,
        last_supervisor_activity_at: Some(last_call),
        ..Default::default()
    };
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();

    let mut epic = Task::new("cas-epic".into(), "Focused epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    stores.task_store.add(&epic).unwrap();
    let mut child = Task::new("cas-child".into(), "Ready child".into());
    let mut parked = Task::new("cas-parked".into(), "Parked delivery".into());
    for task in [&child, &parked] {
        stores.task_store.add(task).unwrap();
        stores.task_store.add_dependency(&Dependency::new(
            task.id.clone(), epic.id.clone(), DependencyType::ParentChild,
        )).unwrap();
    }
    let mut worker = Agent::new("id-worker".into(), "idle-worker".into());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some(session.into());
    worker.registered_at = last_call;
    // A local factory worker's delivery, not a peer machine's.
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    stores.agent_store.register(&worker).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas.clone();
    app.factory_session = Some(session.into());
    app.supervisor_name = "supervisor".into();
    app.supervisor_stall_after_secs = 600;
    app.director_data.git_loaded = true;
    app.last_git_refresh = std::time::Instant::now();
    let refresh = |app: &mut super::FactoryApp| {
        app.last_db_fingerprint = None;
        app.supervisor_stall_tracker = None;
        let load = app.director_refresh_request().read(Some(&stores));
        app.resolve_snapshot_ci(&load);
        app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| {
            if let DirectorEvent::SupervisorStalled { next_step, .. } = event {
                Some(next_step)
            } else {
                None
            }
        }).collect::<Vec<_>>()
    };
    // A ready child and an idle worker under a silent supervisor: no wake.
    assert!(refresh(&mut app).is_empty());

    parked.status = TaskStatus::AwaitingMerge;
    parked.assignee = Some(worker.id.clone());
    stores.task_store.update(&parked).unwrap();
    let merge = refresh(&mut app);
    assert!(matches!(
        merge.as_slice(),
        [SupervisorActionableState::MergeBranches { branches }]
            if branches.iter().map(|(task, ..)| task.as_str()).eq([parked.id.as_str()])
    ), "{merge:?}");

    let shipped = now - chrono::Duration::hours(3);
    for task in [&mut child, &mut parked] {
        task.status = TaskStatus::Closed;
        task.closed_at = Some(shipped - chrono::Duration::hours(1));
        stores.task_store.update(task).unwrap();
    }
    let reminders = stores.reminder_store.as_ref().unwrap();
    reminders.init().unwrap();
    let reminder = reminders.create_with_scope(
        "supervisor", Some("supervisor"), "Check delivery later",
        cas_store::ReminderTriggerType::Time,
        Some(now + chrono::Duration::minutes(5)), None, None, 0,
        Some(session), None, false, None,
    ).unwrap();
    assert!(refresh(&mut app).is_empty());

    reminders.cancel(reminder, "supervisor").unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Proceed?"}"#,
        factory_session: Some(session),
        metadata: cas_store::OperatorTurnMetadata {
            kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
        },
    }).unwrap().id();
    assert!(refresh(&mut app).is_empty());
    let already_detected = DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::AssembleGatePipeline { epic_id: epic.id.clone() },
        occurrence: now.to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    assert!(!app.supervisor_stall_event_is_current(
        &already_detected, &app.unfiltered_director_data, &Default::default(),
        &super::stall_session_progress_named(&cas, session, Some(&epic.id)),
    ));
    answer_ask(&cas, session, ask, "Proceed");

    // GH #2825: an epic whose supervisor recorded a passing ASSEMBLY_PROOF
    // has run its integration gate; "assemble the epic" is not a wake
    // while only its close is held.
    let mut held = stores.task_store.get(&epic.id).unwrap();
    held.notes = "ASSEMBLY_PROOF: head=abc result=PASS command=suite log=assembly.log".into();
    stores.task_store.update(&held).unwrap();
    assert!(refresh(&mut app).is_empty());
    // Re-read before clearing: an update from a stale `updated_at` merges
    // the stored notes back in (cas-3045), so the proof would survive.
    let mut held = stores.task_store.get(&epic.id).unwrap();
    held.notes.clear();
    stores.task_store.update(&held).unwrap();
    let assemble = vec![SupervisorActionableState::AssembleGatePipeline {
        epic_id: epic.id.clone(),
    }];
    assert_eq!(refresh(&mut app), assemble);

    // cas-f15d: Dec 20 (notices 163685/163697, reminder #18049) a pending
    // epic-scoped Release `ci_completed` watch did not quiet assembly wakes.
    let release_sha = "2de6a9b9ec9ea2a93edd076eac23bd2a5f78951e";
    let release_filter = serde_json::json!({"sha": release_sha, "workflow": "248982239"});
    let release = reminders.create_with_scope(
        "supervisor", Some("supervisor"), "v9.99.1 Release 50678221703 for PR #2963",
        cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&release_filter), 604_800, Some(session), Some(session), true, Some(&epic.id),
    ).unwrap();
    assert!(refresh(&mut app).is_empty(), "pending release watch quiets assembly");
    assert!(!app.supervisor_stall_event_is_current(
        &already_detected, &app.unfiltered_director_data, &Default::default(),
        &super::stall_session_progress_named(&cas, session, Some(&epic.id)),
    ));

    // Unrelated actions still wake while the epic's release watch is pending.
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.status = TaskStatus::AwaitingMerge;
    stores.task_store.update(&reparked).unwrap();
    let merge = refresh(&mut app);
    assert!(matches!(
        merge.as_slice(),
        [SupervisorActionableState::MergeBranches { branches }]
            if branches.iter().map(|(task, ..)| task.as_str()).eq([parked.id.as_str()])
    ), "{merge:?}");
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.status = TaskStatus::Closed;
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(28));
    stores.task_store.update(&reparked).unwrap();
    assert!(refresh(&mut app).is_empty());

    // Release failure/completion fires the reminder; once no longer pending
    // (even while recently fired in the snapshot), assembly wakes return.
    assert!(reminders.mark_fired(
        release,
        Some(&serde_json::json!({"event_type": "ci_completed", "data": {"outcome": "failure"}})),
    ).unwrap());
    assert_eq!(refresh(&mut app), assemble, "fired release watch restores assembly wake");

    // Negative controls: unrelated reminders do not suppress genuine assembly.
    let mut supervisor = Agent::new_with_role(
        "id-supervisor".into(), "supervisor".into(), AgentRole::Supervisor,
    );
    supervisor.factory_session = Some(session.into());
    stores.agent_store.register(&supervisor).unwrap();
    let mut other_epic = Task::new("cas-other".into(), "Other epic".into());
    other_epic.task_type = TaskType::Epic;
    stores.task_store.add(&other_epic).unwrap();
    for (label, trigger_type, trigger_at, event, filter, rem_session, target, task_id) in [
        ("unscoped ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), supervisor.id.as_str(), None),
        ("other epic ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), supervisor.id.as_str(), Some(other_epic.id.as_str())),
        ("other session ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some("other-session"), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("worker target ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), worker.id.as_str(), Some(epic.id.as_str())),
        ("task_completed event", cas_store::ReminderTriggerType::Event, None, Some("task_completed"),
         Some(serde_json::json!({"task_id": epic.id})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("branch_contained_in event", cas_store::ReminderTriggerType::Event, None, Some("branch_contained_in"),
         Some(serde_json::json!({"commit": release_sha, "target_branch": "main"})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("delivery_wake ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(serde_json::json!({"sha": release_sha, "delivery_wake": true})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("invalid ci_completed filter", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(serde_json::json!({})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("timed outside stall window", cas_store::ReminderTriggerType::Time, Some(now + chrono::Duration::hours(2)), None,
         None, Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
    ] {
        let id = reminders.create_with_scope(
            &supervisor.id, Some(target), label, trigger_type, trigger_at, event,
            filter.as_ref(), 604_800, rem_session, Some(session), true, task_id,
        ).unwrap();
        assert_eq!(refresh(&mut app), assemble, "negative control: {label}");
        reminders.cancel(id, &supervisor.id).unwrap();
    }

    // Registered supervisor ID target with 0 workers and an unrelated ready
    // backlog task stays quiet (no AssembleGatePipeline or IdleFactoryReadyWork).
    stores.agent_store.unregister(&worker.id).unwrap();
    stores.task_store.add(&Task::new("cas-unrelated-backlog".into(), "Backlog".into())).unwrap();
    let by_id = reminders.create_with_scope(
        &supervisor.id, Some(&supervisor.id), "v9.99.1 Release",
        cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&release_filter), 604_800, Some(session), Some(session), true, Some(&epic.id),
    ).unwrap();
    assert!(refresh(&mut app).is_empty(), "supervisor-id release watch stays quiet without idle fallback");
    reminders.cancel(by_id, &supervisor.id).unwrap();
    assert_eq!(refresh(&mut app), assemble, "cancelled release watch restores assembly wake");

    use super::delivery_evidence::tests::git;
    let repo = project.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    // Stage executable bits explicitly, independent of the host filesystem.
    git(repo, &["config", "core.filemode", "false"]);
    let stage = |name: &str, bytes: &[u8]| {
        std::fs::write(repo.join(name), bytes).unwrap();
        git(repo, &["add", name]);
    };
    let commit = |label: &str, at: chrono::DateTime<chrono::Utc>| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo).env("GIT_COMMITTER_DATE", at.to_rfc3339())
            .args(["commit", "-m", label]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        git(repo, &["rev-parse", "HEAD"])
    };
    let before = |minutes| shipped - chrono::Duration::minutes(minutes);
    stage("asset.bin", b"old\0asset");
    stage("obsolete.bin", b"obsolete\0asset");
    stage("run.sh", b"echo old\n");
    commit("base", before(75));
    stage("unrelated", b"unrelated");
    let checkout = commit("unrelated", before(65));
    git(repo, &["rm", "unrelated"]);
    stage("dependency", b"dependency");
    let skipped = commit("dependency", before(50));
    git(repo, &["switch", "-c", "batch"]);
    stage("asset.bin", b"delivered\0asset");
    git(repo, &["rm", "obsolete.bin"]);
    stage("run.sh", b"echo delivered\n");
    git(repo, &["update-index", "--chmod=+x", "run.sh"]);
    let reviewed = commit("feature", before(45));
    stage("companion", b"companion");
    let tip = commit("companion", before(44));
    git(repo, &["switch", "-c", "epic", &skipped]);
    git(repo, &["merge", "--squash", "batch"]);
    let squash = commit("squash", before(42));
    git(repo, &["switch", "main"]);
    git(repo, &["merge", "--no-ff", "--no-commit", "epic"]);
    commit("release", before(12));
    assert_eq!(git(repo, &["rev-parse", "HEAD^2"]), squash);
    stage("asset.bin", b"evolved\0asset");
    stage("run.sh", b"echo delivered\necho later\n");
    let first = commit("evolve", before(10));
    git(repo, &["tag", "-a", "v5.10.0", "-m", "v5.10.0"]);

    // Each alternate tag loses exactly one property of the delivered batch.
    git(repo, &["switch", "--detach"]);
    let damaged = |tag: &str| {
        let sha = commit("edit", before(8));
        git(repo, &["tag", tag]);
        git(repo, &["switch", "--detach", &first]);
        sha
    };
    git(repo, &["rm", "companion"]);
    let dropped = damaged("v5.10.1");
    git(repo, &["rm", "asset.bin"]);
    let missing = damaged("v5.10.2");
    stage("obsolete.bin", b"new\0bytes");
    let recreated = damaged("v5.10.3");
    git(repo, &["update-index", "--chmod=-x", "run.sh"]);
    let mode = damaged("v5.10.4");
    stage("asset.bin", b"old\0asset");
    let restored = damaged("v5.10.5");
    let link = git(repo, &["rev-parse", "HEAD:companion"]);
    git(repo, &["rm", "asset.bin"]);
    git(repo, &["update-index", "--add", "--cacheinfo", "120000", &link, "asset.bin"]);
    let replaced = damaged("v5.10.6");
    git(repo, &["switch", "main"]);
    stage("later", b"later");
    let later = commit("later", now - chrono::Duration::hours(1));
    git(repo, &["tag", "v5.11.0"]);
    reparked.deliverables.factory_branch_anchor = Some(skipped.clone());
    stores.task_store.update(&reparked).unwrap();
    child.deliverables.factory_branch_anchor = Some(reviewed.clone());
    child.deliverables.integration_batch = Some(cas_types::IntegrationBatchEvidence {
        branch: "batch".into(), base: skipped.clone(), tip, delivered_head: reviewed.clone(),
        supervisor_id: supervisor.id.clone(), recorded_at: before(43),
    });
    stores.task_store.update(&child).unwrap();

    // The Dec 20 epic included an evidence-only spike predating the
    // structured outcome, and an artifact linked after it closed elsewhere.
    let target = cas_types::WorkTarget { repo_selector: "fixture".into(), target_branch: "main".into() };
    let mut focused = stores.task_store.get(&epic.id).unwrap();
    focused.deliverables.work_target = Some(target.clone());
    stores.task_store.update(&focused).unwrap();
    let mut spike = Task::new("cas-spike".into(), "Investigation".into());
    spike.task_type = TaskType::Spike;
    spike.labels.push("evidence-only".into());
    spike.deliverables.work_target = Some(target.clone());
    spike.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        branch: "factory/spike".into(), assignee: worker.id.clone(), base_sha: skipped.clone(),
        work_target: target.clone(),
    });
    let target = cas_types::WorkTarget { target_branch: "epic/old".into(), ..target };
    let mut prior = Task::new("cas-prior".into(), "Earlier release".into());
    prior.task_type = TaskType::Epic;
    prior.status = TaskStatus::Cancelled;
    prior.deliverables.work_target = Some(target.clone());
    stores.task_store.add(&prior).unwrap();
    let mut docs = Task::new("cas-docs".into(), "PR body".into());
    docs.task_type = TaskType::Chore;
    docs.deliverables.work_target = Some(target.clone());
    docs.deliverables.pre_close_hook = Some(cas_types::PreCloseHookEvidence {
        repo_selector: target.repo_selector, target_branch: target.target_branch,
        worktree_branch: Some("factory/docs".into()), task_tip: Some(checkout),
    });
    let mut report = Task::new("cas-report".into(), "Evidence only".into());
    report.terminal_outcome = Some(cas_types::TaskTerminalOutcome::EvidenceOnly);
    report.deliverables.factory_branch_anchor = Some(later.clone());
    for task in [&mut spike, &mut docs, &mut report] {
        task.status = TaskStatus::Closed;
        task.closed_at = Some(if task.id == "cas-report" { now } else { before(30) });
        stores.task_store.add(task).unwrap();
        stores.task_store.add_dependency(&Dependency::new(
            task.id.clone(), epic.id.clone(), DependencyType::ParentChild,
        )).unwrap();
    }

    let mut original = Dependency::new(docs.id.clone(), prior.id.clone(), DependencyType::ParentChild);
    original.created_at = before(64);
    stores.task_store.add_dependency(&original).unwrap();

    let db = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
    let release_run = |owner: &str, task: &str, sha: &str, at: chrono::DateTime<chrono::Utc>| {
        let id = reminders.create_with_scope(
            owner, None, "watch", cas_store::ReminderTriggerType::Event, None,
            Some("ci_completed"), Some(&serde_json::json!({"sha": sha, "workflow": "248982239"})),
            604_800, Some(session), Some(session), true, Some(task),
        ).unwrap();
        assert!(reminders.mark_fired(id, Some(&serde_json::json!({
            "event_type": "ci_completed", "data": {"sha": sha, "outcome": "success",
                "runs": [{"name": "Release", "status": "completed", "conclusion": "success",
                          "event": "push", "head_branch": "main", "head_sha": sha}]}
        }))).unwrap());
        db.execute(
            "UPDATE reminders SET created_at=?1, fired_at=?1 WHERE id=?2",
            rusqlite::params![at.to_rfc3339(), id],
        ).unwrap();
    };
    let due = shipped + chrono::Duration::hours(24);
    let schedule = |owner: &str, cross_session: bool| {
        let id = reminders.create_with_scope(
            owner, None, "read counters", cas_store::ReminderTriggerType::Time,
            Some(due), None, None, 259_200, Some(session), Some(owner), cross_session, Some(&epic.id),
        ).unwrap();
        db.execute("UPDATE reminders SET created_at=?1 WHERE id=?2",
            rusqlite::params![(shipped + chrono::Duration::minutes(2)).to_rfc3339(), id],
        ).unwrap();
        id
    };
    let previous = "previous-supervisor";
    let measurement = schedule(previous, true);
    release_run(&supervisor.id, &other_epic.id, &later, now - chrono::Duration::minutes(42));
    assert_eq!(refresh(&mut app), assemble, "another epic's release cannot cover this one");
    release_run(previous, &epic.id, &skipped, shipped - chrono::Duration::minutes(12));
    assert_eq!(refresh(&mut app), assemble, "success without a release tag needs assembly");
    let events = [already_detected];
    let delivers_assembly = |app: &mut super::FactoryApp| {
        let inputs = app.delivery_request(&events).read(Some(&stores));
        !app.revalidate_and_prompt_for_delivery_from(&events, inputs).0.is_empty()
    };
    for (sha, damage) in [
        (dropped, "dropped sibling"), (missing, "deleted modified binary"),
        (recreated, "recreated deleted binary"), (mode, "lost executable bit"),
        (restored, "restored original bytes"), (replaced, "binary replaced by symlink"),
    ] {
        release_run(previous, &epic.id, &sha, shipped);
        assert_eq!(refresh(&mut app), assemble, "refresh: {damage}");
        assert!(delivers_assembly(&mut app), "dispatch: {damage}");
    }
    release_run(previous, &epic.id, &first, shipped);
    assert!(refresh(&mut app).is_empty(), "measurement is the only remaining step");
    app.supervisor_stall_tracker = None;
    assert!(app.detect_supervisor_stall_at(shipped + chrono::Duration::hours(12)).is_none());
    // The director counts the shared child under its original parent.
    assert_eq!(app.unfiltered_director_data.epic_closed_counts[&epic.id], 4);
    assert_eq!(app.unfiltered_director_data.epic_closed_counts[&prior.id], 1);
    assert!(!delivers_assembly(&mut app), "the tag carries the batch, the late report needs no merge");

    docs.deliverables.files_changed.push("src/unknown.rs".into());
    stores.task_store.update(&docs).unwrap();
    assert!(delivers_assembly(&mut app), "a changed file needs proof even on a shared child");
    assert_eq!(refresh(&mut app), assemble);
    docs.deliverables.files_changed.clear();
    stores.task_store.update(&docs).unwrap();
    stores.task_store.remove_dependency(&docs.id, &prior.id).unwrap();
    assert!(delivers_assembly(&mut app), "a hook checkout alone cannot establish non-code work");
    assert_eq!(refresh(&mut app), assemble);
    stores.task_store.add_dependency(&original).unwrap();
    assert!(!delivers_assembly(&mut app));
    assert!(refresh(&mut app).is_empty());

    // Revalidate without refreshing the cache first, in both directions.
    git(repo, &["tag", "-d", "v5.10.0"]);
    assert!(delivers_assembly(&mut app), "a removed tag invalidates cached success");
    git(repo, &["tag", "v5.10.0", &first]);
    child.deliverables.integration_batch.as_mut().unwrap().delivered_head = skipped.clone();
    stores.task_store.update(&child).unwrap();
    assert!(delivers_assembly(&mut app), "a stale batch cannot cover the reviewed head");
    assert_eq!(refresh(&mut app), assemble);
    child.deliverables.integration_batch.as_mut().unwrap().delivered_head = reviewed.clone();
    stores.task_store.update(&child).unwrap();
    assert!(!delivers_assembly(&mut app), "restored proof retracts a queued assembly wake");
    assert!(refresh(&mut app).is_empty());

    assert!(reminders.list_all_pending().unwrap().iter()
        .any(|row| row.id == measurement && row.trigger_at == Some(due)));
    reminders.cancel(measurement, previous).unwrap();
    for (owner, cross_session) in [(previous, false), (supervisor.id.as_str(), true)] {
        let id = schedule(owner, cross_session);
        assert!(refresh(&mut app).is_empty(), "measurement by {owner}, cross_session={cross_session}");
        reminders.cancel(id, owner).unwrap();
    }
    let measurement = schedule(&supervisor.id, false);
    assert!(refresh(&mut app).is_empty());

    stores.agent_store.register(&worker).unwrap();
    reparked.status = TaskStatus::AwaitingMerge;
    stores.task_store.update(&reparked).unwrap();
    assert_eq!(refresh(&mut app), merge, "a ready merge still wakes during measurement");
    // Reopening retired the anchor, so the second close records it again.
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.deliverables.factory_branch_anchor = Some(skipped.clone());
    reparked.status = TaskStatus::Closed;
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(5));
    stores.task_store.update(&reparked).unwrap();
    assert_eq!(refresh(&mut app), assemble, "a late CI observation cannot cover a newer delivery");
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(28));
    stores.task_store.update(&reparked).unwrap();
    assert!(refresh(&mut app).is_empty());
    reparked.deliverables.delivery_cycle += 1;
    reparked.deliverables.historical_factory_branch_anchors.push(skipped);
    reparked.deliverables.factory_branch_anchor = None;
    reparked.deliverables.merge_commit = Some(first);
    stores.task_store.update(&reparked).unwrap();
    assert!(delivers_assembly(&mut app), "retired evidence cannot prove a missing delivery");
    assert_eq!(refresh(&mut app), assemble);
    reparked.deliverables.factory_branch_anchor = Some(later);
    stores.task_store.update(&reparked).unwrap();
    assert!(delivers_assembly(&mut app), "newer main cannot prove membership at send");
    assert_eq!(refresh(&mut app), assemble, "the tagged tree lacks the new reviewed delivery");
    assert!(reminders.list_all_pending().unwrap().iter()
        .any(|row| row.id == measurement && row.trigger_at == Some(due)));
}

/// cas-bff7: Dec 4 a supervisor with no workers, no work of its own and
/// only a ready backlog was told it had stalled every ten minutes while it
/// waited on the operator's answer and stop. Ready work still wakes a
/// supervisor alone in its factory (cas-47d4), but not while the operator
/// holds the next move.
// app-test #[test]
pub fn idle_factory_wake_waits_for_the_operator_cas_bff7() {
    use cas_store::TaskStore;
    use crate::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

    let mut env = TestEnvGuard::temp_home();
    let session = "dec4-idle";
    env.set("CAS_FACTORY_SESSION", session);
    let project = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let last_call = chrono::Utc::now() - chrono::Duration::minutes(30);
    let mut metadata =
        crate::factory::session::create_metadata(session, 1, "supervisor", &[], None, None, None);
    metadata.last_supervisor_mcp_call_at = Some(last_call);
    metadata.supervisor_stall = SupervisorStallTracker {
        actionable_idle_secs: 600,
        last_supervisor_activity_at: Some(last_call),
        ..Default::default()
    };
    let path = crate::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();
    stores.task_store.add(&Task::new("cas-backlog".into(), "Ready backlog".into())).unwrap();

    let mut app = super::FactoryApp::for_test();
    app.cas_dir = cas.clone();
    app.factory_session = Some(session.into());
    app.supervisor_name = "supervisor".into();
    app.supervisor_stall_after_secs = 600;
    app.director_data.git_loaded = true;
    app.last_git_refresh = std::time::Instant::now();
    let stalls = |app: &mut super::FactoryApp| {
        app.last_db_fingerprint = None;
        app.supervisor_stall_tracker = None;
        let load = app.director_refresh_request().read(Some(&stores));
        app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| match event {
            DirectorEvent::SupervisorStalled { next_step, .. } => Some(next_step),
            _ => None,
        }).collect::<Vec<_>>()
    };

    // The operator's stop, recorded as standby.
    crate::factory_standby::enter(&cas, &crate::factory_standby::Standby {
        session: session.into(), since: chrono::Utc::now(), handoff: None, workers: Vec::new(),
    }).unwrap();
    assert!(stalls(&mut app).is_empty());
    crate::factory_standby::clear(&cas, session).unwrap();

    // The question to the operator, still open.
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Staff the backlog?"}"#,
        factory_session: Some(session),
        metadata: cas_store::OperatorTurnMetadata {
            kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
        },
    }).unwrap().id();
    assert!(stalls(&mut app).is_empty());

    // Answered, with neither left, the same factory wakes.
    answer_ask(&cas, session, ask, "Staff it");
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()], crown_holder: None }]);

    let mut supervisor = cas_types::Agent::new_with_role(
        "local-supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some(session.into());
    cas_store::AgentStore::register(&stores.agent_store, &supervisor).unwrap();
    let now = chrono::Utc::now();
    let mut holder = crate::cloud::crown::Holder {
        agent_id: "remote-supervisor".into(), name: "remote".into(), machine: "other-machine".into(),
        renewed_at: now, expires_at: now + chrono::Duration::minutes(10), epoch: 1, renewal_count: 1,
    };
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    // cas-2f10: Dec 16 a non-crown peer sat at 0 workers for 149 minutes
    // beside 20 ready tasks with no wake. It now wakes, sent to the holder.
    let crowned = stalls(&mut app);
    assert_eq!(crowned, vec![SupervisorActionableState::IdleFactoryReadyWork {
        tasks: vec!["cas-backlog".into()], crown_holder: Some("remote@other-machine".into()),
    }]);
    assert!(crowned[0].next_step_text().contains("remote@other-machine holds the project crown"));
    // The operator's standby still holds it.
    crate::factory_standby::enter(&cas, &crate::factory_standby::Standby {
        session: session.into(), since: chrono::Utc::now(), handoff: None, workers: Vec::new(),
    }).unwrap();
    assert!(stalls(&mut app).is_empty());
    crate::factory_standby::clear(&cas, session).unwrap();
    holder.expires_at = now - chrono::Duration::seconds(1);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()], crown_holder: None }]);

    let lane = "epic/retired-train";
    let mut retired = Task::new("cas-retired".into(), "Retired release train".into());
    retired.task_type = TaskType::Epic;
    retired.status = TaskStatus::Cancelled;
    retired.branch = Some(lane.into());
    stores.task_store.add(&retired).unwrap();
    let mut backlog = stores.task_store.get("cas-backlog").unwrap();
    backlog.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: lane.into(),
    });
    stores.task_store.update(&backlog).unwrap();
    assert!(stalls(&mut app).is_empty());
    stores.task_store.add(&Task::new("cas-live".into(), "Ready on the default branch".into())).unwrap();
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()], crown_holder: None }]);

    // cas-979c: a wake the relay would drop (a full machine, a held
    // project) fails delivery revalidation, so it keeps no key.
    let event = DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()], crown_holder: None },
        occurrence: chrono::Utc::now().to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    let mut progress = super::stall_session_progress_named(&cas, session, None);
    assert!(app.supervisor_stall_event_is_current(
        &event, &app.unfiltered_director_data, &Default::default(), &progress,
    ));
    progress.idle_wake_blocked = true;
    assert!(!app.supervisor_stall_event_is_current(
        &event, &app.unfiltered_director_data, &Default::default(), &progress,
    ));

    // cas-2f10: delivery re-checks the crown holder the wake names, whatever
    // the ready list did meanwhile. A crown acquired, changed or released
    // since detection drops the wake for a fresh one.
    let wake = |tasks: &[&str], holder: Option<&str>| DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::IdleFactoryReadyWork {
            tasks: tasks.iter().map(|id| id.to_string()).collect(),
            crown_holder: holder.map(str::to_string),
        },
        occurrence: chrono::Utc::now().to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    let current = |app: &super::FactoryApp, event: &DirectorEvent| {
        let progress = super::stall_session_progress_named(&cas, session, None);
        app.supervisor_stall_event_is_current(event, &app.unfiltered_director_data, &Default::default(), &progress)
    };
    holder.expires_at = now + chrono::Duration::minutes(10);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert!(!current(&app, &wake(&["cas-live"], None)), "a crown acquired since detection");
    assert!(current(&app, &wake(&["cas-gone"], Some("remote@other-machine"))), "ready-list churn");
    assert!(!current(&app, &wake(&["cas-live"], Some("former@machine"))), "a crown that changed hands");
    holder.expires_at = now - chrono::Duration::seconds(1);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert!(!current(&app, &wake(&["cas-live"], Some("remote@other-machine"))), "a released crown");
    assert!(current(&app, &wake(&["cas-live"], None)));

    // Dec 21 (cas-ba78): the 1:23 AM page was answered at 1:24 AM ET.
    // At 3:24 AM the same 136 tasks still waited, with no new wake to answer.
    use crate::factory::daemon::runtime::lifecycle::worker_attention_tests::deliver_stall;
    let page = chrono::DateTime::parse_from_rfc3339("2026-12-21T01:23:00-05:00").unwrap().to_utc();
    let at = |minutes| page + chrono::Duration::minutes(minutes);
    app.unfiltered_director_data.ready_tasks = (0..136)
        .map(|i| task_summary(&format!("cas-{i}"), "Ready", None, None))
        .collect();
    app.supervisor_stall_tracker = None;
    app.session_progress.progress = Some((Some(at(-120)), Default::default()));
    let pages = || queue.peek_all(20).unwrap().into_iter()
        .filter(|row| row.target == "operator" && row.source == "supervisor-idle-watchdog")
        .count();
    assert!(app.detect_supervisor_stall_at(at(-120)).is_none());
    deliver_stall(&cas, &app.detect_supervisor_stall_at(at(-110)).unwrap());
    assert_eq!(pages(), 0);
    deliver_stall(&cas, &app.detect_supervisor_stall_at(page).unwrap());
    assert_eq!(pages(), 1, "an unanswered wake still escalates after two hours");

    app.session_progress.progress = Some((Some(at(1)), Default::default()));
    for minute in [1, 11, 121, 131] {
        assert!(app.detect_supervisor_stall_at(at(minute)).is_none(), "repeat at +{minute}m");
    }
    app.unfiltered_director_data.ready_tasks.push(task_summary("cas-new", "New", None, None));
    deliver_stall(&cas, &app.detect_supervisor_stall_at(at(132)).unwrap());
    assert_eq!(pages(), 2, "new work still reaches the operator during prolonged silence");
}

// app-test #[test]
pub fn preserves_previous_changes_when_git_refresh_not_due() {
    let previous = data_with_changes(
        true,
        vec![SourceChangesInfo {
            source_name: "main".to_string(),
            source_path: std::path::PathBuf::from("."),
            agent_name: None,
            changes: vec![FileChangeInfo {
                file_path: "src/main.rs".to_string(),
                lines_added: 3,
                lines_removed: 1,
                status: GitFileStatus::Modified,
                staged: false,
            }],
            total_added: 3,
            total_removed: 1,
        }],
    );
    let loaded_without_git = data_with_changes(false, Vec::new());

    let merged = merge_director_data_preserving_git(&previous, loaded_without_git, false);

    assert!(merged.git_loaded);
    assert_eq!(merged.changes.len(), 1);
    assert_eq!(merged.changes[0].source_name, "main");
}

// app-test #[test]
pub fn keeps_loaded_changes_when_git_refresh_is_due() {
    let previous = data_with_changes(true, Vec::new());
    let loaded_with_git = data_with_changes(
        true,
        vec![SourceChangesInfo {
            source_name: "worker-1".to_string(),
            source_path: std::path::PathBuf::from("."),
            agent_name: Some("worker-1".to_string()),
            changes: vec![FileChangeInfo {
                file_path: "README.md".to_string(),
                lines_added: 10,
                lines_removed: 0,
                status: GitFileStatus::Added,
                staged: false,
            }],
            total_added: 10,
            total_removed: 0,
        }],
    );

    let merged = merge_director_data_preserving_git(&previous, loaded_with_git, true);

    assert!(merged.git_loaded);
    assert_eq!(merged.changes.len(), 1);
    assert_eq!(merged.changes[0].source_name, "worker-1");
}
