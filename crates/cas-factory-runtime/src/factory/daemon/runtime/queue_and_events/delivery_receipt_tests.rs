use super::subdir_test_hooks::subdir_hooks;
use crate::factory::daemon::FactoryDaemon;

/// cas-5255 (GH #719): transport delivery must leave an explicit poll
/// recovery path, and that poll must then claim the row.
///
/// A transport receipt is provisional because the daemon cannot prove that
/// the harness surfaced the body. `inbox_poll` is the stronger claim and
/// replaces that receipt atomically, preventing both silent loss and the
/// old redelivery burst.
///
/// This pins the pairing at the daemon's own helper, so a future refactor
/// that drops the receipt write from a success arm fails here rather than
/// in production three releases later.
// app-test #[test]
pub fn cas_27ad_stale_transport_snapshot_loses_to_hook_or_poll() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    for hook_wins in [true, false] {
        let id = store.enqueue_with_session("worker", "supervisor", "single message", "session").unwrap();
        let snapshot = store.peek_for_targets(&["supervisor"], Some("session"), 10).unwrap();
        assert!(snapshot.iter().any(|row| row.id == id));
        let claimed = if hook_wins {
            store.surface_unseen_for_recipient("supervisor", Some("session"), 10)
        } else {
            store.poll_unseen_for_recipient("supervisor", Some("session"), 10)
        }.unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(!store.claim_recipient_transport(id, "supervisor").unwrap());
        assert!(store.poll_unseen_for_recipient("supervisor", Some("session"), 10).unwrap().is_empty());
        let rendered = subdir_hooks().render_surfaced(&claimed);
    }
}

// app-test #[test]
pub fn cas_27ad_atomic_channel_race_and_failed_transport_release() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    for _ in 0..8 {
        let id = store.enqueue_with_session("worker", "supervisor", "race", "session").unwrap();
        let peer = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let transport_start = barrier.clone();
        let thread = std::thread::spawn(move || {
            transport_start.wait();
            peer.claim_recipient_transport(id, "supervisor").unwrap()
        });
        barrier.wait();
        let hook = store.surface_unseen_for_recipient("supervisor", Some("session"), 10).unwrap();
        assert_eq!(usize::from(thread.join().unwrap()) + hook.len(), 1);
        assert!(store.poll_unseen_for_recipient("supervisor", Some("session"), 10).unwrap().is_empty());
    }
    let id = store.enqueue_with_session("worker", "supervisor", "retry", "session").unwrap();
    assert!(store.claim_recipient_transport(id, "supervisor").unwrap());
    store.release_recipient_transport(id, "supervisor").unwrap();
    assert_eq!(store.poll_unseen_for_recipient("supervisor", Some("session"), 10).unwrap().len(), 1);
    store.release_recipient_transport(id, "supervisor").unwrap();
    assert!(!store.claim_recipient_transport(id, "supervisor").unwrap());
    let broadcast = store.enqueue_with_session("supervisor", "all_workers", "peers", "session").unwrap();
    assert!(store.claim_recipient_transport(broadcast, "worker-a").unwrap());
    assert!(!store.claim_recipient_transport(broadcast, "worker-a").unwrap());
    assert_eq!(store.poll_unseen_for_recipient("worker-b", Some("session"), 10).unwrap().len(), 1);
    assert!(!store.claim_recipient_transport(broadcast, "worker-b").unwrap());
}

// app-test #[test]
pub fn cas_27ad_transport_receipt_excludes_hook_and_poll() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let id = store.enqueue_with_session("worker", "supervisor", "single message", "session").unwrap();
    FactoryDaemon::record_transport_receipt(&store, id, "supervisor");
    store.mark_transport_delivered(id).unwrap();
    assert!(store.surface_unseen_for_recipient_delivered_after("supervisor", Some("session"), 10,
        chrono::Utc::now() - chrono::Duration::minutes(1)).unwrap().is_empty());
    assert!(store.poll_unseen_for_recipient("supervisor", Some("session"), 10).unwrap().is_empty());
}

/// cas-ad92: the post-handoff receipt still hides the row from ordinary
/// drains, but the turn a pointer wake starts can take it by id.
// app-test #[test]
pub fn cas_ad92_transport_receipt_yields_to_the_wake_that_names_it() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let id = store.enqueue_with_session("supervisor", "worker", "wake body", "session").unwrap();
    assert!(store.claim_recipient_transport(id, "worker").unwrap());
    FactoryDaemon::record_transport_receipt(&store, id, "worker");
    store.mark_transport_delivered(id).unwrap();
    assert!(store.surface_unseen_for_recipient("worker", Some("session"), 10).unwrap().is_empty());
    let named = store.surface_wake_named_for_recipient("worker", Some("session"), &[id]).unwrap();
    assert_eq!(named.iter().map(|row| row.prompt.as_str()).collect::<Vec<_>>(), vec!["wake body"]);
}

// app-test #[test]
pub fn a_legacy_transport_receipt_stays_pollable_until_the_recipient_claims_it() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let id = store
        .enqueue("supervisor", "zealous-fox-95", "Assignment: cas-5c50")
        .unwrap();

    assert_eq!(
        store
            .count_unseen_for_recipient("zealous-fox-95", None)
            .unwrap(),
        1,
        "precondition: before delivery the row is genuinely unread"
    );

    // Legacy handoffs remain recoverable during an upgrade.
    store.record_recipient_surfaced(id, "zealous-fox-95", cas_store::SurfacingSource::TransportDelivered).unwrap();
    store.mark_transport_delivered(id).unwrap();

    assert_eq!(
        store
            .count_unseen_for_recipient("zealous-fox-95", None)
            .unwrap(),
        1,
        "transport delivery is provisional until the recipient polls"
    );
    assert_eq!(
        store
            .poll_unseen_for_recipient("zealous-fox-95", None, 20)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![id],
        "the recipient's own inbox_poll must recover the delivered body"
    );
    assert!(
        store
            .poll_unseen_for_recipient("zealous-fox-95", None, 20)
            .unwrap()
            .is_empty(),
        "the InboxPoll claim must not re-serve the row"
    );
}

/// cas-e8df: a frame that claims verification without the hub's device
/// principal, or that was never verified, lands as an Unattributed row with
/// `verified: false` and renders `unverified:` — client labels never
/// define identity.
// app-test #[test]
pub fn unverified_commander_messages_are_unattributed_and_render_unverified() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let mut unpaired = crate::factory::protocol::MessageAttribution {
        device_id: None,
        credential_id: None,
        device_label: Some("Pippenz phone".to_string()),
        operator_label: Some("Pippenz".to_string()),
        controller_origin: None,
        request_id: None,
        scopes: Vec::new(),
        operator_verified: false,
    };
    let unpaired_id = super::super::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "supervisor",
        "Status please",
        None,
        false,
        None,
        &unpaired,
    )
    .unwrap()
    .id();
    // A client asserting `operator_verified` without a device principal.
    unpaired.operator_verified = true;
    let ask = queue.enqueue_with_session("supervisor", "operator", "Proceed?", "factory-1").unwrap();
    queue.stamp_operator_reply(ask, "ask", &[]).unwrap();
    let claimed_id = super::super::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "supervisor",
        "Status please, really",
        None,
        false,
        Some(ask),
        &unpaired,
    )
    .unwrap()
    .id();
    assert!(queue.queued_prompt(ask).unwrap().unwrap().acked_at.is_none());
    let queued = queue.peek_all(10).unwrap();
    for id in [unpaired_id, claimed_id] {
        let row = queued.iter().find(|row| row.id == id).unwrap();
        assert_eq!(row.origin, Some(cas_store::QueueOrigin::Unattributed));
        assert_eq!(row.operator.as_ref().map(|stamp| stamp.verified), Some(false));
        let header = subdir_hooks().queued_message_provenance(row);
        assert!(
            header.starts_with(&format!("[cas #{id} unverified:Pippenz@Pippenz phone ")),
            "{header}"
        );
    }
}

/// cas-a8ea8: a Commander frame answering a supervisor ask
/// (`in_reply_to = N`) lands as a coordination row bound to that ask —
/// the same explicit reply reference a worker reply carries — and the ask
/// itself is confirmed, so the supervisor's inbox shows the answer bound
/// to its question instead of a fresh unrelated message.
// app-test #[test]
pub fn commander_reply_to_an_ask_binds_the_row_and_confirms_the_ask() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let attribution = crate::factory::protocol::MessageAttribution {
        device_id: Some("device-123".to_string()),
        credential_id: Some("credential-456".to_string()),
        device_label: Some("Pippenz phone".to_string()),
        operator_label: Some("Pippenz".to_string()),
        controller_origin: Some("https://commander.example".to_string()),
        request_id: Some("request-789".to_string()),
        scopes: vec!["message:send".to_string()],
        operator_verified: true,
    };
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut sender = cas_types::Agent::new_with_role("ask-sender".into(), "patient-pelican-9".into(), cas_types::AgentRole::Supervisor);
    sender.factory_session = Some("factory-1".into());
    agents.register(&sender).unwrap();
    // The supervisor's ask, stored exactly as message.rs stores a
    // target='operator' Commander turn.
    let ask_payload = serde_json::to_string(&crate::factory::OperatorReplyPayload {
        answered_ids: Vec::new(),
        schema_version: 2,
        reply_to: None,
        message: "Fix in-train or ship with allowlist?".to_string(),
        summary: "ask".to_string(),
        device_id: "phone".to_string(),
        operator_label: Some("Pippenz".to_string()),
        kind: crate::factory::OperatorTurnKind::Ask,
        options: vec!["Fix in-train".into(), "Ship with allowlist".into()],
        attachments: Vec::new(),
        reply_to_session: None,
        task_id: Some("cas-operator-decision".into()),
    })
    .unwrap();
    let ask_id = queue
        .enqueue_urgent_with_outcome(
            "supervisor",
            "operator",
            &ask_payload,
            Some("factory-1"),
            Some("ask"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
        .id();
    queue.stamp_operator_reply(ask_id, "ask", &[]).unwrap();
    queue.stamp_recipient_device(ask_id, "phone").unwrap();
    let (_, history) = super::commander_history_turns(
        queue.as_ref(), vec![queue.queued_prompt(ask_id).unwrap().unwrap()], "factory-1", &Default::default(),
    ).unwrap();
    assert_eq!(history[0].notification_id, ask_id);
    assert_eq!(history[0].task_id.as_deref(), Some("cas-operator-decision"));
    assert_eq!(history[0].options, ["Fix in-train", "Ship with allowlist"]);

    let before = queue.message_delivery_report(ask_id).unwrap().unwrap();
    assert_eq!(before.confirmation_source, cas_store::ConfirmationSource::Unconfirmed);

    assert_eq!(queue.delivery_stalled_candidates("factory-1", 0, 0, 10).unwrap().iter().map(|row| row.id).collect::<Vec<_>>(), vec![ask_id]);
    queue.record_selected(ask_id).unwrap();
    queue.retry_operator_reply(ask_id, chrono::Utc::now() - chrono::Duration::seconds(1), true).unwrap();
    assert!(!queue.record_operator_reply_persisted(ask_id, "factory-1", "device-123").unwrap());
    assert_eq!(queue.peek_operator_replies("factory-1", 10).unwrap().len(), 1);
    // Same labels, device, session and text, but no authenticated principal.
    let mut claim = attribution.clone();
    claim.credential_id = None;
    let unverified = super::super::delivery::enqueue_commander_message(
        &cas_dir, "factory-1", "patient-pelican-9", "Fix in-train", None, false, Some(ask_id), &claim,
    ).unwrap().id();
    queue.mark_transport_delivered(unverified).unwrap();
    assert!(queue.verified_operator_replies_to(ask_id).unwrap().is_empty());
    let reply_id = super::super::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "patient-pelican-9",
        "Fix in-train",
        Some("Cassy Cloud message"),
        false,
        Some(ask_id),
        &attribution,
    )
    .unwrap()
    .id();

    assert_ne!(unverified, reply_id);
    assert_eq!(queue.verified_operator_replies_to(ask_id).unwrap()[0].id, reply_id);
    let queued = queue.peek_all(10).unwrap();
    let row = queued.iter().find(|row| row.id == reply_id).unwrap();
    assert_eq!(row.target, "patient-pelican-9");
    assert_eq!(
        row.prompt,
        format!("[CAS reply: explicitly acknowledges notification_id={ask_id}]\nFix in-train")
    );
    assert_eq!(row.origin.as_ref().and_then(cas_store::QueueOrigin::verified_device_id), Some("device-123"));
    let after = queue.message_delivery_report(ask_id).unwrap().unwrap();
    assert_eq!(after.confirmation_source, cas_store::ConfirmationSource::ExplicitAck);
    assert!(after.confirmed_at.is_some(), "the ask is confirmed by the operator's answer");
    assert!(after.delivered_at.is_none() && after.recipient_receipt.is_none());
    assert_eq!(queue.pending_count().unwrap(), 1, "only the answer is pending");
    assert!(queue.peek_operator_replies("factory-1", 10).unwrap().is_empty());
    assert!(queue.conversation_open_attention("factory-1", "phone").unwrap().is_empty());
    assert!(queue.delivery_stalled_candidates("factory-1", 0, 0, 10).unwrap().is_empty());
    assert!(queue.enqueue_delivery_stalled_bounce(ask_id, "factory-1", "stalled", "stalled").unwrap().is_none());


    // A reference that is not a supervisor→operator turn is refused, and
    // nothing is queued for it.
    let worker_row = queue
        .enqueue_urgent_with_outcome("supervisor", "worker-1", "work", Some("factory-1"), None, None, false, None)
        .unwrap()
        .id();
    for (reference, expected) in [
        (worker_row, "not a supervisor turn addressed to the operator"),
        (ask_id + 1_000, "does not exist"),
    ] {
        let error = super::super::delivery::enqueue_commander_message(
            &cas_dir,
            "factory-1",
            "patient-pelican-9",
            "Hold",
            None,
            false,
            Some(reference),
            &attribution,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(queue.peek_all(10).unwrap().len(), 2, "refused replies queue nothing");
}

/// cas-f65d: a Commander semantic message and the equivalent MCP
/// coordination message must differ only in authenticated sender metadata.
/// Once the daemon's real delivery receipt helper runs, both rows must have
/// the same provisional receipt and both remain recoverable by inbox_poll.
// app-test #[test]
pub fn commander_and_mcp_messages_have_queue_and_recipient_receipt_parity() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let attribution = crate::factory::protocol::MessageAttribution {
        device_id: Some("device-123".to_string()),
        credential_id: Some("credential-456".to_string()),
        device_label: Some("Pippenz phone".to_string()),
        operator_label: Some("Pippenz".to_string()),
        controller_origin: Some("https://commander.example".to_string()),
        request_id: Some("request-789".to_string()),
        scopes: vec!["message:send".to_string()],
        operator_verified: true,
    };

    let commander_id = super::super::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "worker-1",
        "Please checkpoint now",
        Some("checkpoint request"),
        false,
        None,
        &attribution,
    )
    .unwrap()
    .id();
    let mcp_id = queue
        .enqueue_urgent_with_outcome(
            "supervisor",
            "worker-1",
            "Please checkpoint now",
            Some("factory-1"),
            Some("checkpoint request"),
            None,
            false,
            None,
        )
        .unwrap()
        .id();

    let queued = queue.peek_all(10).unwrap();
    let commander = queued.iter().find(|row| row.id == commander_id).unwrap();
    let mcp = queued.iter().find(|row| row.id == mcp_id).unwrap();
    assert_eq!(commander.target, mcp.target);
    assert_eq!(commander.prompt, mcp.prompt);
    assert_eq!(commander.factory_session, mcp.factory_session);
    assert_eq!(commander.summary, mcp.summary);
    assert_eq!(commander.priority, mcp.priority);
    assert_eq!(commander.urgent, mcp.urgent);
    assert_eq!(commander.source, attribution.queue_source());
    assert_eq!(mcp.source, "supervisor");
    // cas-e8df: the hub-verified attribution becomes a PairedDevice origin
    // plus the durable operator columns; the MCP row carries neither.
    assert_eq!(
        commander.origin,
        Some(cas_store::QueueOrigin::PairedDevice {
            device_id: "device-123".to_string()
        })
    );
    assert_eq!(
        commander.operator,
        Some(cas_store::OperatorStamp {
            operator: "Pippenz".to_string(),
            device_id: "device-123".to_string(),
            device_label: "Pippenz phone".to_string(),
            scopes: vec!["message:send".to_string()],
            verified: true,
        })
    );
    assert_eq!(mcp.operator, None);

    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let commander_metadata: String = conn
        .query_row(
            "SELECT attribution_json FROM prompt_queue WHERE id = ?",
            [commander_id],
            |row| row.get(0),
        )
        .unwrap();
    let mcp_metadata: Option<String> = conn
        .query_row(
            "SELECT attribution_json FROM prompt_queue WHERE id = ?",
            [mcp_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&commander_metadata).unwrap(),
        serde_json::to_value(&attribution).unwrap()
    );
    assert_eq!(
        mcp_metadata, None,
        "MCP identity is not forged as Commander"
    );
    drop(conn);

    assert_eq!(
        queue
            .count_unseen_for_recipient("worker-1", Some("factory-1"))
            .unwrap(),
        2,
        "precondition: neither equivalent row has a receipt yet"
    );
    for id in [commander_id, mcp_id] {
        FactoryDaemon::record_transport_receipt(&*queue, id, "worker-1");
        queue.mark_transport_delivered(id).unwrap();
    }

    let commander_report = queue
        .message_delivery_report(commander_id)
        .unwrap()
        .unwrap();
    let mcp_report = queue.message_delivery_report(mcp_id).unwrap().unwrap();
    assert_eq!(commander_report.stage, cas_store::DeliveryStage::Delivered);
    assert_eq!(commander_report.stage, mcp_report.stage);
    assert!(commander_report.recipient_transport_at.is_some());
    assert!(mcp_report.recipient_transport_at.is_some());
    assert_eq!(
        queue
            .count_unseen_for_recipient("worker-1", Some("factory-1"))
            .unwrap(),
        0,
        "both transports own their first delivery claims"
    );
    assert_eq!(
        queue
            .poll_unseen_for_recipient("worker-1", Some("factory-1"), 20)
            .unwrap()
            .len(),
        0,
        "inbox_poll must not duplicate either delivered body"
    );
    assert!(
        queue
            .poll_unseen_for_recipient("worker-1", Some("factory-1"), 20)
            .unwrap()
            .is_empty(),
        "the poll claim must not re-serve either row"
    );
}

/// cas-1a54: the URGENT terminal arm was the one cas-b8ce missed.
///
/// `resolve_urgent_wake_probes` → `UrgentProbeAction::ConsumeRow` records
/// the daemon transport handoff. The recipient's explicit poll remains the
/// authoritative claim that prevents a later inbox replay.
///
/// Drives `consume_urgent_wake_row`, which IS what that arm calls, so
/// deleting the receipt from the pairing fails here.
// app-test #[test]
pub fn an_urgent_row_consumed_on_an_observed_wake_leaves_the_unread_view_cas_1a54() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let consumed = store
        .enqueue(
            "supervisor",
            "zen-merlin-47",
            "urgent: drop what you are doing",
        )
        .unwrap();
    // The vacuous-dedup guard (epic note 2026-08-07 23:19 item 2): a second
    // row for the SAME recipient that is never consumed. Without it, a
    // predicate that returned nothing for any reason — wrong recipient key,
    // stale cutoff, session filter — would let the post-condition below
    // pass while proving nothing. This row must still be eligible at the
    // end, so the zero we assert is a real, targeted zero.
    let untouched = store
        .enqueue(
            "supervisor",
            "zen-merlin-47",
            "a second, unconsumed urgent row",
        )
        .unwrap();

    assert_eq!(
        store
            .count_unseen_for_recipient("zen-merlin-47", None)
            .unwrap(),
        2,
        "precondition: both urgent rows start genuinely unread"
    );

    // Exactly what the ConsumeRow arm runs when the pane corroborates.
    FactoryDaemon::consume_urgent_wake_row(&store, consumed, "zen-merlin-47").unwrap();

    // Counted BEFORE polling: `poll_unseen_for_recipient` records its own
    // seen-receipts, so a count taken afterwards reads zero for reasons
    // that have nothing to do with this fix.
    assert_eq!(
        store
            .count_unseen_for_recipient("zen-merlin-47", None)
            .unwrap(),
        1,
        "exactly one row was retired, and the other is still owed"
    );

    let unseen_ids: Vec<i64> = store
        .poll_unseen_for_recipient("zen-merlin-47", None, 20)
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert!(
        !unseen_ids.contains(&consumed),
        "an urgent row whose wake was observed must not be re-served — that \
         contradiction IS the redelivery (notification 8480)"
    );
    assert_eq!(
        unseen_ids,
        vec![untouched],
        "the unconsumed sibling must still be eligible: it proves the predicate \
         is live and the assertion above is not vacuously satisfied"
    );
}

/// cas-1a54: the receipt must be keyed by the ROW's target, not the pane
/// the interrupt was typed into.
///
/// `resolve_urgent_wake_probes` only ever had the pane name to hand, and
/// for a row aimed at `supervisor` that is the generated supervisor pane
/// name. `unseen_for_recipient_predicate` joins
/// `prompt_queue_recipient_seen.recipient` against the polling name, so a
/// pane-keyed receipt would be silently inert — the row would look retired
/// in the receipt table and still be re-served. Hence
/// `UrgentWakeProbe::target`.
// app-test #[test]
pub fn the_urgent_receipt_is_keyed_by_row_target_not_pane_name_cas_1a54() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let pane_keyed = store
        .enqueue("golden-badger-59", "supervisor", "urgent: merge request")
        .unwrap();
    FactoryDaemon::consume_urgent_wake_row(&store, pane_keyed, "bright-spider-29").unwrap();
    assert_eq!(
        store
            .count_unseen_for_recipient("supervisor", None)
            .unwrap(),
        1,
        "a receipt written under the PANE name retires nothing — this is why the \
         probe has to carry the row's target"
    );

    let target_keyed = store
        .enqueue(
            "golden-badger-59",
            "supervisor",
            "urgent: second merge request",
        )
        .unwrap();
    FactoryDaemon::consume_urgent_wake_row(&store, target_keyed, "supervisor").unwrap();
    let unseen: Vec<i64> = store
        .poll_unseen_for_recipient("supervisor", None, 20)
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(
        unseen,
        vec![pane_keyed],
        "only the target-keyed row is retired; the pane-keyed one stays eligible"
    );
}
