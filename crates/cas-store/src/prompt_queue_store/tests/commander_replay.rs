use super::*;

pub(super) fn answer(store: &SqlitePromptQueueStore, session: &str, id: i64) {
    let reply = format!("[CAS reply: explicitly acknowledges notification_id={id}]\nYes");
    store
        .enqueue_operator_message(
            "commander:Operator@desktop",
            "lead",
            &reply,
            Some(session),
            None,
            None,
            false,
            Some(&serde_json::json!({"in_reply_to": id, "reply_text": "Yes"})),
            &OperatorStamp {
                operator: "Operator".into(),
                device_id: "desktop".into(),
                device_label: "desktop".into(),
                scopes: vec!["message:send".into()],
                verified: true,
            },
        )
        .unwrap();
    store.ack(id).unwrap();
}

#[test]
fn delayed_commander_answer_retires_only_its_pending_alerts() {
    let (_temp, store) = create_test_store();
    let session = "factory-a";
    register_bounce_sender(&store, "supervisor", session);
    let ask = |text| {
        store
            .record_operator_turn(&OperatorTurn {
                source: "supervisor",
                target: "operator",
                prompt: text,
                factory_session: Some(session),
                metadata: OperatorTurnMetadata {
                    kind: Some("ask"),
                    recipient_device_id: Some("phone"),
                    origin: Some(&QueueOrigin::Daemon),
                    ..Default::default()
                },
            })
            .unwrap()
            .id()
    };
    let report = |id| store.message_delivery_report(id).unwrap().unwrap();
    let pending = || {
        store
            .peek_for_targets(&["supervisor"], Some(session), 10)
            .unwrap()
    };

    // Dec 21: a second device stores the ask. The addressed device
    // persists it only after the stall and expiry notices have queued.
    let id = ask("Proceed?");
    store.record_selected(id).unwrap();
    let start = report(id).selected_at.unwrap();
    let retry = start + chrono::Duration::seconds(60);
    store.retry_operator_reply(id, retry, true).unwrap();
    assert!(
        !store
            .record_operator_reply_persisted(id, session, "desktop")
            .unwrap()
    );
    assert_eq!(
        store.peek_operator_replies_at(session, 10, retry).unwrap()[0].id,
        id
    );
    store
        .enqueue_delivery_stalled_bounce(id, session, "stall", "stall")
        .unwrap()
        .unwrap();
    let expiry = start + chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
    store
        .expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, expiry)
        .unwrap();
    assert_eq!(
        report(id).pending_reason,
        Some(PendingReason::OperatorDeliveryExpired)
    );
    assert_eq!(pending().len(), 2);
    assert!(
        store
            .record_operator_reply_persisted(id, session, "phone")
            .unwrap()
    );
    let delayed = report(id);
    assert_eq!(delayed.stage, DeliveryStage::Delivered);
    assert!(delayed.confirmed_at.is_none());

    let missing = ask("Another decision?");
    store.record_selected(missing).unwrap();
    answer(&store, session, id);
    let confirmed = report(id).confirmed_at.unwrap();
    store.ack(id).unwrap();
    let answered = report(id);
    assert_eq!(answered.confirmed_at, Some(confirmed));
    assert_eq!(answered.delivered_at, delayed.delivered_at);
    assert!(answered.recipient_receipt.is_none());
    assert!(pending().is_empty());
    let later = expiry + chrono::Duration::hours(3);
    store
        .expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, later)
        .unwrap();
    assert!(
        store
            .peek_operator_replies_at(session, 10, later)
            .unwrap()
            .is_empty()
    );
    assert_eq!(report(id).retry.delivery_attempts, 1);
    assert_eq!(
        report(missing).pending_reason,
        Some(PendingReason::OperatorDeliveryExpired)
    );
    assert_eq!(pending().len(), 1);
    assert!(pending()[0].prompt.contains(&missing.to_string()));
    let open = store.conversation_open_attention(session, "phone").unwrap();
    assert_eq!(open.iter().map(|row| row.id).collect::<Vec<_>>(), [missing]);

    // Older senders carried the ask kind only in the wire payload.
    let sibling = store
        .enqueue_with_session(
            "supervisor",
            "operator",
            r#"{"kind":"ask","message":"Continue?"}"#,
            session,
        )
        .unwrap();
    store.ack(sibling).unwrap();
    assert!(report(sibling).confirmed_at.is_none());
    assert_eq!(
        store.peek_operator_replies(session, 10).unwrap()[0].id,
        sibling
    );

    // Answering the first ask must leave the sibling's only stall notice actionable.
    let second = ask("Ship?");
    let shared = store
        .enqueue_delivery_stalled_bounce(sibling, session, "stall", "stall")
        .unwrap()
        .unwrap();
    assert!(
        store
            .enqueue_delivery_stalled_bounce(second, session, "stall", "stall")
            .unwrap()
            .is_none()
    );
    answer(&store, session, sibling);
    assert!(pending().iter().any(|row| row.id == shared));
    assert_eq!(
        store.peek_operator_replies(session, 10).unwrap()[0].id,
        second
    );
    answer(&store, session, second);
    assert!(!pending().iter().any(|row| row.id == shared));
    assert_eq!(
        pending().len(),
        1,
        "the unrelated expiry is still actionable"
    );
}
