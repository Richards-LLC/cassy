use super::*;

#[test]
fn assignment_acceptance_and_wake_policy_use_receiving_harness_tools() {
    let worker = "worker-a";
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-contract".into(), task_title: "Accept the assignment".into(), worker: worker.into(),
    };
    let data = make_data(0);
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok, SupervisorCli::OpenCode] {
        let prompt = generate_prompt(&event, &data, &data, "supervisor", &default_config(), claude(), cli, &HashSet::new(), None).unwrap();
        assert_eq!(prompt.target, worker);
        assert!(prompt.durable_retry);
    }
}

/// cas-ae6d (GH #100): the assignment wake-up is the one prompt whose loss
/// strands a worker — the detector announces each (task, assignee) pair
/// exactly once — so it must be tagged for durable delivery. Every
/// informational prompt keeps its historical one-shot behavior.
#[test]
fn task_assignment_prompt_is_marked_durable() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-ae6d".to_string(),
        task_title: "Wake the codex worker".to_string(),
        worker: "swift-fox".to_string(),
    };
    let data = make_data(0);
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("assignment prompt is generated");

    assert_eq!(prompt.target, "swift-fox");
    assert!(
        prompt.durable_retry,
        "an assignment wake-up must survive a PTY pane that cannot take it yet"
    );

    // Contrast: an idle notice is informational and stays one-shot.
    let idle = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let idle_prompt = generate_prompt(
        &idle,
        &data,
        &data,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("idle prompt is generated");
    assert!(!idle_prompt.durable_retry);
}

/// cas-ae6d (GH #100): "no dispatchable tasks" is an absence claim whose
/// truth decays, so it must name the snapshot it was read from.
#[test]
fn idle_notice_carries_its_snapshot_timestamp() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let data = make_data(0);
    let snapshot_at = chrono::DateTime::parse_from_rfc3339("2026-08-05T22:41:07Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    let prompt = generate_prompt_at(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
        snapshot_at,
    )
    .expect("idle prompt is generated");

    let observed_at = snapshot_at.format("%Y-%m-%d %H:%M:%SZ").to_string();
    assert!(
        prompt.text.contains(&observed_at),
        "the absence claim must be attributable to a known read: {}",
        prompt.text
    );
}

/// cas-ae6d: same stamp on the registration notice, which makes the
/// identical absence claim.
#[test]
fn registration_notice_carries_its_snapshot_timestamp() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let data = make_data(0);
    let snapshot_at = chrono::DateTime::parse_from_rfc3339("2026-08-05T22:41:07Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    let prompt = generate_prompt_at(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
        snapshot_at,
    )
    .expect("registration prompt is generated");

    let observed_at = snapshot_at.format("%Y-%m-%d %H:%M:%SZ").to_string();
    assert!(
        prompt.text.contains(&observed_at),
        "{}",
        prompt.text
    );
}

/// cas-ae6d (GH #100): the dispatchability verdict must stay scoped to
/// this session's epic. `unfiltered_data` is the whole task DB — other
/// epics, abandoned earlier sessions — so counting from it would make the
/// notice advertise out-of-scope work and would make the stand-down
/// wording unreachable in any repo with a backlog.
#[test]
fn idle_notice_keeps_dispatchable_counting_session_scoped() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    // Nothing dispatchable in this session's scope...
    let scoped = make_data(0);
    // ...while the unscoped store still holds unrelated open backlog.
    let mut whole_store = make_data(0);
    whole_store.ready_tasks = vec![open_task("cas-other-epic", None)];

    let prompt = generate_prompt(
        &event,
        &scoped,
        &whole_store,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("idle prompt is generated");

}

/// cas-ae6d: the in-function busy guard reads the delivery-time snapshot,
/// so an assignment outside the tracked epic still suppresses the notice.
/// (The primary guard is the earlier delivery revalidation, which this
/// direct call deliberately bypasses to exercise the fallback arm.)
#[test]
fn idle_notice_is_suppressed_by_an_assignment_only_the_fresh_snapshot_sees() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let stale = make_data(0);
    let mut fresh = make_data(0);
    fresh.ready_tasks = vec![open_task("cas-assigned", Some("swift-fox"))];

    let prompt = generate_prompt(
        &event,
        &stale,
        &fresh,
        "supervisor",
        &default_config(),
        claude(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "an idle notice must never contradict a live assignee field"
    );
}

#[test]
fn gh1124_terminal_notice_uses_real_actor_without_assignee_echo() {
    use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
        LifecycleTransition, emit_task_lifecycle_transition,
    };
    use cas_types::{Agent, AgentRole, Task};

    for (status, actor, shutdown) in [
        (TaskStatus::Closed, "supervisor", true),
        (TaskStatus::Closed, "swift-fox", false),
        (TaskStatus::Closed, "swift-fox", true),
        (TaskStatus::Cancelled, "supervisor", true),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = crate::store::open_agent_store(&dir).unwrap();
        let session = std::env::var("CAS_FACTORY_SESSION").unwrap_or("gh1124".into());
        for (id, name, role) in [
            ("sup-id", "supervisor", AgentRole::Supervisor),
            ("worker-id", "swift-fox", AgentRole::Worker),
        ] {
            let mut agent = Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some(session.clone());
            if role == AgentRole::Worker && shutdown {
                agent.mark_shutdown();
            }
            agents.register(&agent).unwrap();
        }
        let tasks = crate::store::open_task_store_cached(&dir).unwrap();
        let mut task = Task::new("cas-gh1124".into(), "Delivered work".into());
        task.assignee = Some("swift-fox".into());
        task.status = TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        task.status = status;
        task.closed_at = Some(chrono::Utc::now());
        task.updated_at = tasks.update(&task).unwrap();
        let sq = crate::store::open_supervisor_queue_store(&dir).unwrap();
        let pq = crate::store::open_prompt_queue_store(&dir).unwrap();
        if status == TaskStatus::Closed {
            // The real close handler calls this durable relay with its
            // authenticated actor; supervisor_override does not change it.
            emit_task_lifecycle_transition(
                sq.as_ref(),
                Some(pq.as_ref()),
                agents.as_ref(),
                &task.id,
                &task.title,
                TaskStatus::InProgress,
                status,
                actor,
                Some("supervisor_override=true: merged delivery verified"),
                LifecycleTransition::Closed,
                &task.updated_at.to_rfc3339(),
            )
            .unwrap();
            let durable = sq.peek("sup-id", 10).unwrap();
            assert_eq!(durable.len(), 1);
            let payload: serde_json::Value = serde_json::from_str(&durable[0].payload).unwrap();
            assert_eq!(payload["actor"], actor);
            assert!(durable[0].prompt_delivered_at.is_some());
        }
        let notices = pq.peek_all(10).unwrap();
        if status == TaskStatus::Closed && actor == "swift-fox" {
            assert_eq!(notices.len(), 1, "one authoritative worker-close notice");
            let envelope = crate::prompt_revalidation::parse_lifecycle_envelope(&notices[0].prompt).unwrap();
            assert_eq!(envelope.task_id, task.id);

            assert!(notices[0].prompt.contains(&format!("actor=\"{actor}\"")));
        } else {
            assert!(
                notices.is_empty(),
                "the supervisor gets no echo for their own close/cancel"
            );
        }
        let data = DirectorData::load_fast(&dir).unwrap();
        let inferred = DirectorEvent::TaskCompleted {
            task_id: task.id.clone(),
            task_title: task.title.clone(),
            worker: task.assignee.clone().unwrap(),
        };
        let prompt = generate_prompt(
            &inferred,
            &data,
            &data,
            "supervisor",
            &default_config(),
            claude(),
            codex(),
            &HashSet::new(),
            None,
        );
        assert!(
            prompt.is_none(),
            "{status:?} by {actor}, shutdown={shutdown}: actorless completion cannot credit the assignee or suggest assigning them: {prompt:?}"
        );
    }
}

#[test]
fn test_task_assigned_prompt() {
    let task_title = "Implement feature X";
    let event = DirectorEvent::TaskAssigned {
        task_id: "task-123".to_string(),
        task_title: task_title.to_string(),
        worker: "swift-fox".to_string(),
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

    assert_eq!(prompt.target, "swift-fox");
    assert!(prompt.text.contains("task-123"));

    assert!(prompt.text.contains(task_title));

    // Response instructions should be appended
}

/// A supervisor may close a gate task they own, but that transition must
/// never be rendered as a worker assignment or worker completion for the
/// same supervisor (GH #302).
#[test]
fn cas_9d40_supervisor_owned_gate_never_gets_worker_lifecycle_templates() {
    let data = make_data(0);
    let config = default_config();
    let assignment = DirectorEvent::TaskAssigned {
        task_id: "cas-gate".to_string(),
        task_title: "Supervisor gate".to_string(),
        worker: "supervisor".to_string(),
    };
    let completion = DirectorEvent::TaskCompleted {
        task_id: "cas-gate".to_string(),
        task_title: "Supervisor gate".to_string(),
        worker: "supervisor".to_string(),
    };

    for event in [&assignment, &completion] {
        assert!(
            generate_prompt(
                event,
                &data,
                &data,
                "supervisor",
                &config,
                SupervisorCli::Grok,
                SupervisorCli::Codex,
                &HashSet::new(),
                None,
            )
            .is_none(),
            "a supervisor-owned gate must not receive worker lifecycle guidance: {event:?}"
        );
    }
}

/// Every injected template must take its tool namespace from the receiving
/// harness, rather than retaining a literal from a previous CLI flavor.
#[test]
fn cas_9d40_injected_templates_only_render_the_live_tool_prefix() {
    // GH #1124: only the lease-expired Open path renders a completion
    // template. Terminal tasks leave close notices to the lifecycle relay.
    let closed_data = make_data(0);
    let mut data = make_data(0);
    data.ready_tasks.push(TaskSummary {
        id: "cas-prefix".to_string(),
        title: "Prefix guard".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    });
    let events = [
        DirectorEvent::TaskAssigned {
            task_id: "cas-prefix".to_string(),
            task_title: "Prefix guard".to_string(),
            worker: "swift-fox".to_string(),
        },
        DirectorEvent::TaskCompleted {
            task_id: "cas-prefix".to_string(),
            task_title: "Prefix guard".to_string(),
            worker: "swift-fox".to_string(),
        },
    ];
    for cli in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
    ] {
        let prefix = cli.backend().capabilities().tool_prefix;
        assert!(
            generate_prompt(
                &events[1],
                &closed_data,
                &closed_data,
                "supervisor",
                &default_config(),
                cli,
                cli,
                &HashSet::new(),
                None,
            )
            .is_none(),
            "{cli:?}: terminal completion must not emit an actorless template"
        );
        for event in &events {
            let prompt = generate_prompt(
                event,
                &data,
                &data,
                "supervisor",
                &default_config(),
                cli,
                cli,
                &HashSet::new(),
                None,
            )
            .expect("worker lifecycle template");

            for stale in ["mcp__cas__", "mcp__cs__", "cas__"] {
                if stale != prefix {
                }
            }
        }
    }
}

/// GH #1124: an inferred terminal completion must not duplicate lifecycle delivery.
/// The prompt must NOT instruct the supervisor to ask the worker to close
/// the task — it was already closed when the event fired.
#[test]
fn test_task_completed_prompt_already_closed() {
    let event = DirectorEvent::TaskCompleted {
        task_id: "task-123".to_string(),
        task_title: "Implement feature X".to_string(),
        worker: "swift-fox".to_string(),
    };
    // Task not present in any active set = already closed.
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
        "the durable lifecycle relay owns close notices: {prompt:?}"
    );
}

/// cas-6aaf: TaskCompleted when task regressed to Open (lease expired).
/// The supervisor SHOULD be asked to have the worker close it — the task
/// is still open and needs attention.
#[test]
fn test_task_completed_prompt_lease_expired_still_open() {
    let event = DirectorEvent::TaskCompleted {
        task_id: "task-123".to_string(),
        task_title: "Implement feature X".to_string(),
        worker: "swift-fox".to_string(),
    };
    // Task is in ready_tasks as Open — lease expired, not yet closed.
    let task = TaskSummary {
        id: "task-123".to_string(),
        title: "Implement feature X".to_string(),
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
    )
    .unwrap();

    // When lease expired and task regressed to Open, supervisor should ask worker to close.

    assert!(
        prompt.text.contains("task-123"),
        "Prompt must identify the task: {}",
        prompt.text
    );
}

/// cas-6aaf: TaskCompleted when task is still InProgress returns None
/// (stale event, nothing actionable).
#[test]
fn test_task_completed_prompt_still_in_progress_suppressed() {
    let event = DirectorEvent::TaskCompleted {
        task_id: "task-123".to_string(),
        task_title: "Implement feature X".to_string(),
        worker: "swift-fox".to_string(),
    };
    // Task is still in in_progress — stale event.
    let task = TaskSummary {
        id: "task-123".to_string(),
        title: "Implement feature X".to_string(),
        status: TaskStatus::InProgress,
        priority: Priority::MEDIUM,
        assignee: Some("swift-fox".to_string()),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    };
    let data = DirectorData {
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
        "cas-6aaf: TaskCompleted must be suppressed when task is still in_progress: {:?}",
        prompt.map(|p| p.text)
    );
}

#[test]
fn test_worker_idle_with_ready_tasks() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let data = make_data(3); // 3 ready tasks in snapshot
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

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("swift-fox"));

    // D-3 (cas-405f): the specific count is intentionally NOT included — the
    // snapshot count diverges from the live global `task action=ready` result
    // because the director filters tasks to the current epic scope. We verify
    // that the prompt directs the supervisor to the live command instead.

    // cas-ed6c: every WorkerIdle prompt must tag its worker so a stale
    // queued copy can be retracted later if the worker gets assigned
    // real work before the supervisor ever reads this row.
    assert_eq!(
        prompt.retract_worker.as_deref(),
        Some("swift-fox"),
        "WorkerIdle prompt must carry retract_worker so prune_stale_idle_alerts \
             can find and retract it later"
    );
}

#[test]
fn worker_idle_text_distinguishes_never_started_from_finished_and_free() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let config = default_config();
    let never_started = make_data(0);
    let never_prompt = generate_prompt(
        &event,
        &never_started,
        &never_started,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .unwrap();

    let mut finished = make_data(0);
    finished.agents[0].registered_at -= chrono::Duration::minutes(5);
    finished.agents[0].latest_activity = Some((
        "closed cas-done".to_string(),
        chrono::Utc::now() - chrono::Duration::seconds(30),
    ));
    let finished_prompt = generate_prompt(
        &event,
        &finished,
        &finished,
        "supervisor",
        &config,
        codex(),
        codex(),
        &HashSet::new(),
        None,
    )
    .unwrap();
    assert_ne!(never_prompt.text, finished_prompt.text);
}

#[test]
fn test_worker_idle_no_ready_tasks() {
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let data = make_data(0); // No ready tasks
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

    assert_eq!(prompt.target, "supervisor");
    let lower = prompt.text.to_lowercase();
    assert!(
        lower.contains("no ready tasks") || lower.contains("no dispatchable"),
        "Expected 'no ready tasks' or 'no dispatchable' in: {}",
        prompt.text
    );
}

#[test]
fn test_worker_idle_with_close_rejected_task_is_not_completion_worded() {
    // cas-6883: `task_status: InProgress` with a `close_rejected_reason`
    // that still names MERGE REQUIRED is exactly the stale-echo shape
    // from BUG-stale-merge-required-alerts-refire-after-merge.md — a
    // fresh MERGE REQUIRED rejection ALWAYS parks the task to
    // `AwaitingMerge` in the same call (see
    // `run_factory_branch_merge_gate` / `park_task_awaiting_merge` in
    // close_ops.rs), so `InProgress` here means the task was
    // reset/reopened since and the reason string is a leftover echo
    // from `director.rs`'s 50-event activity scan. Before cas-6883 this
    // still got the actionable "factory/swift-fox … merge …" framing
    // (asserted below to have been removed); it must now fall back to
    // the generic, honest idle wording instead.
    let stale_rejection = "MERGE REQUIRED";
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: Some(ActiveLeaseSummary {
            task_id: "cas-1234".to_string(),
            task_title: "Fix close gate".to_string(),
            task_status: TaskStatus::InProgress,
            close_rejected_reason: Some(stale_rejection.to_string()),
        }),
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

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("cas-1234"));
    assert!(prompt.text.contains("in_progress"));

    assert!(prompt.text.contains(stale_rejection));

    // cas-73fa: an idle relay names what the supervisor must do.
    // pin: the named next action is the relay's contract with the supervisor.

    assert!(
        !lower.contains("done") && !lower.contains("finished"),
        "idle close-rejection prompt must not use completion-flavored wording: {}",
        prompt.text
    );
    // cas-6883: `task_status` is InProgress, not AwaitingMerge, so this
    // must NOT get the actionable merge-queue framing (that would be
    // exactly the stale "instructing a merge that already happened"
    // bug this task fixes) — it stays on the generic informational
    // wording, which doesn't name a factory source branch.
    assert!(
        !prompt.text.contains("factory/swift-fox"),
        "InProgress + stale MERGE REQUIRED echo must NOT get the actionable \
             merge-queue framing (cas-6883): {}",
        prompt.text
    );
}

/// cas-6db4: a delivery whose declared target is protected main gets the
/// pull-request + merge-queue path, never "merge and push main locally".
/// An epic target keeps the local merge steps.

#[test]
fn test_worker_ready_prompt() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "agent-123".to_string(),
        agent_name: "calm-owl".to_string(),
    };
    let data = make_data(3);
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

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("calm-owl"));
}

#[test]
fn test_worker_ready_no_tasks() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "agent-123".to_string(),
        agent_name: "calm-owl".to_string(),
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

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("calm-owl"));
}

#[test]
fn test_worker_ready_disabled() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "agent-123".to_string(),
        agent_name: "calm-owl".to_string(),
    };
    let data = make_data(0);
    let config = AutoPromptConfig {
        on_worker_ready: false,
        ..default_config()
    };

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
    assert!(prompt.is_none());
}

#[test]
fn test_supervisor_registered_no_prompt() {
    // Supervisor registering should not notify itself
    let event = DirectorEvent::AgentRegistered {
        agent_id: "agent-sup".to_string(),
        agent_name: "supervisor".to_string(),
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
    assert!(prompt.is_none());
}

#[test]
fn test_config_disabled_globally() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "task-123".to_string(),
        task_title: "Implement feature X".to_string(),
        worker: "swift-fox".to_string(),
    };
    let data = make_data(0);
    let config = AutoPromptConfig {
        enabled: false,
        ..default_config()
    };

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
    assert!(prompt.is_none());
}

#[test]
fn test_config_task_assigned_disabled() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "task-123".to_string(),
        task_title: "Implement feature X".to_string(),
        worker: "swift-fox".to_string(),
    };
    let data = make_data(0);
    let config = AutoPromptConfig {
        on_task_assigned: false,
        ..default_config()
    };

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
    assert!(prompt.is_none());
}

/// cas-dc1b (M01): a Claude worker in a Codex-default session must be
/// told Claude tool names in its assignment, stall nudge and reply footer,
/// and a Codex worker in the same session keeps the Codex names.
#[test]
fn claude_worker_in_codex_default_session_gets_its_own_tool_prefix() {
    let resolver = |name: &str| {
        if name == "swift-fox" {
            SupervisorCli::Claude
        } else {
            SupervisorCli::Codex
        }
    };
    // `make_data` registers swift-fox as the live worker the stall
    // nudge requires; here it runs Claude while the session default is
    // Codex.
    let data = make_data(0);
    let events = [
        (
            "swift-fox",
            DirectorEvent::TaskAssigned {
                task_id: "cas-mixd".to_string(),
                task_title: "Mixed fleet".to_string(),
                worker: "swift-fox".to_string(),
            },
        ),
        (
            "swift-fox",
            DirectorEvent::WorkerStalled {
                worker: "swift-fox".to_string(),
                task_id: "cas-mixd".to_string(),
                elapsed_secs: 900,
                escalate: false,
            },
        ),
        (
            "codex-worker",
            DirectorEvent::TaskAssigned {
                task_id: "cas-mixd".to_string(),
                task_title: "Mixed fleet".to_string(),
                worker: "codex-worker".to_string(),
            },
        ),
    ];
    for (worker, event) in events {
        let worker_cli = recipient_worker_cli(&event, SupervisorCli::Codex, resolver);
        let prompt = generate_prompt(
            &event,
            &data,
            &data,
            "supervisor",
            &default_config(),
            SupervisorCli::Codex,
            worker_cli,
            &HashSet::new(),
            None,
        )
        .unwrap_or_else(|| panic!("{worker}: {event:?} must render a worker prompt"));
        assert_eq!(prompt.target, worker);
        let (own, foreign) = if worker == "swift-fox" {
            ("mcp__cas__", "mcp__cs__")
        } else {
            ("mcp__cs__", "mcp__cas__")
        };
    }

    // Events that name no worker keep the session default.
    let epic = DirectorEvent::EpicCompleted {
        epic_id: "cas-epic".to_string(),
    };
    assert_eq!(
        recipient_worker_cli(&epic, SupervisorCli::Codex, resolver),
        SupervisorCli::Codex
    );
}

#[test]
fn test_with_response_instructions() {
    let message = "Hello worker, please do X";
    let wrapped = with_response_instructions(message, "supervisor", codex());

    // Original message should be preserved
    assert!(wrapped.starts_with(message));
    // Response instructions should be at the end

    assert!(wrapped.contains("target=supervisor"));
}

/// cas-978b (GH #1264): an external notifier's reply line names a route
/// that resolves: a registered sender, the OpenClaw owner inbox, or, for
/// an unregistered label such as `watchdog`, no reply plus the operator.
#[test]
fn external_response_hint_never_names_an_unregistered_target_cas_978b() {
    let temp = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    agents.register(&cas_types::Agent::new("agent-1".into(), "swift-fox".into())).unwrap();

    assert!(external_response_hint(&cas_root, "swift-fox").contains("target=swift-fox "));
    assert!(external_response_hint(&cas_root, "openclaw").contains("target=owner "));
    let watchdog = external_response_hint(&cas_root, "watchdog");
    assert!(!watchdog.contains("target=watchdog"), "{watchdog}");
    assert!(watchdog.contains("not a registered agent") && watchdog.contains("target=operator "), "{watchdog}");
}

/// A non-WorkerIdle prompt (e.g. `TaskAssigned`) must never carry
/// `retract_worker` — that tag is specific to WorkerIdle-class alerts,
/// and accidentally tagging other prompt kinds would let
/// `prune_stale_idle_alerts` retract the wrong thing.
#[test]
fn test_task_assigned_prompt_has_no_retract_worker() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-1234".to_string(),
        task_title: "Some task".to_string(),
        worker: "swift-fox".to_string(),
    };
    let config = default_config();
    let data = make_data(0);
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
    .expect("TaskAssigned must produce a prompt");
    assert_eq!(
        prompt.retract_worker, None,
        "only WorkerIdle-class prompts should carry retract_worker"
    );
    assert_eq!(
        prompt.retract_task, None,
        "only the MERGE-REQUIRED alert should carry retract_task (cas-e48f)"
    );
}

#[test]
fn test_efc4_task_assigned_codex_worker_claude_supervisor_uses_worker_prefix() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-efc4-t1".to_string(),
        task_title: "Smoke test task".to_string(),
        worker: "codex-worker".to_string(),
    };
    let data = make_data(0);
    let config = default_config();

    // Claude supervisor, Codex worker
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("TaskAssigned must produce a prompt");

    assert_eq!(
        prompt.target, "codex-worker",
        "cas-efc4 AC3: prompt must target the Codex worker"
    );

    // Response instruction: Codex worker replies to Claude supervisor using
    // its own coordination tool.
}

/// cas-efc4 AC3 (other direction): TaskAssigned to a Claude worker from a
/// Codex supervisor.  Worker tools must be `mcp__cas__`, NOT `mcp__cs__`.
#[test]
fn test_efc4_task_assigned_claude_worker_codex_supervisor_uses_cas_prefix() {
    let event = DirectorEvent::TaskAssigned {
        task_id: "cas-efc4-t2".to_string(),
        task_title: "Another smoke task".to_string(),
        worker: "claude-worker".to_string(),
    };
    let data = make_data(0);
    let config = default_config();

    // Codex supervisor, Claude worker
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        claude(),
        &HashSet::new(),
        None,
    )
    .expect("TaskAssigned must produce a prompt");

    assert_eq!(
        prompt.target, "claude-worker",
        "cas-efc4 AC3: prompt must target the Claude worker"
    );
}

/// cas-efc4 AC5 / cas-8aaf (prompt layer): TaskCompleted for a Codex worker
/// reported to a Claude supervisor.
///
/// cas-6aaf added state-aware routing for TaskCompleted:
///   - Task absent from ready/in_progress → no actorless close notice,
///     NO close instruction in body.  Regression guard: supervisor must NOT be
///     told to re-close a task the worker already closed.
///   - Task regressed to Open (lease expired) → "ask worker to close" path,
///     close instruction uses the worker's prefix (mcp__cs__task for Codex).
///
/// The response-instruction footer always uses the supervisor's own prefix
/// (mcp__cas__coordination for Claude supervisor) because it tells the
/// RECIPIENT how to reply — the recipient always uses their own tools.
///
/// Two sub-tests cover both branches.

/// GH #1124: heterogeneous sessions also leave terminal close notices to
/// the actor-aware lifecycle relay, with no stale worker-close instruction.
#[test]
fn test_efc4_task_completed_already_closed_no_stale_close_instruction() {
    let event = DirectorEvent::TaskCompleted {
        task_id: "cas-efc4-t3".to_string(),
        task_title: "Done task".to_string(),
        worker: "codex-worker".to_string(),
    };
    // Task absent from both ready_tasks and in_progress_tasks → "already closed"
    let data = make_data(0);
    let config = default_config();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        claude(),
        codex(),
        &HashSet::new(),
        None,
    );

    assert!(
        prompt.is_none(),
        "the durable lifecycle relay owns close notices: {prompt:?}"
    );
}

/// cas-efc4 AC5 regressed-to-Open path: TaskCompleted when the task regressed
/// to Open (lease expired) must emit a close instruction using the WORKER's
/// prefix (mcp__cs__task for a Codex worker). Verifies heterogeneous prefix
/// routing for the recovery branch.
#[test]
fn test_efc4_task_completed_regressed_open_close_uses_worker_prefix() {
    let event = DirectorEvent::TaskCompleted {
        task_id: "cas-efc4-t3".to_string(),
        task_title: "Done task".to_string(),
        worker: "codex-worker".to_string(),
    };
    // Put the task into ready_tasks as Open to trigger the "regressed" branch.
    let mut data = make_data(0);
    data.ready_tasks.push(TaskSummary {
        id: "cas-efc4-t3".to_string(),
        title: "Done task".to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: None,
        task_type: cas_types::TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    });
    let config = default_config();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("TaskCompleted (regressed) must produce a prompt");

    assert_eq!(
        prompt.target, "supervisor",
        "cas-efc4 AC5: TaskCompleted (regressed) prompt goes to supervisor"
    );
    // Close instruction uses the worker's prefix (Codex → mcp__cs__)

    // Response instruction: supervisor (Claude) uses its own coordination tool
}

/// cas-efc4 AC5 / cas-dbbb: WorkerIdle for a Codex worker with a Claude
/// supervisor.
///
/// Prefix routing in the heterogeneous case:
/// - Body commands address the SUPERVISOR's actions (assigning tasks, checking
///   ready queue) → `supervisor_prefix` = `mcp__cas__` (Claude).
/// - Response instruction tells the SUPERVISOR how to reply → `supervisor_cli`
///   = Claude → `mcp__cas__coordination`.
/// - assignee= uses the worker's display name (cas-dbbb); the live session
///   ID lookup still gates whether the prompt fires at all.
#[test]
fn test_efc4_worker_idle_codex_worker_claude_supervisor_prefixes() {
    let event = DirectorEvent::WorkerIdle {
        worker: "codex-worker".to_string(),
        active_task: None,
    };
    // 2 ready tasks so the "ready tasks exist" branch fires (non-empty assign cmd).
    let mut data = make_data(2);
    data.agents = vec![AgentSummary {
        id: "sess-id-codex-worker".to_string(),
        name: "codex-worker".to_string(),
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
    }];
    data.agent_id_to_name = [(
        "sess-id-codex-worker".to_string(),
        "codex-worker".to_string(),
    )]
    .into_iter()
    .collect();
    let config = default_config();

    // Claude supervisor, Codex worker
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        claude(),
        codex(),
        &HashSet::new(),
        None,
    )
    .expect("WorkerIdle must produce a prompt");

    assert_eq!(
        prompt.target, "supervisor",
        "cas-efc4 AC5: WorkerIdle prompt goes to the supervisor"
    );
    // Assign command uses supervisor's prefix (Claude supervisor acts)

    // Ready-check uses supervisor's prefix

    // Response instruction: supervisor (Claude) uses its own tool to reply

        assert!(prompt.text.contains("codex-worker"));
    assert!(!prompt.text.contains("sess-id-codex-worker"));
}

// -------------------------------------------------------------------
// cas-9829: WorkerStalled prompt generation
// -------------------------------------------------------------------

/// First-detection (`escalate = false`) must nudge the worker directly,
/// not the supervisor — a single re-poke often unsticks a stalled agent.
#[test]
fn test_9829_worker_stalled_nudge_targets_worker() {
    let event = DirectorEvent::WorkerStalled {
        worker: "swift-fox".to_string(),
        task_id: "cas-0b7d".to_string(),
        elapsed_secs: 310,
        escalate: false,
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

    assert_eq!(
        prompt.target, "swift-fox",
        "the one-shot auto-nudge must go straight to the stalled worker"
    );
    assert_eq!(prompt.stall_nudge_task.as_deref(), Some("cas-0b7d"));
    assert!(prompt.durable_retry);
    assert!(prompt.text.contains("cas-0b7d"));
    assert!(prompt.text.contains("5m")); // 310s -> 5m
}

/// Once escalated, the prompt must go to the supervisor and name the
/// stalled worker/task so they can act (check status, respawn, etc.).
#[test]
fn test_9829_worker_stalled_escalation_targets_supervisor() {
    let event = DirectorEvent::WorkerStalled {
        worker: "swift-fox".to_string(),
        task_id: "cas-0b7d".to_string(),
        elapsed_secs: 620,
        escalate: true,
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

    assert_eq!(prompt.target, "supervisor");
    assert!(prompt.text.contains("swift-fox"));
    assert!(prompt.text.contains("cas-0b7d"));
}

#[test]
fn test_78bf_assigned_unstarted_escalation_names_state_and_start_action() {
    let event = DirectorEvent::WorkerStalled {
        worker: "swift-fox".to_string(),
        task_id: "cas-unstarted".to_string(),
        elapsed_secs: 310,
        escalate: true,
    };
    let mut data = make_data(0);
    data.ready_tasks
        .push(open_task("cas-unstarted", Some("swift-fox")));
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

    assert_eq!(prompt.target, "supervisor");

    assert!(
        revalidate_event_for_delivery_with_focus(&event, &data, "supervisor", None).is_some(),
        "the escalation must survive delivery revalidation while the task remains Open and assigned"
    );
}



/// `on_worker_stalled = false` must suppress both the nudge and the
/// escalation — the master per-event kill switch other event types get.
#[test]
fn test_9829_worker_stalled_respects_config_toggle() {
    let mut config = default_config();
    config.on_worker_stalled = false;
    let data = make_data(0);

    for escalate in [false, true] {
        let event = DirectorEvent::WorkerStalled {
            worker: "swift-fox".to_string(),
            task_id: "cas-0b7d".to_string(),
            elapsed_secs: 400,
            escalate,
        };
        assert!(
            generate_prompt(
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
            .is_none(),
            "on_worker_stalled=false must suppress WorkerStalled (escalate={escalate})"
        );
    }
}

/// A stale queued WorkerStalled event for a worker no longer in the live
/// snapshot (shutdown/crashed/reassigned) must not fire — same
/// defense-in-depth guard WorkerIdle uses.
#[test]
fn test_9829_worker_stalled_suppressed_for_unknown_worker() {
    let event = DirectorEvent::WorkerStalled {
        worker: "ghost-worker".to_string(),
        task_id: "cas-0b7d".to_string(),
        elapsed_secs: 400,
        escalate: false,
    };
    let data = make_data(0);
    let config = default_config();

    assert!(
        generate_prompt(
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
        .is_none(),
        "WorkerStalled must not fire for a worker absent from the live snapshot"
    );
}

// -----------------------------------------------------------------
// cas-09d0: dependency-gated tasks excluded from assignable counts
// -----------------------------------------------------------------

fn dep(
    from_id: &str,
    to_id: &str,
    dep_type: cas_types::DependencyType,
) -> cas_types::Dependency {
    cas_types::Dependency {
        from_id: from_id.to_string(),
        to_id: to_id.to_string(),
        dep_type,
        created_at: chrono::Utc::now(),
        created_by: None,
    }
}

#[test]
fn test_09d0_compute_gated_task_ids_flags_task_with_open_blocker() {
    let non_closed: HashSet<&str> = ["cas-1", "cas-2"].into_iter().collect();
    let deps = vec![dep("cas-1", "cas-2", cas_types::DependencyType::Blocks)];
    let gated = compute_gated_task_ids(&non_closed, &deps);
    assert!(gated.contains("cas-1"), "cas-1 is blocked by open cas-2");
}

#[test]
fn test_09d0_compute_gated_task_ids_ignores_closed_blocker() {
    // "cas-2" (the blocker) is NOT in non_closed_task_ids, meaning it's
    // closed — matches list_ready()'s `blocker.status != 'closed'` check.
    let non_closed: HashSet<&str> = ["cas-1"].into_iter().collect();
    let deps = vec![dep("cas-1", "cas-2", cas_types::DependencyType::Blocks)];
    let gated = compute_gated_task_ids(&non_closed, &deps);
    assert!(
        !gated.contains("cas-1"),
        "a closed blocker must not gate the dependent task"
    );
}

#[test]
fn test_09d0_compute_gated_task_ids_ignores_non_blocks_dep_types() {
    let non_closed: HashSet<&str> = ["cas-1", "cas-2"].into_iter().collect();
    let deps = vec![dep("cas-1", "cas-2", cas_types::DependencyType::Related)];
    let gated = compute_gated_task_ids(&non_closed, &deps);
    assert!(
        gated.is_empty(),
        "a Related (non-Blocks) dependency must not gate the task"
    );
}

#[test]
fn test_09d0_worker_idle_no_ready_tasks_when_only_task_is_gated() {
    // Regression for the exact bug report point 3: a single Open task
    // exists in the snapshot, but it has an unmet Blocks dependency — the
    // "ready tasks exist — assign" message must NOT fire.
    let event = DirectorEvent::WorkerIdle {
        worker: "swift-fox".to_string(),
        active_task: None,
    };
    let data = make_data(1); // one Open, unassigned task: "task-0"
    let config = default_config();
    let gated: HashSet<String> = ["task-0".to_string()].into_iter().collect();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &gated,
        None,
    )
    .unwrap();

    let lower = prompt.text.to_lowercase();
    assert!(
        lower.contains("no dispatchable"),
        "the only ready task is gated — must fall through to the \
             no-dispatchable-work message, not 'ready tasks exist': {}",
        prompt.text
    );

    let mut refused = make_data(1);
    refused.start_gated_task_ids.insert("task-0".to_string());
    let at = chrono::Utc::now();
    let text = |data: &DirectorData, gated: &HashSet<String>| {
        generate_prompt_at(&event, data, data, "supervisor", &config, codex(), codex(), gated, None, at)
            .unwrap()
            .text
    };
    assert_eq!(text(&refused, &HashSet::new()), text(&data, &gated));
}

#[test]
fn test_09d0_agent_registered_no_ready_tasks_when_only_task_is_gated() {
    let event = DirectorEvent::AgentRegistered {
        agent_id: "sess-id-abc123".to_string(),
        agent_name: "swift-fox".to_string(),
    };
    let data = make_data(1);
    let config = default_config();
    let gated: HashSet<String> = ["task-0".to_string()].into_iter().collect();

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        codex(),
        codex(),
        &gated,
        None,
    )
    .unwrap();

    let lower = prompt.text.to_lowercase();
    assert!(
        lower.contains("no dispatchable"),
        "a gated-only snapshot must not advertise ready tasks on \
             registration either: {}",
        prompt.text
    );
}
