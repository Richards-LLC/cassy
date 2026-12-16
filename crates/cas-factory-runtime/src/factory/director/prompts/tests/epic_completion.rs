use super::*;

// app-test #[test]
pub fn test_epic_completed_no_prompt() {
    let event = DirectorEvent::EpicCompleted {
        epic_id: "epic-456".to_string(),
    };
    let data = make_data(0);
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
        "EpicCompleted should not generate a prompt"
    );
}

// app-test #[test]
pub fn test_epic_all_subtasks_closed_has_no_branch_or_main_instructions() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "epic-456".to_string(),
        epic_title: "Test Epic".to_string(),
    };
    let data = make_data(0);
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
    let lower = prompt.text.to_lowercase();

    assert!(
        !lower.contains("cherry-pick") && !lower.contains("main"),
        "Epic completion prompt must not prescribe branch/merge/main instructions: {}",
        prompt.text
    );
}

// --- cas-9fff: epic-completion ownership routing ---

// app-test #[test]
pub fn test_9fff_route_prefers_epic_verification_owner() {
    let owner_route = route_epic_completion(
        "owner-sup",
        Some("owner-id"),
        Some("session-owner"),
        Some("owner-id"),
        false,
        false,
        true,
        false,
        true,
    );
    assert!(matches!(
        owner_route,
        EpicCompletionRoute::Deliver {
            source: EpicCompletionOwnershipSource::VerificationOwner,
            ..
        }
    ));

    let foreign = route_epic_completion(
        "other-sup",
        Some("other-id"),
        Some("session-other"),
        Some("owner-id"),
        false,
        false,
        false,
        false,
        true,
    );
    assert!(matches!(foreign, EpicCompletionRoute::Suppress { .. }));
}

// app-test #[test]
pub fn test_9fff_route_session_affinity_without_owner() {
    let route = route_epic_completion(
        "owner-sup",
        None,
        Some("session-a"),
        None,
        true, // focused
        false,
        false,
        false,
        true,
    );
    assert!(matches!(
        route,
        EpicCompletionRoute::Deliver {
            source: EpicCompletionOwnershipSource::SessionAffinity,
            ..
        }
    ));

    let foreign = route_epic_completion(
        "other-sup",
        None,
        Some("session-b"),
        None,
        false,
        false,
        false,
        false,
        true,
    );
    assert!(matches!(foreign, EpicCompletionRoute::Suppress { .. }));
}

// app-test #[test]
pub fn test_9fff_unreachable_owner_fallback_is_explicit() {
    let route = route_epic_completion(
        "fallback-sup",
        None,
        Some("session-fallback"),
        Some("dead-owner"),
        true,
        true,
        false, // owner not live
        true,  // allow fallback
        true,
    );
    match route {
        EpicCompletionRoute::Deliver {
            source: EpicCompletionOwnershipSource::UnreachableOwnerFallback,
            owner,
            ..
        } => assert_eq!(owner, "dead-owner"),
        other => panic!("expected unreachable fallback, got {other:?}"),
    }

    // Without allow_unreachable_fallback → suppress
    let suppressed = route_epic_completion(
        "fallback-sup",
        None,
        Some("session-fallback"),
        Some("dead-owner"),
        true,
        true,
        false,
        false,
        true,
    );
    assert!(matches!(suppressed, EpicCompletionRoute::Suppress { .. }));
}

// app-test #[test]
pub fn test_9fff_two_supervisors_only_owner_gets_epic_complete_prompt() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "cas-f4ef".to_string(),
        epic_title: "EPIC: food visual remediation".to_string(),
    };

    // Owner session snapshot: epic owned by owner-sup (by name)
    let mut owner_data = make_data(0);
    owner_data.epic_tasks = vec![TaskSummary {
        id: "cas-f4ef".to_string(),
        title: "EPIC: food visual remediation".to_string(),
        status: TaskStatus::Open,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some("epic/food".to_string()),
        updated_at: None,
        epic_verification_owner: Some("owner-sup".to_string()),
    }];
    owner_data.agents.push(AgentSummary {
        id: "owner-session-id".to_string(),
        name: "owner-sup".to_string(),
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
    });

    // Foreign session sees the same epic (shared DB) but different supervisor
    let foreign_data = owner_data.clone();
    let config = default_config();

    // Revalidation: only owner delivers
    let owner_event =
        revalidate_event_for_delivery_with_focus(&event, &owner_data, "owner-sup", None);
    assert!(
        owner_event.is_some(),
        "owning supervisor must receive EpicAllSubtasksClosed"
    );
    let foreign_event =
        revalidate_event_for_delivery_with_focus(&event, &foreign_data, "other-sup", None);
    assert!(
        foreign_event.is_none(),
        "non-owning concurrent supervisor must NOT receive EpicAllSubtasksClosed"
    );

    // Prompt for owner includes ownership stamp + next steps
    let owner_prompt = generate_prompt(
        &event,
        &owner_data,
        &owner_data,
        "owner-sup",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("owner should get a prompt");
    assert_eq!(owner_prompt.target, "owner-sup");

    // Prompt for foreign supervisor is suppressed
    let foreign_prompt = generate_prompt(
        &event,
        &foreign_data,
        &foreign_data,
        "other-sup",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    );
    assert!(
        foreign_prompt.is_none(),
        "foreign supervisor must not get epic-complete prompt"
    );
}


fn cas06ca_epic_summary(status: TaskStatus) -> TaskSummary {
    TaskSummary {
        id: "cas-epic".to_string(),
        title: "Epic completion currency".to_string(),
        status,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some("epic/currency".to_string()),
        updated_at: None,
        epic_verification_owner: Some("supervisor".to_string()),
    }
}

fn cas06ca_reopened_subtask() -> TaskSummary {
    TaskSummary {
        id: "cas-child".to_string(),
        title: "Reopened work".to_string(),
        status: TaskStatus::Open,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Bug,
        epic: Some("cas-epic".to_string()),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

// app-test #[test]
pub fn cas06ca_epic_completion_revalidation_uses_authoritative_current_state() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "cas-epic".to_string(),
        epic_title: "Epic completion currency".to_string(),
    };

    let mut current = make_data(0);
    current.epic_tasks = vec![cas06ca_epic_summary(TaskStatus::InProgress)];
    assert!(
        revalidate_event_for_delivery_with_focus(&event, &current, "supervisor", None)
            .is_some(),
        "a still-open epic with no active subtasks remains actionable"
    );

    let mut closed = current.clone();
    closed.epic_tasks[0].status = TaskStatus::Closed;
    assert!(
        revalidate_event_for_delivery_with_focus(&event, &closed, "supervisor", None).is_none(),
        "an epic closed after detection must suppress its delayed completion prompt"
    );

    let mut reopened = current.clone();
    reopened.ready_tasks.push(cas06ca_reopened_subtask());
    assert!(
        revalidate_event_for_delivery_with_focus(&event, &reopened, "supervisor", None)
            .is_none(),
        "a newly actionable subtask makes the old all-subtasks-closed occurrence stale"
    );

    let missing = make_data(0);
    assert!(
        revalidate_event_for_delivery_with_focus(&event, &missing, "supervisor", None)
            .is_some(),
        "missing epic state is unverifiable and must deliver, never suppress"
    );
}

/// An awaiting-merge child remains non-terminal until its factory commits
/// land. Direct prompt generation must not bypass the delivery wrapper and
/// claim the epic is ready to close (GH #307).
// app-test #[test]
pub fn cas_9d40_epic_completion_template_is_suppressed_for_awaiting_merge_child() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "cas-epic".to_string(),
        epic_title: "Epic completion currency".to_string(),
    };
    let mut data = make_data(0);
    data.epic_tasks = vec![cas06ca_epic_summary(TaskStatus::InProgress)];
    let mut parked = open_task("cas-child", Some("subtle-cobra-80"));
    parked.status = TaskStatus::AwaitingMerge;
    parked.epic = Some("cas-epic".to_string());
    data.in_progress_tasks.push(parked);

    assert!(
        generate_prompt(
            &event,
            &data,
            &data,
            "supervisor",
            &default_config(),
            SupervisorCli::Grok,
            SupervisorCli::Grok,
            &HashSet::new(),
            None,
        )
        .is_none(),
        "an awaiting-merge child with unmerged work makes epic-close guidance false"
    );
}

// app-test #[test]
pub fn cas06ca_last_mile_recheck_uses_the_same_epic_identity() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "cas-epic".to_string(),
        epic_title: "Epic completion currency".to_string(),
    };
    let mut current = make_data(0);
    current.epic_tasks = vec![cas06ca_epic_summary(TaskStatus::InProgress)];
    let prompt = generate_prompt(
        &event,
        &current,
        &current,
        "supervisor",
        &default_config(),
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("current epic completion should render");

    assert!(prompt_is_still_deliverable(&prompt, &current, no_repo()));

    let mut closed = current.clone();
    closed.epic_tasks[0].status = TaskStatus::Closed;
    assert!(
        !prompt_is_still_deliverable(&prompt, &closed, no_repo()),
        "the epic id carried by the prompt must stop close-before-transport delivery"
    );

    let mut reopened = current.clone();
    reopened.ready_tasks.push(cas06ca_reopened_subtask());
    assert!(
        !prompt_is_still_deliverable(&prompt, &reopened, no_repo()),
        "the same epic id must stop delivery if a subtask reopens"
    );

    assert!(
        prompt_is_still_deliverable(&prompt, &make_data(0), no_repo()),
        "unavailable epic state must preserve the prompt"
    );
}

/// cas-6eab / GH #74, third occurrence: "all subtasks are closed → close
/// the epic" fired twice while subtasks were still being ADDED to that
/// epic. A supervisor following it verbatim would have closed a
/// half-finished epic.
///
/// Distinct from the reopened-subtask case above: these children never
/// existed when the occurrence was detected, and they arrive in every
/// non-closed status. `DirectorData` files Open/Blocked into
/// `ready_tasks` and InProgress/AwaitingMerge into
/// `in_progress_tasks`, so the last-mile check has to see all five — a
/// status landing in neither bucket would read as "no children left" and
/// let the prompt through.
// app-test #[test]
pub fn epic_complete_is_dropped_when_a_new_subtask_appears_in_any_open_status() {
    let event = DirectorEvent::EpicAllSubtasksClosed {
        epic_id: "cas-epic".to_string(),
        epic_title: "Epic completion currency".to_string(),
    };
    let mut current = make_data(0);
    current.epic_tasks = vec![cas06ca_epic_summary(TaskStatus::InProgress)];
    let prompt = generate_prompt(
        &event,
        &current,
        &current,
        "supervisor",
        &default_config(),
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("current epic completion should render");
    assert!(
        prompt_is_still_deliverable(&prompt, &current, no_repo()),
        "precondition: deliverable while every child really is closed"
    );

    for status in [
        TaskStatus::Open,
        TaskStatus::Blocked,
        TaskStatus::InProgress,
        TaskStatus::AwaitingMerge,
    ] {
        let mut with_new_child = current.clone();
        let mut child = cas06ca_reopened_subtask();
        child.id = format!("cas-new-{status}");
        child.title = "Subtask added after the occurrence".to_string();
        child.status = status;
        match status {
            TaskStatus::Open | TaskStatus::Blocked => with_new_child.ready_tasks.push(child),
            _ => with_new_child.in_progress_tasks.push(child),
        }
        assert!(
            !prompt_is_still_deliverable(&prompt, &with_new_child, no_repo()),
            "a subtask added at {status} must stop the epic-complete instruction"
        );
    }
}
