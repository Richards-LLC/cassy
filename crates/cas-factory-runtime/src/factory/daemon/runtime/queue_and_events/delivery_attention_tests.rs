use super::recipient_wake_tests::awaiting_merge_payload;
use cas_types::{Task, TaskStatus};

// app-test #[test]
pub fn operator_stall_notice_never_claims_a_worker_harness_cas_8422() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let factory_session = "factory-cas-8422";
    for (target, expected) in [("operator", "commander"), ("worker", "codex")] {
        let id = store
            .enqueue_with_session("supervisor", target, "unanswered ask", factory_session)
            .unwrap();
        if target == "operator" {
            store.stamp_operator_reply(id, "ask", &[]).unwrap();
        }
        store.mark_transport_delivered(id).unwrap();
        let row = store.queued_prompt(id).unwrap().unwrap();
        assert_eq!(row.factory_session.as_deref(), Some(factory_session));
        assert!(row.acked_at.is_none());
        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(
            report.confirmation_source,
            cas_store::ConfirmationSource::Unconfirmed
        );
        let text =
            super::delivery_stalled_notice(&row, cas_mux::SupervisorCli::Codex, Some(&report));
        assert!(
            text.contains(&format!("recipient_harness={expected};")),
            "{text}"
        );
        assert!(text.contains("stage=delivered"), "{text}");
    }
}

// app-test #[test]
pub fn casb123_delivery_stalled_threshold_clamps_before_i64_store_boundary() {
    assert_eq!(
        super::delivery_stalled_threshold_i64(10_u64.pow(12)),
        10_i64.pow(12)
    );
    assert_eq!(
        super::delivery_stalled_threshold_i64(u64::MAX),
        i64::MAX,
        "oversized unsigned config must not wrap negative at the store boundary"
    );
}

/// cas-b5ad: whatever the configuration, a stalled message's sender is
/// told before the queue abandons the message, with time to act.
// app-test #[test]
pub fn stall_notice_always_precedes_abandonment_cas_b5ad() {
    let deadline = cas_store::PROMPT_RETRY_MAX_AGE_SECS;
    for configured in [30 * 60, 15 * 60, u64::MAX] {
        let threshold = super::delivery_stalled_threshold_before_abandonment(configured);
        assert!(threshold <= deadline - 3 * 60, "{configured} -> {threshold}");
    }
    assert_eq!(super::delivery_stalled_threshold_before_abandonment(10 * 60), 10 * 60);
    assert_eq!(super::delivery_stalled_threshold_before_abandonment(0), 0);
}

/// GH #894: a supervisor relay that never reached the supervisor raises
/// one Commander blocker for the operator within the 10-minute window.
/// A relay whose task moved on, or one still inside the window, stays
/// quiet, and a later sweep never repeats an alert.
// app-test #[test]
pub fn an_undelivered_supervisor_relay_alerts_the_operator_once_within_ten_minutes() {
    use cas_store::{EnqueueIdempotentResult, PromptQueueStore, TaskStore};
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, status) in [
        ("cas-a894", TaskStatus::AwaitingMerge),
        ("cas-b894", TaskStatus::InProgress),
        ("cas-c894", TaskStatus::AwaitingMerge),
    ] {
        let mut task = Task::new(id.to_string(), format!("relay {id}"));
        task.status = status;
        tasks.add(&task).unwrap();
    }
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let relay = |n: i64, task_id: &str| match queue
        .enqueue_idempotent(
            &format!("lifecycle-wake:{n}"),
            "supervisor",
            &awaiting_merge_payload(task_id),
            Some("factory-session"),
            Some(task_id),
            Some(cas_store::NotificationPriority::High),
            &format!("gh894-relay:{n}"),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
    {
        EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    let stuck = relay(1, "cas-a894");
    let moved_on = relay(2, "cas-b894");
    let fresh = relay(3, "cas-c894");
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let age = |id: i64, secs: i64| {
        conn.execute(
            "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
            rusqlite::params![
                (chrono::Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339(),
                id
            ],
        )
        .unwrap();
    };
    age(stuck, 10 * 60);
    age(moved_on, 10 * 60);
    age(fresh, 2 * 60);

    let sweep = || {
        super::escalate_undelivered_supervisor_relays(
            &cas_dir,
            queue.as_ref(),
            "factory-session",
            "cosmic-bear-43",
            "Codex",
            chrono::Utc::now(),
        )
    };
    let first = sweep();
    assert_eq!(
        first.iter().map(|alert| alert.relay_id).collect::<Vec<_>>(),
        vec![stuck],
        "only the relay whose task still waits on the supervisor escalates"
    );

    let operator_rows = queue.peek_operator_replies("factory-session", 10).unwrap();
    assert_eq!(
        operator_rows.len(),
        1,
        "the Commander lane carries the alert"
    );
    let payload: crate::factory::OperatorReplyPayload =
        serde_json::from_str(&operator_rows[0].prompt).unwrap();
    let local = cas_store::SqlitePromptQueueStore::open(&cas_dir).unwrap();
    let event = local.operator_delivery_event(operator_rows[0].id).unwrap().unwrap();
    let snapshot: serde_json::Value = serde_json::from_str(&event.payload_snapshot).unwrap();
    assert_eq!(snapshot["prompt"], operator_rows[0].prompt);
    assert_eq!(snapshot["kind"], "blocker");
    assert_eq!(event.audience_state, "unenrolled");
    assert_eq!(payload.kind, crate::factory::OperatorTurnKind::Blocker);
    assert_eq!(payload.device_id, "*");
    assert_eq!(
        payload.summary,
        "Supervisor hasn't seen: cas-a894 is awaiting merge (10m)"
    );

    assert!(
        sweep().is_empty(),
        "a later sweep must not repeat the alert"
    );

    age(fresh, super::RELAY_OPERATOR_ESCALATION_AFTER_SECS + 30);
    assert_eq!(
        sweep()
            .iter()
            .map(|alert| alert.relay_id)
            .collect::<Vec<_>>(),
        vec![fresh],
        "a relay crossing the window escalates on the next sweep"
    );
    assert!(
        super::RELAY_OPERATOR_ESCALATION_AFTER_SECS
            + super::PROMPT_POISON_SWEEP_INTERVAL.as_secs() as i64
            <= 10 * 60,
        "window plus sweep cadence must stay within the 10-minute promise"
    );
}
