use super::*;

// app-test #[test]
pub fn test_delivery_recheck_drops_worker_idle_after_assignment() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let mut data = make_data(0);
    data.ready_tasks = vec![open_task("cas-next", Some("swift-fox"))];

    let rechecked = revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None);

    assert!(
        rechecked.is_none(),
        "WorkerIdle generated before assignment must be dropped when delivery sees assigned work"
    );
}

// app-test #[test]
pub fn test_delivery_recheck_drops_worker_idle_after_newer_supervisor_message() {
    let idle_since = chrono::Utc::now();
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let mut data = make_data(0);
    data.agents[0].registered_at = idle_since - chrono::Duration::minutes(5);
    data.agents[0].latest_supervisor_message_at =
        Some(idle_since + chrono::Duration::seconds(1));

    assert!(
        revalidate_event_for_delivery_with_context(
            &event,
            &data,
            "supervisor",
            None,
            Some(idle_since),
        )
        .is_none(),
        "supervisor contact that wins the detection/delivery race must suppress the idle nudge"
    );
}

// app-test #[test]
pub fn test_delivery_recheck_drops_ready_nudge_after_supervisor_contact() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let mut data = make_data(0);
    let registered_at = data.agents[0].registered_at;
    data.agents[0].latest_supervisor_message_at =
        Some(registered_at + chrono::Duration::seconds(1));

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "a supervisor message after registration makes the ready nudge stale"
    );
}

// app-test #[test]
pub fn test_delivery_recheck_drops_taskless_idle_after_active_task_assignment() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let mut data = make_data(0);
    data.in_progress_tasks = vec![task_with_status(
        "cas-merge",
        Some("swift-fox"),
        TaskStatus::AwaitingMerge,
    )];
    data.agents[0].active_lease = Some(ActiveLeaseSummary {
        task_id: "cas-merge".to_string(),
        task_title: "Merge gated task".to_string(),
        task_status: TaskStatus::AwaitingMerge,
        close_rejected_reason: Some("MERGE REQUIRED: commit not on epic".to_string()),
    });

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "an event enqueued while taskless must be dropped when any assignment lands"
    );
}

/// GH #1731 §3: an idle signal detected on one task reached the
/// supervisor right after the worker was given the next one, and named
/// that new task. A plain idle premise is withdrawn; a merge-required
/// alert stays about its own parked task.
// app-test #[test]
pub fn idle_detected_on_one_task_never_names_a_later_assignment_gh_1731() {
    let lease = |id: &str, status| ActiveLeaseSummary {
        task_id: id.to_string(),
        task_title: id.to_string(),
        task_status: status,
        // A parked delivery's lease carries its close refusal (cas-627f).
        close_rejected_reason: (status == TaskStatus::AwaitingMerge).then(|| "MERGE REQUIRED".to_string()),
    };
    for (old_status, survives) in [(TaskStatus::InProgress, false), (TaskStatus::AwaitingMerge, true)] {
        let event = DirectorEvent::WorkerIdle {
            worker: "swift-fox".to_string(),
            active_task: Some(lease("cas-old", old_status)),
        };
        let mut data = make_data(0);
        data.in_progress_tasks = vec![
            task_with_status("cas-old", Some("swift-fox"), old_status),
            task_with_status("cas-50a3", Some("swift-fox"), TaskStatus::InProgress),
        ];
        data.agents[0].active_lease = Some(lease("cas-50a3", TaskStatus::InProgress));

        let rechecked = revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None);
        let named = match rechecked {
            Some(DirectorEvent::WorkerIdle { active_task, .. }) => active_task.map(|task| task.task_id),
            other => {
                assert!(other.is_none(), "{other:?}");
                None
            }
        };
        assert_eq!(named.as_deref(), survives.then_some("cas-old"), "{old_status:?}");
    }
}

// app-test #[test]
pub fn test_delivery_recheck_drops_stale_ready_and_blocked_signals() {
    let ready_event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let mut assigned_data = make_data(0);
    assigned_data.ready_tasks = vec![open_task("cas-next", Some("sess-id-abc123"))];

    assert!(
        revalidate_event_for_delivery_with_focus(
            &ready_event,
            &assigned_data,
            "supervisor",
            None,
        )
        .is_none(),
        "ready notification must drop when delivery sees assigned work"
    );

    let blocked_event = DirectorEvent::TaskBlocked {
        task_id: "cas-block".to_string(),
        task_title: "Old blocked title".to_string(),
        worker: "swift-fox".to_string(),
    };
    let mut unblocked_data = make_data(0);
    unblocked_data.ready_tasks = vec![open_task("cas-block", Some("swift-fox"))];

    assert!(
        revalidate_event_for_delivery_with_focus(
            &blocked_event,
            &unblocked_data,
            "supervisor",
            None,
        )
        .is_none(),
        "blocked notification must drop when delivery sees the task is no longer blocked"
    );

    let mut blocked_data = make_data(0);
    blocked_data.ready_tasks = vec![blocked_task("cas-block", Some("swift-fox"))];
    assert!(
        matches!(
            revalidate_event_for_delivery_with_focus(
                &blocked_event,
                &blocked_data,
                "supervisor",
                None,
            ),
            Some(DirectorEvent::TaskBlocked { .. })
        ),
        "blocked notification should remain when delivery still sees the blocked task"
    );
}

/// Regression test for cas-2ca9: a director re-dispatching an
/// already-Closed task. `detect_changes_at` legitimately emitted
/// `TaskAssigned` while `cas-9789` was still Open+assigned (dedup guard
/// means this fires at most once per detector lifetime), but the task
/// closed in the gap before `revalidate_and_prompt_for_delivery` loaded
/// its fresh delivery-time snapshot. Before the fix, `TaskAssigned` fell
/// through the `_` catch-all in `revalidate_event_for_delivery_with_focus` with no
/// recheck, so the stale "You have been assigned a new task" prompt
/// still went out for a task the worker (or supervisor) already closed.
// app-test #[test]
pub fn test_delivery_recheck_drops_task_assigned_for_already_closed_task() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-9789".to_string(),
        task_title: "Stale assignment".to_string(),
        worker: "swift-fox".to_string(),
    };
    // Delivery-time snapshot: cas-9789 is Closed, so it's absent from
    // both `ready_tasks` and `in_progress_tasks` (the only two buckets
    // `DirectorData` uses for non-terminal tasks).
    let data = make_data(0);

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "TaskAssigned must be dropped when delivery sees the task is no longer active"
    );
}

/// Regression for cas-ef0a3: `AwaitingMerge` shares the director's
/// visibility-oriented `in_progress_tasks` bucket, but worker work is done.
/// A stale assignment event must be dropped even when a different, genuinely
/// Open task remains available for dispatch.
// app-test #[test]
pub fn test_delivery_recheck_drops_task_assigned_after_awaiting_merge_park() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-merge".to_string(),
        task_title: "Already finished".to_string(),
        worker: "swift-fox".to_string(),
    };
    let mut data = make_data(0);
    data.in_progress_tasks = vec![task_with_status(
        "cas-merge",
        Some("swift-fox"),
        TaskStatus::AwaitingMerge,
    )];
    data.ready_tasks = vec![open_task("cas-next", None)];

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "AwaitingMerge is supervisor-owned merge work, never a worker assignment"
    );

    let open_event = DirectorEvent::TaskAssigned {
        task_id: "cas-next".to_string(),
        task_title: "Genuinely ready".to_string(),
        worker: "swift-fox".to_string(),
    };
    data.ready_tasks[0].assignee = Some("swift-fox".to_string());
    assert!(
        matches!(
            revalidate_event_for_delivery_with_focus(&open_event, &data, "supervisor", None,),
            Some(DirectorEvent::TaskAssigned { .. })
        ),
        "a genuinely Open assignment must remain dispatchable"
    );
}

/// The same detect-to-deliver status race applies to the director's
/// worker-directed stalled/rescue nudge. Once close parks the task
/// AwaitingMerge, only the supervisor merge prompt is valid.
// app-test #[test]
pub fn test_delivery_recheck_drops_worker_stalled_after_awaiting_merge_park() {
    let event = DirectorEvent::WorkerStalled {
        worker: "swift-fox".to_string(),
        task_id: "cas-merge".to_string(),
        elapsed_secs: 600,
        escalate: false,
    };
    let mut data = make_data(0);
    data.in_progress_tasks = vec![task_with_status(
        "cas-merge",
        Some("swift-fox"),
        TaskStatus::AwaitingMerge,
    )];

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "AwaitingMerge must never receive a worker-directed rescue nudge"
    );
}

/// Companion regression: the task was reassigned to a DIFFERENT worker
/// by delivery time (e.g. supervisor force-transfer). The original
/// worker's stale `TaskAssigned` must not be delivered either — only a
/// fresh event carrying the new assignee would be correct, and that's a
/// different (task_id, assignee) key handled by `detect_changes_at`'s own
/// dedup guard, not this revalidation layer.
// app-test #[test]
pub fn test_delivery_recheck_drops_task_assigned_reassigned_to_other_worker() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-9789".to_string(),
        task_title: "Reassigned elsewhere".to_string(),
        worker: "swift-fox".to_string(),
    };
    let mut data = make_data(0);
    data.ready_tasks = vec![open_task("cas-9789", Some("other-worker"))];

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_none(),
        "TaskAssigned must be dropped when delivery sees a different assignee"
    );
}

/// Positive control: a genuinely still-valid assignment (task still Open
/// and assigned to the same worker at delivery time) must survive
/// revalidation and deliver normally — the fix must not over-suppress.
// app-test #[test]
pub fn test_delivery_recheck_keeps_task_assigned_when_still_valid() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-9789".to_string(),
        task_title: "Stale title from detection time".to_string(),
        worker: "swift-fox".to_string(),
    };
    let mut data = make_data(0);
    data.ready_tasks = vec![open_task("cas-9789", Some("swift-fox"))];

    let rechecked = revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None)
        .expect("still-assigned task must survive revalidation");

    match rechecked {
        DirectorEvent::TaskAssigned {
            task_id, worker, ..
        } => {
            assert_eq!(task_id, "cas-9789");
            assert_eq!(worker, "swift-fox");
        }
        other => panic!("expected TaskAssigned to survive, got {other:?}"),
    }
}

/// Positive control: an in-progress task (rather than ready/Open) must
/// also survive — `TaskAssigned` can be delivered slightly after the
/// worker already called `task start`, moving the task to InProgress.
// app-test #[test]
pub fn test_delivery_recheck_keeps_task_assigned_when_in_progress() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-4321".to_string(),
        task_title: "Already started".to_string(),
        worker: "swift-fox".to_string(),
    };
    let mut data = make_data(0);
    data.in_progress_tasks = vec![TaskSummary {
        id: "cas-4321".to_string(),
        title: "Already started".to_string(),
        status: TaskStatus::InProgress,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }];

    assert!(
        matches!(
            revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None),
            Some(DirectorEvent::TaskAssigned { .. })
        ),
        "TaskAssigned must survive when delivery sees the task now InProgress"
    );
}

// app-test #[test]
pub fn queued_worker_idle_is_dropped_if_assignment_lands_before_injection() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let idle_data = make_data(0);
    let prompt = generate_prompt(
        &event,
        &idle_data,
        &idle_data,
        "supervisor",
        &default_config(),
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("taskless worker should initially enqueue an idle prompt");

    let mut assigned_data = make_data(0);
    assigned_data.in_progress_tasks = vec![task_with_status(
        "cas-next",
        Some("swift-fox"),
        TaskStatus::InProgress,
    )];
    assigned_data.agents[0].current_task = Some("cas-next".to_string());

    assert!(
        !prompt_is_still_deliverable(&prompt, &assigned_data, no_repo()),
        "last-mile delivery must drop an already-enqueued WorkerIdle after assignment"
    );
}

// app-test #[test]
pub fn queued_worker_ready_is_dropped_if_assignment_lands_before_injection() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let idle_data = make_data(0);
    let prompt = generate_prompt(
        &event,
        &idle_data,
        &idle_data,
        "supervisor",
        &default_config(),
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("newly registered taskless worker should enqueue a ready prompt");

    assert_eq!(prompt.retract_worker.as_deref(), Some("swift-fox"));
    assert_eq!(prompt.drop_if_worker_assigned.as_deref(), Some("swift-fox"));

    let mut assigned_data = make_data(0);
    assigned_data.in_progress_tasks = vec![task_with_status(
        "cas-next",
        Some("swift-fox"),
        TaskStatus::InProgress,
    )];
    assigned_data.agents[0].current_task = Some("cas-next".to_string());

    assert!(
        !prompt_is_still_deliverable(&prompt, &assigned_data, no_repo()),
        "last-mile delivery must drop an already-enqueued ready alert after assignment"
    );
}

// app-test #[test]
pub fn test_worker_idle_suppressed_when_worker_absent_from_live_snapshot() {
    let event = DirectorEvent::WorkerIdle {
        worker: "stale-worker".to_string(),
        active_task: None,
    };
    let data = make_data(2);
    let config = default_config();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "WorkerIdle must not emit for a worker absent from current DirectorData: {:?}",
        prompt.map(|p| p.text)
    );
}

// ── cas-889d regression tests ─────────────────────────────────────────────

/// Build a DirectorData with one in-progress task assigned to `assignee`.
fn make_data_with_in_progress(assignee: &str) -> DirectorData {
    let task = TaskSummary {
        id: "task-active".to_string(),
        title: "Active Task".to_string(),
        status: TaskStatus::InProgress,
        priority: Priority::MEDIUM,
        assignee: Some(assignee.to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![task],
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
    }
}

/// WorkerIdle assignment guidance must use the worker's display name, not
/// the session ID. `task mine` matches on display name, and
/// `task update assignee=<session-id>` gets silently normalized back to
/// the display name (update.rs:176-186, cas-dbbb) — so the session ID
/// form just produces a spurious warning. The live-session-ID lookup
/// (`live_worker_session_id`) still gates whether a prompt fires at all
/// (cas-c790 defense-in-depth), it just isn't interpolated into the
/// assignee field.
// app-test #[test]
pub fn test_worker_idle_assignee_uses_display_name() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };

    let data = make_data(2);

    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .unwrap();

        assert!(prompt.text.contains("swift-fox"));
    assert!(!prompt.text.contains("sess-id-abc123"));
}

/// cas-889d: WorkerIdle must return None when the worker already has an
/// in-progress task (ID-keyed assignee path). Prevents spurious idle nudges
/// that race with actual work.
// app-test #[test]
pub fn test_889d_worker_idle_suppressed_when_busy_by_session_id() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };

    // in_progress task assigned by session ID; agent_id_to_name maps it.
    let mut data = make_data_with_in_progress("sess-id-abc123");
    data.agent_id_to_name
        .insert("sess-id-abc123".to_string(), "swift-fox".to_string());

    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "cas-889d: WorkerIdle must be suppressed when worker has active task (ID key), got: {:?}",
        prompt.map(|p| p.text)
    );
}

/// cas-889d: WorkerIdle must return None when the in-progress task uses the
/// display-name as assignee (legacy manual assignment path).
// app-test #[test]
pub fn test_889d_worker_idle_suppressed_when_busy_by_display_name() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };

    // in_progress task assigned by display name (legacy manual path).
    let data = make_data_with_in_progress("swift-fox");
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "cas-889d: WorkerIdle must be suppressed when worker has active task (name key), got: {:?}",
        prompt.map(|p| p.text)
    );
}

// --- cas-ed6c: worker_now_has_real_assignment + retract_worker tagging --
//
// Direct pin of the AC#1 finding: `worker_now_has_real_assignment` is
// the SAME lease-independent predicate the WorkerIdle delivery-time
// revalidation arm already uses (`worker_has_open_or_in_progress_assignment`),
// so `prune_stale_idle_alerts` can never disagree with it. Also proves
// the falsifiable hypothesis in the ticket's original framing ("keys on
// lease presence") does NOT hold: a worker with a real InProgress
// assignment and NO active_lease at all still reads as assigned here.

/// The reclaimed-lease-but-still-InProgress-and-assigned shape from
/// AC#4/AC#2: `make_data_with_in_progress` builds a task InProgress with
/// an assignee, but attaches NO `active_lease` to any agent (there are
/// no agents in this snapshot at all) — proving the predicate reads the
/// task store directly and does not require a lease to recognize a real
/// assignment.
// app-test #[test]
pub fn worker_now_has_real_assignment_true_for_in_progress_task_with_no_lease() {
    let data = make_data_with_in_progress("swift-fox");
    assert!(
        worker_now_has_real_assignment(&data, "swift-fox"),
        "an InProgress task assigned to swift-fox must count as a real \
             assignment even with zero lease data in this snapshot"
    );
}

/// Negative control: a worker with no matching task anywhere in the
/// snapshot is not considered assigned.
// app-test #[test]
pub fn worker_now_has_real_assignment_false_for_unrelated_worker() {
    let data = make_data_with_in_progress("swift-fox");
    assert!(!worker_now_has_real_assignment(&data, "some-other-worker"));
}

/// An Open (not yet started) task assigned to a worker also counts —
/// mirrors the WorkerIdle guard's own "assigned-but-not-yet-started"
/// gap coverage (the window between `task update assignee=` and
/// `task start`).
// app-test #[test]
pub fn worker_now_has_real_assignment_true_for_open_assigned_task() {
    let mut data = make_data_with_in_progress("someone-else");
    data.in_progress_tasks.clear();
    data.ready_tasks.push(TaskSummary {
        id: "task-open".to_string(),
        title: "Open Task".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    });
    assert!(worker_now_has_real_assignment(&data, "swift-fox"));
}

/// AgentRegistered assignment guidance must use the registered display
/// name, not the session ID — same rationale as WorkerIdle above
/// (cas-dbbb: `task mine` matches display name; session-id assignees get
/// silently normalized back to it, so advertising the session id here
/// just adds a spurious warning).
// app-test #[test]
pub fn test_agent_registered_assignee_uses_display_name() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "calm-owl".to_string(),
    };
    let data = make_data(2);
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .unwrap();

        assert!(prompt.text.contains("calm-owl"));
    assert!(!prompt.text.contains("sess-id-abc123"));
}

/// cas-889d: AgentRegistered must return None when the worker already has an
/// active in-progress task (reconnect after session restart).
// app-test #[test]
pub fn test_889d_agent_registered_suppressed_when_busy() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "calm-owl".to_string(),
    };

    // Busy by session ID.
    let data = make_data_with_in_progress("sess-id-abc123");
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "cas-889d: AgentRegistered must be suppressed when worker already has active task, got: {:?}",
        prompt.map(|p| p.text)
    );
}

/// cas-dbbb: AgentRegistered and WorkerIdle must be suppressed when the worker
/// has an assigned Open (not yet InProgress) task. Without this, the director
/// fires idle/registration nudges in the window between `task update assignee=X`
/// (task stays Open) and the worker calling `task start` (task becomes InProgress).
// app-test #[test]
pub fn test_dbbb_idle_suppressed_when_worker_has_assigned_ready_task() {
    // ready_tasks (Open) with worker as the assignee — simulates the post-assign,
    // pre-start window.
    let task = TaskSummary {
        id: "task-assigned".to_string(),
        title: "Assigned Task".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    let data = DirectorData {
        ready_tasks: vec![task],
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
    let config = default_config();

    // WorkerIdle must be suppressed.
    let idle_event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let prompt = generate_prompt(
        &idle_event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(
        prompt.is_none(),
        "cas-dbbb: WorkerIdle must be suppressed when worker has an assigned Open task \
             (post-assign, pre-start window): got {:?}",
        prompt.map(|p| p.text)
    );

    // AgentRegistered must also be suppressed.
    let reg_event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-xyz".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let prompt2 = generate_prompt(
        &reg_event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(
        prompt2.is_none(),
        "cas-dbbb: AgentRegistered must be suppressed when worker has an assigned Open task: \
             got {:?}",
        prompt2.map(|p| p.text)
    );
}

/// Keep the event available for lifecycle reconciliation, without emitting
/// a second direct prompt alongside the durable blocked episode.
// app-test #[test]
pub fn test_blocked_idle_uses_lifecycle_instead_of_a_second_prompt() {
    let blocked_task = TaskSummary {
        id: "task-blocked".to_string(),
        title: "Blocked Task".to_string(),
        status: TaskStatus::Blocked,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    let data = DirectorData {
        // Blocked task is in ready_tasks (Open|Blocked both land here).
        ready_tasks: vec![blocked_task],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![AgentSummary {
            id: "sess-id-abc123".to_string(),
            name: "swift-fox".to_string(),
            status: AgentStatus::Active,
            registered_at: chrono::Utc::now(),
            current_task: None,
            latest_activity: None,
            last_heartbeat: Some(chrono::Utc::now()),
            pending_messages: 0,
            pending_supervisor_messages: 0,
            latest_supervisor_message_at: None,
            active_lease: None,
            effort: None,
            qa_reviewer_between_rounds: false,
        }],
        activity: vec![],
        agent_id_to_name: [("sess-id-abc123".to_string(), "swift-fox".to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };

    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let rechecked = revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None)
        .expect("blocked assignment remains an actionable WorkerIdle signal");
    let DirectorEvent::WorkerIdle { active_task: Some(active), .. } = &rechecked else {
        panic!("delivery must name the blocked task after its lease is released");
    };
    assert_eq!(active.task_id, "task-blocked");
    assert_eq!(active.task_status, TaskStatus::Blocked);
    let config = default_config();
    let prompt = generate_prompt(
        &rechecked,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(prompt.is_none());
}

/// cas-dbbb P2: WorkerIdle must be suppressed when the worker has a session-ID
/// assignee on an Open task in ready_tasks, with agent_id_to_name mapping the
/// session ID to the worker's display name. This covers the chain()
/// + session-ID path added in cas-dbbb.
// app-test #[test]
pub fn test_dbbb_idle_suppressed_via_session_id_in_ready_open_task() {
    let open_task = TaskSummary {
        id: "task-open-session-id".to_string(),
        title: "Session-ID assigned Open task".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: Some("sess-id-abc123".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    let mut data = DirectorData {
        ready_tasks: vec![open_task],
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
    // The reverse-lookup maps session ID → display name.
    data.agent_id_to_name
        .insert("sess-id-abc123".to_string(), "swift-fox".to_string());

    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(
        prompt.is_none(),
        "cas-dbbb P2: WorkerIdle must be suppressed when worker has a session-ID assigned \
             Open task in ready_tasks (agent_id_to_name reverse-lookup path). Got: {:?}",
        prompt.map(|p| p.text)
    );
}

/// cas-dbbb P2: AgentRegistered must be suppressed when the worker's session ID
/// matches an assignee on an Open task in ready_tasks. This verifies the
/// chain() + agent_id path added in cas-dbbb.
// app-test #[test]
pub fn test_dbbb_agent_registered_suppressed_via_session_id_in_ready_open_task() {
    let open_task = TaskSummary {
        id: "task-reg-session-id".to_string(),
        title: "Session-ID assigned for registration test".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        // Assignee is the session UUID (agent_id), not the display name.
        assignee: Some("sess-id-abc123".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    let data = DirectorData {
        ready_tasks: vec![open_task],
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

    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "calm-owl".to_string(),
    };
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(
        prompt.is_none(),
        "cas-dbbb P2: AgentRegistered must be suppressed when session ID (agent_id) is the \
             assignee of an Open task in ready_tasks. Got: {:?}",
        prompt.map(|p| p.text)
    );
}

// ── cas-c790 regression tests ─────────────────────────────────────────────

/// cas-c790: WorkerIdle must return None when the "worker" is actually the
/// supervisor / team-lead. This is defense-in-depth at the prompt layer — the
/// event detector already filters via is_worker_agent_name, but that gate can
/// be bypassed when the supervisor's name ends up in worker_names on
/// resume/reconnect paths (the recurrence pattern described in cas-c790).
// app-test #[test]
pub fn test_c790_worker_idle_never_fires_for_supervisor() {
    // The worker name in the event is the supervisor's name.
    let event = DirectorEvent::WorkerIdle {
        worker: "supervisor".to_string(),
        active_task: None,
    };
    let data = make_data(5); // 5 ready tasks — the worst-case scenario
    let config = default_config();

    // Pass "supervisor" as supervisor_name — the prompt must return None.
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "cas-c790: WorkerIdle for the supervisor must return None regardless of ready count. \
             Got: {:?}",
        prompt.map(|p| p.text)
    );
}

/// cas-c790: WorkerIdle for a legitimate worker must still fire (not
/// accidentally suppressed by the supervisor-name guard).
// app-test #[test]
pub fn test_c790_worker_idle_still_fires_for_real_workers() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    // No in_progress tasks (so the busy guard doesn't suppress).
    let data = make_data(1);
    let config = default_config();

    // "supervisor" is distinct from "swift-fox" — nudge must fire.
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_some(),
        "cas-c790: WorkerIdle for a legitimate worker must still produce a prompt. \
             Got: None"
    );
}

// ── cas-efc4: Heterogeneous Claude+Codex smoke regression tests ───────────
//
// Verifies that `generate_prompt` routes MCP tool prefixes correctly when the
// supervisor and worker use different CLI harnesses (AC3 + AC5).  All
// homogeneous tests above use codex()+codex() or claude()+claude(); these
// tests specifically exercise the mixed-harness surfaces identified in the
// cas-efc4 scope: director assignment hints (cas-dbbb), harness-aware tool
// aliases in prompts (cas-8aaf at the prompt layer), and stale-guidance
// suppression for idle/completed events (cas-6aaf).

/// cas-efc4 AC3 / cas-dbbb: TaskAssigned to a Codex worker from a Claude
/// supervisor.  The prompt is sent TO the worker, so it must use the
/// worker's MCP prefix (`mcp__cs__`).  The response instruction appended at
/// the end must also use the Codex prefix so the worker can reply.

// app-test #[test]
pub fn idle_relays_and_merge_relays_use_the_status_verdict() {
    let prompt = Prompt {
        merge_ready: false, merge_alert: None,
        target: "supervisor".into(),
        text: "Worker wolf is idle while task t is awaiting_merge".into(),
        retract_worker: Some("wolf".into()),
        retract_task: None,
        retract_epic: None,
        drop_if_worker_assigned: None,
        stall_nudge_task: None,
        durable_retry: false,
    };
    for state in [
        Liveness::Executing,
        Liveness::WaitingForInput,
        Liveness::Stalled,
        Liveness::Dead,
    ] {
        let observed = Observation {
            state,
            evidence: "recorded event; pid 42 S".into(),
        };
        assert_eq!(
            apply_idle_liveness(&mut prompt.clone(), "wolf", &observed),
            state == Liveness::WaitingForInput
        );
        let mut merge = prompt.clone();
        merge.retract_task = Some("t".into());
        assert!(apply_idle_liveness(&mut merge, "wolf", &observed));
        assert!(merge.text.starts_with(&observed.detail()));
        let mut ordinary = prompt.clone();
        apply_idle_liveness(&mut ordinary, "wolf", &Observation { state: Liveness::WaitingForInput, evidence: "idle".into() });
        assert_eq!(ordinary.text.lines().last(), prompt.text.lines().last());
    }
}

/// cas-3d12: when a task targeting protected `main` already has a live
/// `worktree_merge` verification dispatch (pending/claimed/queued/approved/rejected)
/// or merge pipeline state, WorkerIdle MERGE REQUIRED must name that state,
/// route through `factory action=worktree_merge`, and never emit manual
/// `gh pr create` or `gh pr merge` instructions. Without any dispatch/pipeline
/// state, protected `main` retains the PR route (negative control).
// app-test #[test]
pub fn cas_3d12_worker_idle_merge_alert_reports_dispatch_state_without_manual_pr_path() {
    use cas_factory::MergePipelineState;
    use cas_types::{VerificationDispatchState, VerificationStatus};

    fn backtick_commands(text: &str) -> Vec<Vec<&str>> {
        text.split('`')
            .skip(1)
            .step_by(2)
            .map(|cmd| cmd.split_whitespace().collect())
            .collect()
    }
    let has_gh_pr_op = |text: &str, op: &str| {
        backtick_commands(text)
            .iter()
            .any(|words| matches!(words.as_slice(), ["gh", "pr", sub, ..] if *sub == op))
    };
    let has_action_arg = |text: &str, arg: &str| {
        backtick_commands(text)
            .iter()
            .any(|words| words.contains(&arg))
    };

    let cases: &[(&str, Option<MergePipelineState>, &[&str], &[&str], bool)] = &[
        (
            "queued_on_verdict",
            Some(MergePipelineState::VerificationDispatchActive {
                dispatch_id: "vdispatch-queued".into(),
                state: VerificationDispatchState::Pending,
                queued_on_verdict: true,
            }),
            &["queued_on_verdict", "pending", "vdispatch-queued"],
            &["action=worktree_merge"],
            false,
        ),
        (
            "claimed_active",
            Some(MergePipelineState::VerificationDispatchActive {
                dispatch_id: "vdispatch-claimed".into(),
                state: VerificationDispatchState::Claimed,
                queued_on_verdict: false,
            }),
            &["claimed", "vdispatch-claimed"],
            &["action=worktree_merge"],
            false,
        ),
        (
            "approved_dispatch",
            Some(MergePipelineState::VerificationDispatchResolved {
                dispatch_id: "vdispatch-approved".into(),
                verdict: Some(VerificationStatus::Approved),
            }),
            &["approved", "vdispatch-approved"],
            &["action=worktree_merge"],
            false,
        ),
        (
            "rejected_dispatch",
            Some(MergePipelineState::VerificationDispatchResolved {
                dispatch_id: "vdispatch-rejected".into(),
                verdict: Some(VerificationStatus::Rejected),
            }),
            &["rejected", "vdispatch-rejected"],
            &["action=request_changes", "action=worktree_merge"],
            false,
        ),
        (
            "preparing_pipeline",
            Some(MergePipelineState::MergeInFlight {
                state: "preparing".into(),
                detail: Some("receipt 191bec72".into()),
            }),
            &["preparing", "191bec72"],
            &["action=worktree_merge"],
            false,
        ),
        (
            "no_dispatch_control",
            None,
            &[],
            &[],
            true,
        ),
    ];

    for (label, pipeline, state_tokens, action_args, expects_manual_pr) in cases {
        let lease = ActiveLeaseSummary {
            task_id: "cas-89f0".into(),
            task_title: "Protect main merge path".into(),
            task_status: TaskStatus::AwaitingMerge,
            close_rejected_reason: Some("MERGE REQUIRED".into()),
        };
        let event = DirectorEvent::WorkerIdle {
            worker: "swift-fox".into(),
            active_task: Some(lease.clone()),
        };
        let mut data = make_data(0);
        let mut summary = task_with_status("cas-89f0", Some("swift-fox"), TaskStatus::AwaitingMerge);
        summary.branch = Some("main".into());
        data.in_progress_tasks = vec![summary];
        data.agents[0].active_lease = Some(lease);
        if let Some(pipeline) = pipeline {
            data.merge_pipeline_states
                .insert("cas-89f0".into(), pipeline.clone());
        }

        let revalidated = revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None)
            .expect("parked AwaitingMerge WorkerIdle must survive revalidation");
        let prompt = generate_prompt(
            &revalidated,
            &data,
            &data,
            "supervisor",
            &default_config(),
            codex(),
            codex(),
            &HashSet::new(),
            None,
        )
        .expect("parked AwaitingMerge WorkerIdle must render a prompt");

        for token in *state_tokens {
            assert!(
                prompt.text.contains(token),
                "{label}: expected `{token}` in prompt:\n{}",
                prompt.text
            );
        }
        for arg in *action_args {
            assert!(
                has_action_arg(&prompt.text, arg),
                "{label}: expected command arg `{arg}` in prompt:\n{}",
                prompt.text
            );
        }
        assert_eq!(
            has_gh_pr_op(&prompt.text, "create"),
            *expects_manual_pr,
            "{label}: unexpected gh pr create routing:\n{}",
            prompt.text
        );
        assert_eq!(
            has_gh_pr_op(&prompt.text, "merge"),
            *expects_manual_pr,
            "{label}: unexpected gh pr merge routing:\n{}",
            prompt.text
        );
        assert!(
            !prompt.text.to_lowercase().contains("assign"),
            "{label}: AwaitingMerge prompt must not look like an assign nudge:\n{}",
            prompt.text
        );
    }
}
