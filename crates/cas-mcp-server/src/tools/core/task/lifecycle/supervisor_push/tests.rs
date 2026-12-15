use super::*;
use crate::test_env_guard::TestEnvGuard;
use cas_store::{
    PromptQueueStore, SpawnQueueStore, SqliteAgentStore, SqlitePromptQueueStore,
    SqliteSpawnQueueStore, SqliteSupervisorQueueStore, SupervisorQueueStore, TaskStore,
};
use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};
use tempfile::TempDir;

// cas-acb4: `CAS_FACTORY_SESSION` mutations here go through `TestEnvGuard`,
// which owns the same process-wide lock the old local `env_lock()` helper
// took AND restores every variable on drop, including during unwind. Do not
// reintroduce a bare lock + manual save/restore pair: a panic between the
// set and the restore leaked the session into every later test in this
// binary, and the tests that then failed were in unrelated modules.

#[test]
fn transition_key_includes_session_and_occurrence() {
    let a = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("sess-a"),
        LifecycleTransition::Closed,
        "occ-1",
    );
    let b = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("sess-b"),
        LifecycleTransition::Closed,
        "occ-1",
    );
    let c = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("sess-a"),
        LifecycleTransition::Closed,
        "occ-2",
    );
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert!(a.contains("sess-a"));
    assert!(a.contains("occ-1"));
}

#[test]
fn transition_key_stable_for_same_occurrence() {
    let a = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("s"),
        LifecycleTransition::Closed,
        "t1",
    );
    let b = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("s"),
        LifecycleTransition::Closed,
        "t1",
    );
    assert_eq!(a, b);
}

#[test]
fn two_start_cycles_get_distinct_keys() {
    let start1 = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("s"),
        LifecycleTransition::Closed,
        "t-start-1",
    );
    let start2 = transition_key(
        "cas-1",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        Some("s"),
        LifecycleTransition::Closed,
        "t-start-2",
    );
    assert_ne!(start1, start2);
}

#[test]
fn event_types_are_stable_strings() {
    assert_eq!(LifecycleTransition::Blocked.as_event_type(), "task_blocked");
    assert_eq!(
        LifecycleTransition::CloseRejected.as_event_type(),
        "task_close_rejected"
    );
    assert_eq!(
        LifecycleTransition::AwaitingMerge.as_event_type(),
        "task_awaiting_merge"
    );
    assert_eq!(LifecycleTransition::Closed.as_event_type(), "task_closed");
}

/// cas-f02b (GH #101): the transitions that park a worker behind supervisor
/// action are exactly the ones marked as action wakes by the producer.
#[test]
fn only_parked_transitions_use_the_action_wake_marker() {
    assert!(LifecycleTransition::AwaitingMerge.wakes_idle_supervisor());
    assert!(LifecycleTransition::CloseRejected.wakes_idle_supervisor());
    assert!(LifecycleTransition::Blocked.wakes_idle_supervisor());
    assert!(!LifecycleTransition::Closed.wakes_idle_supervisor());
}

/// cas-f02b: wake eligibility travels on the row's `source`, so the daemon
/// never has to sniff prompt text — and a row replayed by the outbox drain
/// carries the same eligibility as the original.
#[test]
fn lifecycle_prompt_source_encodes_wake_eligibility() {
    let wake = lifecycle_prompt_source(LifecycleTransition::AwaitingMerge, 7);
    assert_eq!(wake, "lifecycle-wake:7");
    assert!(is_lifecycle_wake_source(&wake));

    let fyi = lifecycle_prompt_source(LifecycleTransition::Closed, 7);
    assert_eq!(fyi, "lifecycle:7");
    assert!(!is_lifecycle_wake_source(&fyi));
    // The non-waking form must not be a prefix-match false positive.
    assert!(!is_lifecycle_wake_source("lifecycle:70"));
}

#[test]
fn auto_unblock_wakes_fresh_idle_assignee_once_and_records_note() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-wake")]);
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let mut worker = agent_in_session(
        "worker-auto-id",
        "quiet-worker",
        AgentRole::Worker,
        "sess-auto-wake",
    );
    worker.status = AgentStatus::Idle;
    agents.register(&worker).unwrap();

    let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    task_store.init().unwrap();
    let mut task = Task::new("cas-auto-wake".into(), "Wake me after blocker close".into());
    task.status = TaskStatus::Blocked;
    task.assignee = Some("quiet-worker".into());
    task_store.add(&task).unwrap();

    let result = queue_auto_unblock_worker_wake(
        temp.path(),
        &task,
        "cas-blocker",
        "unblock-occurrence-1",
    )
    .unwrap();
    assert!(matches!(result, AutoUnblockWakeResult::Queued { .. }));

    // A repeated attempt represents a replay of the same unblock event;
    // the idempotent queue row is the only prompt.
    queue_auto_unblock_worker_wake(temp.path(), &task, "cas-blocker", "unblock-occurrence-1")
        .unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source, "supervisor");
    assert_eq!(rows[0].target, "quiet-worker");
    assert!(!rows[0].urgent);
    assert_eq!(
        rows[0].prompt,
        "Task cas-auto-wake is now unblocked (blocker cas-blocker closed): run task start id=cas-auto-wake"
    );
    assert!(
        task_store
            .get("cas-auto-wake")
            .unwrap()
            .notes
            .contains("Auto-unblock wake queued for worker 'quiet-worker'")
    );
}

#[test]
fn merged_worker_notices_wait_for_next_turn_without_a_wake() {
    use cas_store::HookDrain;
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-merge-notices")]);
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents.register(&agent_in_session(
        "merge-worker-id", "merge-worker", AgentRole::Worker, "sess-merge-notices",
    )).unwrap();
    let mut task = Task::new("cas-merge-notice".into(), "merged delivery".into());
    task.assignee = Some("merge-worker".into());
    let parked = queue_merged_lane_parked_notice(temp.path(), &task, "delivery-tip", "merge-tip")
        .unwrap().unwrap();
    let closed = queue_cassy_merge_close_notice(temp.path(), &task, "merge-tip").unwrap().unwrap();
    assert_eq!(queue_cassy_merge_close_notice(temp.path(), &task, "merge-tip").unwrap(), Some(closed));
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    assert!(queue.peek_for_targets(&["merge-worker"], Some("sess-merge-notices"), 10).unwrap().is_empty(),
        "merged/parked facts must never reach worker wake transport");
    assert!(queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
        HookDrain::Unseen, 10, 10000).unwrap().rows.is_empty());
    let digest = queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
        HookDrain::NoticeDigest, 10, 0).unwrap().rows;
    assert!(digest.is_empty());
    let named = queue.poll_named_for_recipient("merge-worker", Some("sess-merge-notices"), &[parked, closed]).unwrap();
    assert_eq!(named.iter().map(|row| row.id).collect::<Vec<_>>(), vec![parked, closed]);
    let parked_notice = named.iter().find(|row| row.id == parked).unwrap();
    // pin: the worker reading this notice must distinguish cached-ref provenance from a live push receipt.
    assert!(parked_notice.prompt.contains("cached origin refs") && !parked_notice.prompt.contains("your pushed tip"),
        "the notice must name the cached publication evidence: {}", parked_notice.prompt);
    for row in &named {
        assert!(row.prompt.contains(&task.id) && row.prompt.contains("merge-tip"),
            "the next turn must retain task and merge evidence");
    }
    assert!(queue.surface_for_recipient_within_budget("merge-worker", Some("sess-merge-notices"),
        HookDrain::NoticeDigest, 10, 0).unwrap().rows.is_empty(), "digest is shown once");
    let rejected = queue_rejected_merge_reopen_notice(temp.path(), &task, "verdict", "fix the regression")
        .unwrap().unwrap();
    assert_eq!(queue.peek_for_targets(&["merge-worker"], Some("sess-merge-notices"), 10).unwrap()
        .iter().map(|row| row.id).collect::<Vec<_>>(), vec![rejected], "findings still wake the worker");
}

#[tokio::test]
async fn approved_no_delivery_alert_explains_held_auto_close_cas_26d0() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-held"), ("CAS_AGENT_ROLE", "supervisor")]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let agents = crate::store::open_agent_store(root).unwrap();
    for (id, role) in [("sup", AgentRole::Supervisor), ("worker", AgentRole::Worker)] {
        agents.register(&agent_in_session(id, id, role, "sess-held")).unwrap();
    }
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let mut task = Task::new("cas-held-842d".into(), "Held no-delivery close".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch(root, &task.id, "worker", "sup",
        Utc::now() + chrono::Duration::minutes(10)).unwrap();
    task.status = TaskStatus::Blocked;
    task.pending_verification = true;
    task.notes = format!("[{}] 🚫 BLOCKER {}", Utc::now().format("%Y-%m-%d %H:%M"),
        crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id));
    task.deliverables.no_delivery_close_intent = Some(cas_types::NoDeliveryCloseIntent {
        dispatch_id:dispatch.id.clone(), reason:"No source change".into(), assignee:Some("previous-worker".into()), no_code_proof: None,
    });
    tasks.update(&task).unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.set_agent_id_for_testing("sup".into());
    let response = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(
        serde_json::from_value(json!({"task_id":task.id, "dispatch_id":dispatch.id,
            "status":"approved", "summary":"No delivery reviewed"})).unwrap())).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Blocked);
    let current = cas_store::get_verification_dispatch(root, &dispatch.id).unwrap();
    reconcile_blocked_task_alert(root, &task.id, current.resolved_at.unwrap() + chrono::Duration::minutes(5)).unwrap();
    let rows = crate::store::open_prompt_queue_store(root).unwrap().peek_all(50).unwrap();
    let alerts = rows.iter().filter(|row| row.source.starts_with(LIFECYCLE_WAKE_SOURCE_PREFIX)).collect::<Vec<_>>();
    assert_eq!(alerts.len(), 1, "{rows:?}");
    // pin: no-delivery approval finishes close automatically; a hold requires supervisor repair, never a worker retry.
    assert!(alerts[0].prompt.contains("no-delivery") && !alerts[0].prompt.contains("worker has not retried close"),
        "held auto-close must name the action its supervisor owns: {}", alerts[0].prompt);
    // GH #2383: the alert relays the exact gate the held close recorded.
    let notes = tasks.get(&task.id).unwrap().notes;
    let gate = super::super::merge_close::no_delivery_close_hold(&notes, &dispatch.id).expect("held close records its gate");
    assert!(alerts[0].prompt.contains(gate), "{}", alerts[0].prompt);
}

#[test]
fn approved_verification_recovery_keeps_owner_and_independent_holds_cas_abb0() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "foreign-session")]);
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let mut owner = agent_in_session("owner-id", "owner", AgentRole::Supervisor, "owner-session");
    owner.metadata.insert("supervisor_cli".into(), "codex".into());
    let foreign = agent_in_session("foreign-id", "foreign", AgentRole::Supervisor, "foreign-session");
    agents.register(&owner).unwrap();
    agents.register(&foreign).unwrap();
    let tasks = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let mut expected = 0;
    for (name, status, verification_wait, eligible) in [
        ("working", TaskStatus::InProgress, false, true),
        ("parked", TaskStatus::AwaitingMerge, false, true),
        ("waiting", TaskStatus::Blocked, true, true),
        ("held", TaskStatus::Blocked, false, false),
        ("closed", TaskStatus::Closed, false, false),
        ("open", TaskStatus::Open, false, false),
    ] {
        let mut task = Task::new(format!("cas-recovery-{name}"), "Approved no-code task".into());
        task.status = status;
        task.assignee = Some("retired-worker".into());
        let dispatch = cas_store::create_verification_dispatch(
            temp.path(), &task.id, "retired-worker", &owner.id,
            chrono::Utc::now() + chrono::Duration::minutes(10),
        ).unwrap();
        if status == TaskStatus::Blocked {
            let blocker = if verification_wait {
                crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id)
            } else {
                "Waiting on the operator's scope decision".into()
            };
            task.notes = format!("[{}] 🚫 BLOCKER {blocker}", dispatch.requested_at.format("%Y-%m-%d %H:%M"));
        }
        tasks.add(&task).unwrap();
        let first = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
        let retry = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
        assert_eq!(first, retry, "{name}: recovery replay must be idempotent");
        assert_eq!(matches!(first, ApprovedCloseRecovery::Queued), eligible, "{name}");
        expected += usize::from(eligible);
        let rows = queue.peek_all(20).unwrap();
        assert_eq!(rows.len(), expected, "{name}");
        assert!(rows.iter().all(|row| row.target == owner.name
            && row.factory_session.as_deref() == Some("owner-session")), "{rows:?}");
        // pin: recovery commands must use the actual recipient's registered harness alias.
        assert!(rows.iter().all(|row| row.prompt.contains("mcp__cs__task action=close")), "{rows:?}");
        assert_eq!(tasks.get(&task.id).unwrap().status, status, "routing cannot lift holds");
    }
}

#[test]
fn auto_unblock_without_assignee_does_not_queue_a_message() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-none")]);
    let temp = TempDir::new().unwrap();
    let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    task_store.init().unwrap();
    let mut task = Task::new("cas-auto-none".into(), "No worker yet".into());
    task.status = TaskStatus::Blocked;
    task_store.add(&task).unwrap();

    let result = queue_auto_unblock_worker_wake(
        temp.path(),
        &task,
        "cas-blocker",
        "unblock-occurrence-none",
    )
    .unwrap();
    assert!(matches!(result, AutoUnblockWakeResult::Skipped { .. }));
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    assert_eq!(queue.pending_count().unwrap(), 0);
    assert!(task_store.get("cas-auto-none").unwrap().notes.contains(
        "Auto-unblock wake skipped: no live assignee or matching pre-assignment receipt"
    ));
}

#[test]
fn auto_unblock_stale_assignee_does_not_queue_a_message_and_records_note() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-stale")]);
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let mut worker = agent_in_session(
        "worker-stale-id",
        "stale-worker",
        AgentRole::Worker,
        "sess-auto-stale",
    );
    worker.status = AgentStatus::Idle;
    worker.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(301);
    agents.register(&worker).unwrap();

    let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    task_store.init().unwrap();
    let mut task = Task::new("cas-auto-stale".into(), "Stale worker".into());
    task.status = TaskStatus::Blocked;
    task.assignee = Some("stale-worker".into());
    task_store.add(&task).unwrap();

    let result = queue_auto_unblock_worker_wake(
        temp.path(),
        &task,
        "cas-blocker",
        "unblock-occurrence-stale",
    )
    .unwrap();
    assert!(matches!(result, AutoUnblockWakeResult::Skipped { .. }));
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    assert_eq!(queue.pending_count().unwrap(), 0);
    let notes = task_store.get("cas-auto-stale").unwrap().notes;
    assert!(
        notes.contains("stale-worker")
            && notes.contains("no registered worker with a fresh heartbeat")
    );
}

#[test]
fn auto_unblock_uses_named_spawn_receipt_when_task_is_unassigned() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-auto-preassign")]);
    let temp = TempDir::new().unwrap();
    let task_store = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    task_store.init().unwrap();
    let mut task = Task::new("cas-auto-preassign".into(), "Spawn receipt target".into());
    task.status = TaskStatus::Blocked;
    task_store.add(&task).unwrap();

    let spawn_queue = SqliteSpawnQueueStore::open(temp.path()).unwrap();
    spawn_queue.init().unwrap();
    spawn_queue
        .enqueue_spawn(
            1,
            &["spawned-worker".into()],
            false,
            None,
            Some("sess-auto-preassign"),
            Some("cas-auto-preassign"),
        )
        .unwrap();

    let result = queue_auto_unblock_worker_wake(
        temp.path(),
        &task,
        "cas-blocker",
        "unblock-occurrence-preassign",
    )
    .unwrap();
    assert!(matches!(result, AutoUnblockWakeResult::Queued { .. }));
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, "spawned-worker");
}

/// cas-f02b end to end: parking a task as AwaitingMerge enqueues a
/// supervisor-targeted prompt row that the dispatch layer will recognise
/// as a wake — the push the factory prompt promises, instead of a file
/// write nobody is polling.
#[test]
fn awaiting_merge_push_enqueues_a_wake_eligible_supervisor_row() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-wake")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-wake",
            "cosmic-bear-43",
            AgentRole::Supervisor,
            "sess-wake",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();
    let occurrence = chrono::Utc::now().to_rfc3339();

    let result = emit_task_lifecycle_transition_with_branch_tip(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-f02b",
        "MERGE REQUIRED close rejections never reach the supervisor",
        TaskStatus::InProgress,
        TaskStatus::AwaitingMerge,
        "swift-fox",
        Some("MERGE REQUIRED"),
        LifecycleTransition::AwaitingMerge,
        &occurrence,
        Some("old-tip"),
    )
    .expect("awaiting_merge push succeeds");
    assert!(matches!(result, LifecyclePushResult::Enqueued { .. }));

    let rows = pq.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1, "exactly one supervisor push");
    assert_eq!(rows[0].target, "cosmic-bear-43");
    assert!(
        is_lifecycle_wake_source(&rows[0].source),
        "the dispatch layer must be able to tell this apart from ordinary \
         supervisor-addressed traffic: source={}",
        rows[0].source
    );
    assert_eq!(rows[0].priority, NotificationPriority::High);
    assert!(
        rows[0].prompt.contains("task_awaiting_merge") && rows[0].prompt.contains("cas-f02b"),
        "body must self-identify as a lifecycle signal (it is injected into \
         the supervisor pane, so it can never read as operator input): {}",
        rows[0].prompt
    );
    assert!(rows[0].prompt.contains("branch_tip=\"old-tip\""));
    assert_eq!(
        crate::prompt_revalidation::parse_lifecycle_envelope(&rows[0].prompt)
            .and_then(|envelope| envelope.branch_tip),
        Some("old-tip".to_string())
    );
}

#[test]
fn failure_message_never_claims_task_op_retry_is_safe() {
    let msg = lifecycle_push_failure_message(
        "cas-x",
        TaskStatus::InProgress,
        LifecycleTransition::Closed,
        "key",
        "prompt failed",
    );
    assert!(msg.contains("already in_progress"));
    assert!(msg.contains("Do NOT re-run"));
    assert!(!msg.to_lowercase().contains("retry is safe"));
    assert!(msg.contains("transition_key=key"));
    assert!(
        msg.contains("drain_lifecycle_outbox") && !msg.contains("Repair: call"),
        "must name the automatic repair path, not a Rust function to call: {msg}"
    );
    assert!(
        msg.contains("action=message target=supervisor summary="),
        "the only caller action offered is a callable message: {msg}"
    );
}

#[test]
fn missing_prompt_queue_leaves_durable_unmarked() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-no-pq")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-np",
            "sup-np",
            AgentRole::Supervisor,
            "sess-no-pq",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();

    let err = emit_task_lifecycle_transition(
        &sq,
        None, // prompt store open failed / unavailable
        &agents,
        "cas-np",
        "NP",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "w",
        None,
        LifecycleTransition::Closed,
        "occ-np",
    )
    .expect_err("must fail when prompt_queue missing with supervisor");

    assert!(err.contains("drain_lifecycle_outbox"), "{err}");

    let key = "cas-np:in_progress:closed:sess-no-pq:task_closed:occ-np";
    let row = sq.get_by_transition_key(key).unwrap().expect("durable row");
    assert!(
        row.prompt_delivered_at.is_none(),
        "must NOT stamp success when prompt path missing"
    );
    let cause = sq.hold_cause(row.id).unwrap().expect("hold cause recorded");

    // Drain with real prompt store repairs exactly once.
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();
    let report = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
    assert_eq!(report.recovered, 1);
    assert_eq!(report.failed, 0);
    let summary = pq.peek_all(10).unwrap()[0].summary.clone().unwrap();
    assert!(summary.contains(OUTBOX_HOLD_STAGE) && summary.contains(&cause), "{summary}");
    assert!(
        sq.get_by_transition_key(key)
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_some()
    );
    assert_eq!(pq.pending_count().unwrap(), 1);

    // Second drain: no duplicate prompt.
    let report2 = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
    assert_eq!(report2.attempted, 0);
    assert_eq!(pq.pending_count().unwrap(), 1);

    let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fixture_enqueue_refused BEFORE INSERT ON prompt_queue
         BEGIN SELECT RAISE(ABORT, 'fixture enqueue refused'); END;",
    )
    .unwrap();
    emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-np",
        "NP",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "w",
        None,
        LifecycleTransition::Closed,
        "occ-np-2",
    )
    .expect_err("a refused enqueue leaves the notice pending");
    let held_key = "cas-np:in_progress:closed:sess-no-pq:task_closed:occ-np-2";
    let held = sq.get_by_transition_key(held_key).unwrap().expect("durable row");
    assert!(held.prompt_delivered_at.is_none());
    let held_cause = sq.hold_cause(held.id).unwrap().expect("refused enqueue recorded");
    assert_ne!(held_cause, cause, "the refused enqueue is its own cause");

    db.execute_batch("DROP TRIGGER fixture_enqueue_refused").unwrap();
    let report3 = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
    assert_eq!((report3.recovered, report3.failed), (1, 0));
    let summaries: Vec<String> = pq
        .peek_all(10)
        .unwrap()
        .into_iter()
        .filter_map(|row| row.summary)
        .collect();
    assert!(
        summaries
            .iter()
            .any(|s| s.contains(OUTBOX_HOLD_STAGE) && s.contains(&held_cause)),
        "{summaries:?}"
    );
}

/// Stamp fails after enqueue: replay must not create a second prompt row.
#[test]
fn stamp_failure_replay_does_not_duplicate_prompt() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-stamp")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-st",
            "sup-st",
            AgentRole::Supervisor,
            "sess-stamp",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    // Durable insert only (simulate after enqueue-before-stamp crash by
    // enqueue_idempotent then leaving stamp unset).
    let key = "cas-st:in_progress:closed:sess-stamp:task_closed:occ-st";
    let id = match sq
        .notify_idempotent(
            "sup-st",
            "task_lifecycle",
            r#"{"task_id":"cas-st","title":"ST","old_status":"in_progress","new_status":"closed","actor":"w","transition":"task_closed","factory_session":"sess-stamp","occurrence_id":"occ-st","transition_key":"cas-st:in_progress:closed:sess-stamp:task_closed:occ-st"}"#,
            NotificationPriority::Normal,
            key,
        )
        .unwrap()
    {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("expected Created: {other:?}"),
    };

    // First enqueue succeeds; stamp intentionally skipped (partial failure).
    pq.enqueue_idempotent(
        &format!("lifecycle:{id}"),
        "supervisor",
        "body",
        Some("sess-stamp"),
        Some("sum"),
        None,
        &lifecycle_prompt_dedupe_key(id),
        None,
    )
    .unwrap();
    assert_eq!(pq.pending_count().unwrap(), 1);
    assert!(
        sq.get_by_transition_key(key)
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );

    // Drain/replay: must stamp without second prompt row.
    let report = drain_lifecycle_outbox(&sq, &pq, 10).unwrap();
    assert_eq!(report.recovered, 1, "errors={:?}", report.errors);
    assert_eq!(pq.pending_count().unwrap(), 1, "exactly-once prompt");
    assert!(
        sq.get_by_transition_key(key)
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_some()
    );

    // emit same occurrence: AlreadyComplete, still one prompt.
    let r = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-st",
        "ST",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "w",
        None,
        LifecycleTransition::Closed,
        "occ-st",
    )
    .unwrap();
    assert!(matches!(r, LifecyclePushResult::AlreadyComplete { .. }));
    assert_eq!(pq.pending_count().unwrap(), 1);
}

/// cas-3a47 AC4: malformed payload stays pending; never fabricates Started/Open→InProgress.
#[test]
fn corrupt_payload_stays_pending_with_specific_error() {
    let temp = TempDir::new().unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    let id_bad = match sq
        .notify_idempotent(
            "sup",
            "task_lifecycle",
            "not-json",
            NotificationPriority::Normal,
            "key-corrupt",
        )
        .unwrap()
    {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let row = sq
        .list_pending_lifecycle_outbox(10)
        .unwrap()
        .into_iter()
        .find(|n| n.id == id_bad)
        .unwrap();
    let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

    assert!(
        sq.get_by_transition_key("key-corrupt")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );
    assert_eq!(pq.pending_count().unwrap(), 0);

    let id_inc = match sq
        .notify_idempotent(
            "sup",
            "task_lifecycle",
            r#"{"task_id":"cas-x"}"#,
            NotificationPriority::Normal,
            "key-incomplete",
        )
        .unwrap()
    {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let row = sq
        .list_pending_lifecycle_outbox(10)
        .unwrap()
        .into_iter()
        .find(|n| n.id == id_inc)
        .unwrap();
    let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

    assert!(
        sq.get_by_transition_key("key-incomplete")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );
    assert_eq!(
        pq.pending_count().unwrap(),
        0,
        "no fabricated prompt delivery"
    );

    let id_unk = match sq
        .notify_idempotent(
            "sup",
            "task_lifecycle",
            r#"{"task_id":"cas-x","title":"t","actor":"a","occurrence_id":"o","transition":"task_magic","old_status":"open","new_status":"closed","transition_key":"key-unk"}"#,
            NotificationPriority::Normal,
            "key-unk",
        )
        .unwrap()
    {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let row = sq
        .list_pending_lifecycle_outbox(10)
        .unwrap()
        .into_iter()
        .find(|n| n.id == id_unk)
        .unwrap();
    let err = deliver_lifecycle_outbox_row(&sq, &pq, &row).unwrap_err();

    assert!(
        sq.get_by_transition_key("key-unk")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );
}

/// cas-3a47: valid drains; malformed stays pending; concurrent drain no dup.
#[test]
fn drain_mixed_valid_and_corrupt_rows_exactly_once() {
    let temp = TempDir::new().unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    let good_payload = r#"{
        "task_id":"cas-good",
        "title":"Good",
        "old_status":"open",
        "new_status":"blocked",
        "actor":"w",
        "transition":"task_blocked",
        "factory_session":"s",
        "occurrence_id":"occ-g",
        "transition_key":"key-good"
    }"#;
    sq.notify_idempotent(
        "sup",
        "task_lifecycle",
        good_payload,
        NotificationPriority::Normal,
        "key-good",
    )
    .unwrap();
    sq.notify_idempotent(
        "sup",
        "task_lifecycle",
        r#"{"task_id":"cas-bad"}"#,
        NotificationPriority::Normal,
        "key-bad",
    )
    .unwrap();
    // cas-3e412: a legacy started relay left pending settles without a prompt.
    sq.notify_idempotent(
        "sup",
        "task_lifecycle",
        r#"{"task_id":"cas-old","title":"Old","old_status":"open","new_status":"in_progress","actor":"w","transition":"task_started","occurrence_id":"occ-old","transition_key":"key-old"}"#,
        NotificationPriority::Normal,
        "key-old",
    )
    .unwrap();

    let report = drain_lifecycle_outbox(&sq, &pq, 20).unwrap();
    assert_eq!(report.recovered, 1, "errors={:?}", report.errors);
    assert_eq!(report.failed, 1, "corrupt must fail closed");
    assert_eq!(report.already_complete, 1, "legacy started row settles");
    assert_eq!(pq.pending_count().unwrap(), 1);
    assert!(sq.get_by_transition_key("key-old").unwrap().unwrap().prompt_delivered_at.is_some());
    assert!(
        sq.get_by_transition_key("key-good")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_some()
    );
    assert!(
        sq.get_by_transition_key("key-bad")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );

    let report2 = drain_lifecycle_outbox(&sq, &pq, 20).unwrap();
    assert_eq!(report2.recovered, 0);
    assert_eq!(report2.failed, 1);
    assert_eq!(pq.pending_count().unwrap(), 1);

    sq.notify_idempotent(
        "sup",
        "task_lifecycle",
        r#"{
        "task_id":"cas-c2",
        "title":"C2",
        "old_status":"in_progress",
        "new_status":"closed",
        "actor":"w",
        "transition":"task_closed",
        "occurrence_id":"occ-c2",
        "transition_key":"key-c2"
    }"#,
        NotificationPriority::High,
        "key-c2",
    )
    .unwrap();

    let path = temp.path().to_path_buf();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || {
                let sq = SqliteSupervisorQueueStore::open(&path).unwrap();
                sq.init().unwrap();
                let pq = SqlitePromptQueueStore::open(&path).unwrap();
                pq.init().unwrap();
                drain_lifecycle_outbox(&sq, &pq, 20).unwrap()
            })
        })
        .collect();
    for h in handles {
        let _ = h.join().unwrap();
    }
    assert_eq!(
        pq.pending_count().unwrap(),
        2,
        "concurrent drain must not duplicate"
    );
    assert!(
        sq.get_by_transition_key("key-c2")
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_some()
    );
}

fn agent_in_session(id: &str, name: &str, role: AgentRole, session: &str) -> Agent {
    let mut a = Agent::new(id.to_string(), name.to_string());
    a.role = role;
    a.status = AgentStatus::Active;
    a.factory_session = Some(session.to_string());
    a
}

/// cas-7787 (GH #160), acceptance criterion 2: a supervisor whose harness
/// session id changes mid-factory-session must still receive
/// `awaiting_merge` relays — they have to land at the SUCCESSOR session.
///
/// Reproduces the identity shape from the reported incident: the pane
/// `smooth-octopus-84` restarts and re-registers under the same name with
/// a new agent id, leaving two live rows in one factory session. Ids are
/// chosen so the pre-restart identity sorts FIRST lexicographically —
/// which is exactly how the old `name`-then-`id` tiebreak used to pick a
/// winner, and would have addressed every later relay to the session the
/// operator had already left.
#[test]
fn relays_follow_the_supervisor_across_a_mid_session_restart() {
    let mut env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();

    let mut before_restart = agent_in_session(
        "a-pre-restart-session",
        "smooth-octopus-84",
        AgentRole::Supervisor,
        "cas-src-fast-pelican-83",
    );
    before_restart.registered_at = chrono::Utc::now() - chrono::Duration::minutes(30);
    agents.register(&before_restart).unwrap();

    // The restart registered TWO rows 157ms apart under the same pane
    // name (3f2b69fa then ad32fcde in the real store). Reproduce that
    // duplicate exactly — a registry cleaned of the dups would not be the
    // failure shape, and tolerating them is half of what makes this pass.
    let restart_at = chrono::Utc::now() - chrono::Duration::seconds(1);
    let mut restart_first = agent_in_session(
        "m-restart-row-one",
        "smooth-octopus-84",
        AgentRole::Supervisor,
        "cas-src-fast-pelican-83",
    );
    restart_first.registered_at = restart_at;
    agents.register(&restart_first).unwrap();

    let mut after_restart = agent_in_session(
        "z-post-restart-session",
        "smooth-octopus-84",
        AgentRole::Supervisor,
        "cas-src-fast-pelican-83",
    );
    after_restart.registered_at = restart_at + chrono::Duration::milliseconds(157);
    agents.register(&after_restart).unwrap();

    // Three live rows share the name, exactly as the incident store did.
    assert_eq!(
        agents
            .list(None)
            .unwrap()
            .iter()
            .filter(|a| a.name == "smooth-octopus-84")
            .count(),
        3,
        "the duplicate same-name rows must be present — that IS the failure shape"
    );

    let resolved = resolve_owning_supervisor(&agents, Some("cas-src-fast-pelican-83")).unwrap();
    assert_eq!(
        resolved.agent_id, "z-post-restart-session",
        "an awaiting_merge relay emitted after the restart must be addressed to the \
         successor session — not to the identity the supervisor left behind, and not \
         to whichever duplicate row happens to sort first"
    );
    assert_eq!(resolved.name, "smooth-octopus-84");

    // End-to-end: emitting a real awaiting_merge transition must put the
    // durable row and its prompt on the SUCCESSOR, not merely avoid
    // suppressing it.
    let temp_q = TempDir::new().unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp_q.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp_q.path()).unwrap();
    pq.init().unwrap();

    env.set("CAS_FACTORY_SESSION", "cas-src-fast-pelican-83");
    let result = emit_task_lifecycle_transition(
        &sq,
        Some(&pq),
        &agents,
        "cas-fe23",
        "a parked lane",
        TaskStatus::InProgress,
        TaskStatus::AwaitingMerge,
        "happy-spider-96",
        Some("ready to merge"),
        LifecycleTransition::AwaitingMerge,
        "2026-08-07T18:51:51+00:00",
    )
    .unwrap();

    let notification_id = match result {
        LifecyclePushResult::Enqueued { notification_id } => notification_id,
        other => panic!("expected a fresh enqueue, got {other:?}"),
    };
    let successor_queue = sq.list_pending("z-post-restart-session").unwrap();
    assert!(
        successor_queue.iter().any(|row| row.id == notification_id),
        "the durable relay must be addressed to the supervisor that exists after the \
         restart, got {successor_queue:?}"
    );
    assert!(
        sq.list_pending("a-pre-restart-session").unwrap().is_empty(),
        "nothing may be queued at the identity the supervisor abandoned"
    );
    let stored = sq
        .get_by_transition_key(&transition_key(
            "cas-fe23",
            TaskStatus::InProgress,
            TaskStatus::AwaitingMerge,
            Some("cas-src-fast-pelican-83"),
            LifecycleTransition::AwaitingMerge,
            "2026-08-07T18:51:51+00:00",
        ))
        .unwrap()
        .expect("durable row exists for this occurrence");
    assert!(
        stored.prompt_delivered_at.is_some(),
        "the prompt half must have been handed to the queue, not left pending"
    );
    assert_eq!(
        pq.pending_count().unwrap(),
        1,
        "exactly one wake-eligible prompt row must be queued for the supervisor pane"
    );
}

/// The recency tiebreak must never outrank liveness: a freshly registered
/// but dead identity must not steal relays from a live supervisor.
#[test]
fn a_newer_but_shutdown_supervisor_row_does_not_capture_relays() {
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();

    // Keep names ordered opposite to registration recency so this still
    // proves the liveness rank rather than the legacy name tiebreak. The
    // store now retires active same-name supervisors on registration.
    let mut live = agent_in_session("live-id", "z-sup", AgentRole::Supervisor, "sess");
    live.registered_at = chrono::Utc::now() - chrono::Duration::minutes(10);
    live.status = AgentStatus::Active;
    agents.register(&live).unwrap();

    let mut newer_dead =
        agent_in_session("newer-dead-id", "a-sup", AgentRole::Supervisor, "sess");
    newer_dead.registered_at = chrono::Utc::now();
    newer_dead.status = AgentStatus::Shutdown;
    agents.register(&newer_dead).unwrap();

    let resolved = resolve_owning_supervisor(&agents, Some("sess")).unwrap();
    assert_eq!(
        resolved.agent_id, "live-id",
        "liveness still outranks recency — a shut-down successor must not swallow relays"
    );
}

#[test]
fn resolve_owning_supervisor_session_isolation() {
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-a-id",
            "sup-a",
            AgentRole::Supervisor,
            "sess-a",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "sup-b-id",
            "sup-b",
            AgentRole::Supervisor,
            "sess-b",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "worker-a",
            "worker-a",
            AgentRole::Worker,
            "sess-a",
        ))
        .unwrap();

    let a = resolve_owning_supervisor(&agents, Some("sess-a")).unwrap();
    assert_eq!(a.agent_id, "sup-a-id");
    assert_eq!(a.name, "sup-a");

    let b = resolve_owning_supervisor(&agents, Some("sess-b")).unwrap();
    assert_eq!(b.agent_id, "sup-b-id");

    assert!(resolve_owning_supervisor(&agents, Some("sess-empty")).is_none());
}

#[test]
fn emit_enqueues_once_and_suppresses_same_occurrence() {
    // SAFETY: process-wide Cassy env lock held for this test body.
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-emit")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-emit",
            "sup-emit-name",
            AgentRole::Supervisor,
            "sess-emit",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    let r1 = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-t1",
        "Title",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "worker-1",
        None,
        LifecycleTransition::Closed,
        "occ-1",
    )
    .unwrap();
    let r2 = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-t1",
        "Title",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "worker-1",
        None,
        LifecycleTransition::Closed,
        "occ-1",
    )
    .unwrap();

    match (r1, r2) {
        (
            LifecyclePushResult::Enqueued {
                notification_id: id1,
            },
            LifecyclePushResult::AlreadyComplete {
                notification_id: id2,
            },
        ) => assert_eq!(id1, id2),
        other => panic!("expected Enqueued then AlreadyComplete, got {other:?}"),
    }
    assert_eq!(sq.pending_count("sup-emit").unwrap(), 1);
    let pending = sq.peek("sup-emit", 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].event_type, "task_lifecycle");
    assert!(pending[0].payload.contains("task_closed"));
    assert_eq!(
        pending[0].transition_key.as_deref(),
        Some("cas-t1:in_progress:closed:sess-emit:task_closed:occ-1")
    );
    assert!(pending[0].prompt_delivered_at.is_some());
    assert_eq!(pq.pending_count().unwrap(), 1);

    // SAFETY: restore env under the process-wide Cassy env lock.
}

#[test]
fn emit_supervisor_actor_keeps_durable_event_without_prompt_self_echo() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-self")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-self-id",
            "sup-self-name",
            AgentRole::Supervisor,
            "sess-self",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    let result = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-self",
        "Self close",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "sup-self-name",
        Some("done"),
        LifecycleTransition::Closed,
        "occ-self",
    )
    .unwrap();

    assert!(matches!(result, LifecyclePushResult::Enqueued { .. }));
    assert_eq!(sq.pending_count("sup-self-id").unwrap(), 1);
    let row = sq
        .get_by_transition_key("cas-self:in_progress:closed:sess-self:task_closed:occ-self")
        .unwrap()
        .expect("durable lifecycle event");
    assert!(
        row.prompt_delivered_at.is_some(),
        "self-actor row must be complete so outbox drain cannot wake the supervisor later"
    );
    assert_eq!(
        pq.pending_count().unwrap(),
        0,
        "supervisor must not receive a prompt for its own transition"
    );
}

#[test]
fn emit_worker_actor_still_prompts_owning_supervisor() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-worker")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-worker-id",
            "sup-worker-name",
            AgentRole::Supervisor,
            "sess-worker",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-worker",
        "Worker close",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "worker-name",
        Some("done"),
        LifecycleTransition::Closed,
        "occ-worker",
    )
    .unwrap();

    assert_eq!(
        pq.pending_count().unwrap(),
        1,
        "worker transition must still wake the owning supervisor"
    );
}

#[test]
fn emit_two_block_cycles_create_two_events() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-cycle")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-c",
            "sup-c",
            AgentRole::Supervisor,
            "sess-cycle",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    // Two block cycles share old/new/kind but not the occurrence.
    for occurrence in ["t1", "t2"] {
        emit_task_lifecycle_transition(
            &sq,
            Some(&pq as &dyn PromptQueueStore),
            &agents,
            "cas-c",
            "C",
            TaskStatus::InProgress,
            TaskStatus::Blocked,
            "w",
            None,
            LifecycleTransition::Blocked,
            occurrence,
        )
        .unwrap();
    }

    assert_eq!(sq.pending_count("sup-c").unwrap(), 2, "two legitimate blocks must both emit");
    assert_eq!(pq.pending_count().unwrap(), 2);
}

#[test]
fn emit_does_not_cross_factory_sessions() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-a")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-a",
            "sup-a",
            AgentRole::Supervisor,
            "sess-a",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "sup-b",
            "sup-b",
            AgentRole::Supervisor,
            "sess-b",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-x",
        "X",
        TaskStatus::InProgress,
        TaskStatus::Blocked,
        "worker",
        Some("waiting"),
        LifecycleTransition::Blocked,
        "occ-x",
    )
    .unwrap();

    assert_eq!(sq.pending_count("sup-a").unwrap(), 1);
    assert_eq!(sq.pending_count("sup-b").unwrap(), 0);
}

/// GH #734: lifecycle emission may run in a worker process that does not
/// inherit CAS_FACTORY_SESSION. The registered actor still identifies the
/// owning session, so the newest live supervisor in a sibling session must
/// not receive the relay.
#[test]
fn lifecycle_relay_uses_registered_worker_session_without_ambient_session() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_SESSION", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_SUPERVISOR_NAME", Some("sup-b")),
    ]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "worker-a-id",
            "worker-a",
            AgentRole::Worker,
            "sess-a",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "sup-a-id",
            "sup-a",
            AgentRole::Supervisor,
            "sess-a",
        ))
        .unwrap();
    agents
        .register(&agent_in_session(
            "sup-b-id",
            "sup-b",
            AgentRole::Supervisor,
            "sess-b",
        ))
        .unwrap();

    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    emit_task_lifecycle_transition(
        &sq,
        Some(&pq),
        &agents,
        "cas-gh734",
        "shared clone lifecycle",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "worker-a",
        None,
        LifecycleTransition::Closed,
        "occ-gh734",
    )
    .unwrap();

    assert_eq!(sq.pending_count("sup-a-id").unwrap(), 1);
    assert_eq!(sq.pending_count("sup-b-id").unwrap(), 0);
    let row = sq.peek("sup-a-id", 10).unwrap().pop().expect("relay row");
    let payload: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
    assert_eq!(payload["factory_session"], "sess-a");
    let prompt = pq.peek_all(10).unwrap().pop().expect("prompt row");
    assert_eq!(prompt.factory_session.as_deref(), Some("sess-a"));
}

/// Simulate partial failure: durable insert without prompt stamp, then recover.
#[test]
fn durable_without_prompt_recovers_exactly_once_on_replay() {
    // cas-acb4: one guard owns the shared env lock AND restores on
    // unwind. The previous save/restore pair leaked the variable to
    // every later test in this binary whenever an assertion panicked
    // between the two halves.
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-outbox")]);

    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents
        .register(&agent_in_session(
            "sup-o",
            "sup-o",
            AgentRole::Supervisor,
            "sess-outbox",
        ))
        .unwrap();
    let sq = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
    sq.init().unwrap();
    let pq = SqlitePromptQueueStore::open(temp.path()).unwrap();
    pq.init().unwrap();

    let key = "cas-o:in_progress:closed:sess-outbox:task_closed:occ-outbox";
    // Inject partial failure: durable row exists, prompt not stamped.
    let created = sq
        .notify_idempotent(
            "sup-o",
            "task_lifecycle",
            r#"{"task_id":"cas-o"}"#,
            NotificationPriority::Normal,
            key,
        )
        .unwrap();
    let id = match created {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    };
    assert!(
        sq.get_by_transition_key(key)
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_none()
    );

    // Replay via emit: must deliver prompt + stamp, not insert second durable row.
    let r2 = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-o",
        "O",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "w",
        None,
        LifecycleTransition::Closed,
        "occ-outbox",
    )
    .expect("replay must succeed");
    assert!(
        matches!(r2, LifecyclePushResult::Recovered { notification_id } if notification_id == id),
        "got {r2:?}"
    );
    assert_eq!(sq.pending_count("sup-o").unwrap(), 1);
    assert!(
        sq.get_by_transition_key(key)
            .unwrap()
            .unwrap()
            .prompt_delivered_at
            .is_some()
    );
    assert_eq!(pq.pending_count().unwrap(), 1);

    // Third call: fully complete — no additional prompt row.
    let r3 = emit_task_lifecycle_transition(
        &sq,
        Some(&pq as &dyn PromptQueueStore),
        &agents,
        "cas-o",
        "O",
        TaskStatus::InProgress,
        TaskStatus::Closed,
        "w",
        None,
        LifecycleTransition::Closed,
        "occ-outbox",
    )
    .unwrap();
    assert!(matches!(r3, LifecyclePushResult::AlreadyComplete { .. }));
    assert_eq!(
        pq.pending_count().unwrap(),
        1,
        "exactly-once prompt delivery"
    );
}
