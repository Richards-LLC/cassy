use super::*;
use cas_types::Task;
// app-test #[test]
pub fn gh1101_in_flight_wakes_preserve_budget_until_tool_result() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let id = queue
        .enqueue("supervisor", "worker", "fix findings")
        .unwrap();
    // cas-786a6: the decline is a QueueStamp (inline here) and its count
    // comes from the snapshot the caller passes.
    let mut decline = |daemon: &mut FactoryDaemon, tool| {
        let prior = queue.wake_gate_state(id).ok();
        daemon.stamp_worker_wake_decline(id, "worker", prior, WakeDecision::deny("busy"), tool)
    };
    for _ in 0..4 {
        decline(&mut daemon, ToolCallEvidence::InFlight);
    }
    assert_eq!(queue.wake_gate_state(id).unwrap(), (0, None));
    for tool in [ToolCallEvidence::Idle, ToolCallEvidence::Unknown] {
        decline(&mut daemon, tool);
    }
    assert_eq!(queue.wake_gate_state(id).unwrap().0, 2);
    let saved = queue.wake_gate_state(id).unwrap();
    assert!(decline(&mut daemon, ToolCallEvidence::InFlight).is_none());
    assert_eq!(queue.wake_gate_state(id).unwrap(), saved);
    assert_eq!(decline(&mut daemon, ToolCallEvidence::Idle), Some(3));
}

// app-test #[test]
pub fn gh1101_shutdown_recipient_is_skipped_and_name_reuse_is_live() {
    let dead = std::collections::HashSet::from(["old-worker".to_string()]);
    assert!(worker_recipient_shut_down("old-worker", &dead, &[], &[], &Default::default()));
    let live = vec!["old-worker".to_string()];
    assert!(!worker_recipient_shut_down("old-worker", &dead, &live, &[], &Default::default()));
    let mut agent = cas_types::Agent::new("shutdown-id".into(), "shutdown-worker".into());
    agent.mark_shutdown();
    assert!(worker_recipient_shut_down(
        "shutdown-worker",
        &dead,
        &[],
        &[agent],
        &Default::default(),
    ));
    assert!(!worker_recipient_shut_down("new-worker", &dead, &[], &[], &Default::default()));
    let mut old = cas_types::Agent::new("old-id".into(), "reused-name".into());
    old.mark_shutdown();
    let pending = std::collections::HashSet::from(["reused-name".into()]);
    assert!(!worker_recipient_shut_down("reused-name", &dead, &[], std::slice::from_ref(&old), &pending));
    assert!(worker_recipient_shut_down("old-id", &dead, &[], std::slice::from_ref(&old), &pending));
    let mut replacement = cas_types::Agent::new("new-id".into(), "reused-name".into());
    replacement.registered_at = old.registered_at + chrono::Duration::seconds(1);
    assert!(!worker_recipient_shut_down(
        "reused-name",
        &dead,
        &["reused-name".into()],
        &[old, replacement],
        &Default::default(),
    ));
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let id = queue
        .enqueue_with_session("supervisor", "old-worker", "fix findings", "session")
        .unwrap();
    if worker_recipient_shut_down("old-worker", &dead, &[], &[], &Default::default()) {
        queue
            .cancel_unread_for_shutdown("old-worker", Some("session"), "recipient shutdown")
            .unwrap();
    }
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Suppressed);
    assert_eq!(
        report.pending_reason,
        Some(cas_store::PendingReason::ShutdownCancelled)
    );
    assert_eq!(report.wake_gate_declines, 0);
}

// app-test #[test]
pub fn gh1101_qa_wake_uses_current_assignee_before_roster_selection() {
    use cas_store::{EnqueueIdempotentResult, PromptQueueStore};
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut task = Task::new("cas-gh1101".into(), "reassigned QA".into());
    task.assignee = Some("old-worker".into());
    tasks.add(&task).unwrap();
    let pass = cas_store::open_qa_pass(
        &cas_dir,
        &cas_store::NewQaPass {
            task_id: &task.id,
            implementer_agent_id: "old-worker",
            branch: "factory/old-worker",
            bound_head: "0123456789abcdef",
            deadline_at: chrono::Utc::now() + chrono::Duration::minutes(30),
            max_rounds: 3,
        },
        chrono::Utc::now(),
    )
    .unwrap();
    let cas_store::QaPassOpen::Dispatched(pass) = pass else {
        panic!("fresh QA pass")
    };
    let key = format!("qa-verdict:{}:implementer", pass.id);
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let enqueue = |session: &str, origin: cas_store::QueueOrigin| match queue
        .enqueue_idempotent(
            &key,
            "old-worker",
            "fix QA",
            Some(session),
            None,
            None,
            &format!("{key}:{session}"),
            Some(&origin),
        )
        .unwrap()
    {
        EnqueueIdempotentResult::Created(id) => id,
        _ => panic!("fresh row"),
    };
    // Production uses the exact key as its dedupe key.
    let id = match queue
        .enqueue_idempotent(
            &key,
            "old-worker",
            "fix QA",
            Some("session"),
            None,
            None,
            &key,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
    {
        EnqueueIdempotentResult::Created(id) => id,
        _ => panic!("fresh row"),
    };
    let other = enqueue("other-session", cas_store::QueueOrigin::Daemon);
    let spoof = enqueue("session", cas_store::QueueOrigin::Unattributed);
    queue
        .record_wake_gate_decline(id, "old recipient busy")
        .unwrap();
    queue.record_deferred_inbox(id, 99).unwrap();
    let new_agent = cas_types::Agent::new("new-worker-id".into(), "new-worker".into());
    crate::store::open_agent_store(&cas_dir)
        .unwrap()
        .register(&new_agent)
        .unwrap();
    task.assignee = Some(new_agent.id.clone());
    tasks.update(&task).unwrap();
    queue.refresh_qa_rejection_targets("session", None).unwrap();
    assert_eq!(
        queue.queued_prompt(id).unwrap().unwrap().target,
        "new-worker"
    );
    assert_eq!(
        queue
            .peek_for_targets(&["new-worker"], Some("session"), 10)
            .unwrap()[0]
            .id,
        id
    );
    assert_eq!(
        queue.queued_prompt(other).unwrap().unwrap().target,
        "old-worker"
    );
    assert_eq!(
        queue.queued_prompt(spoof).unwrap().unwrap().target,
        "old-worker"
    );
    assert_eq!(queue.wake_gate_state(id).unwrap(), (0, None));
    assert_eq!(queue.deferred_inbox_state(id).unwrap(), None);
    task.assignee = None;
    tasks.update(&task).unwrap();
    queue
        .refresh_qa_rejection_targets("session", Some(id))
        .unwrap();
    assert!(
        queue
            .queued_prompt(id)
            .unwrap()
            .unwrap()
            .processed_at
            .is_some()
    );
}
