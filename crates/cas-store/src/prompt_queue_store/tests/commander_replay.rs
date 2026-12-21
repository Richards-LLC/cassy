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
}

#[test]
fn legacy_confirmations_reconcile_before_retry_and_expiry() {
    let (_temp, store) = create_test_store();
    let session = "legacy";
    let report = |id| store.message_delivery_report(id).unwrap().unwrap();
    let start = Utc::now();
    let due = start + chrono::Duration::seconds(60);
    let overdue = start - chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
    let legacy = |selected: DateTime<Utc>, verified: bool, reply_session: &str, bound: bool| {
        let id = store
            .enqueue_with_session("supervisor", "operator", "Proceed?", session)
            .unwrap();
        store.stamp_operator_reply(id, "ask", &[]).unwrap();
        let conn = store.conn.lock().unwrap();
        conn.execute("UPDATE prompt_queue SET highest_stage='confirmed', selected_at=?2,
            acked_at=?2, acked_via='explicit_ack', next_attempt_at=?3, delivery_attempts=2 WHERE id=?1",
            params![id, selected.to_rfc3339(), due.to_rfc3339()]).unwrap();
        // The rendered text intentionally disagrees with the durable binding.
        let text = if bound {
            "Yes".to_owned()
        } else {
            format!("[CAS reply: explicitly acknowledges notification_id={id}]\nYes")
        };
        conn.execute(
            "INSERT INTO prompt_queue(source,target,prompt,factory_session,operator_verified,
                origin_kind,operator_device_id,attribution_json)
             VALUES ('commander:desktop','lead',?1,?2,?3,'paired_device','desktop',?4)",
            params![
                text,
                reply_session,
                verified,
                bound.then(
                    || serde_json::json!({"in_reply_to": id, "reply_text":"Yes"}).to_string()
                )
            ],
        )
        .unwrap();
        id
    };
    let missing = legacy(start, true, session, false);
    let answered = legacy(start, true, session, true);
    let unverified = legacy(overdue, false, session, true);
    let other_session = legacy(overdue, true, "other", true);
    let late = legacy(overdue, true, session, true);
    let delivered = legacy(overdue, true, session, false);
    let unacked = legacy(start, true, session, true);
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET transport_delivered_at = ?2 WHERE id = ?1",
            params![delivered, start.to_rfc3339()],
        )
        .unwrap();
        conn.execute("UPDATE prompt_queue SET acked_at = NULL, acked_via = NULL, highest_stage = 'selected' WHERE id = ?",
            [unacked]).unwrap();
    }
    store.init().unwrap();
    assert_eq!(report(delivered).stage, DeliveryStage::Delivered);
    assert_eq!(report(delivered).delivered_at, Some(start));
    assert!(report(delivered).confirmed_at.is_none());
    let pending = report(missing);
    assert_eq!(pending.stage, DeliveryStage::Selected);
    assert!(pending.confirmed_at.is_none());
    assert_eq!(pending.selected_at, Some(start));
    assert_eq!(pending.retry.next_attempt_at, Some(due));
    assert_eq!(pending.retry.delivery_attempts, 2);
    assert!(
        store
            .peek_operator_replies_at(session, 10, start)
            .unwrap()
            .is_empty()
    );
    let selected = store.peek_operator_replies_at(session, 10, due).unwrap();
    assert_eq!(
        selected.iter().map(|row| row.id).collect::<Vec<_>>(),
        [missing]
    );
    let retry = due + chrono::Duration::seconds(30);
    store.retry_operator_reply(missing, retry, true).unwrap();
    assert_eq!(report(missing).retry.next_attempt_at, Some(retry));
    store
        .expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, due)
        .unwrap();
    assert_eq!(report(missing).stage, DeliveryStage::Selected);
    for id in [unverified, other_session] {
        assert_eq!(
            report(id).pending_reason,
            Some(PendingReason::OperatorDeliveryExpired)
        );
    }
    let deadline = start + chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
    store
        .expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, deadline)
        .unwrap();
    store.init().unwrap();
    assert_eq!(
        report(missing).pending_reason,
        Some(PendingReason::OperatorDeliveryExpired)
    );
    assert_eq!(report(missing).retry.delivery_attempts, 3);
    for id in [answered, late, unacked] {
        let settled = report(id);
        assert_eq!(settled.stage, DeliveryStage::Confirmed);
        assert!(settled.retry.next_attempt_at.is_none());
        assert!(settled.delivered_at.is_none() && settled.recipient_receipt.is_none());
        assert!(
            store
                .queued_prompt(id)
                .unwrap()
                .unwrap()
                .processed_at
                .is_some()
        );
    }
    let open = store.conversation_open_attention(session, "phone").unwrap();
    assert_eq!(
        open.iter().map(|row| row.id).collect::<Vec<_>>(),
        [missing, unverified, other_session, delivered]
    );
}

#[test]
fn shared_stall_and_expiry_show_only_unanswered_asks() {
    for reverse in [false, true] {
        let (_temp, store) = create_test_store();
        let session = "siblings";
        register_bounce_sender(&store, "supervisor", session);
        let inbox = || {
            store
                .peek_unseen_for_recipient("supervisor", Some(session), 10)
                .unwrap()
        };
        let report = |id| store.message_delivery_report(id).unwrap().unwrap();
        let ask = |text| {
            let id = store
                .enqueue_with_session("supervisor", "operator", text, session)
                .unwrap();
            store.stamp_operator_reply(id, "ask", &[]).unwrap();
            store.record_selected(id).unwrap();
            id
        };
        let stall = |id| {
            store
                .enqueue_delivery_stalled_bounce(
                    id,
                    session,
                    &format!("Delivery stalled notification_id={id}"),
                    &format!("Check notification_id={id}"),
                )
                .unwrap()
        };
        let one = ask("First?");
        let two = ask("Second?");
        let shared = stall(one).unwrap();
        assert!(stall(two).is_none());
        let expiry = report(two).selected_at.unwrap()
            + chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
        store
            .expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, expiry)
            .unwrap();
        let check = |ids: &[i64]| {
            let notices = inbox();
            assert_eq!(notices.len(), 2);
            for row in notices {
                for view in [&row.prompt, row.summary.as_ref().unwrap()] {
                    for id in [one, two] {
                        assert_eq!(
                            view.contains(&format!("notification_id={id}")),
                            ids.contains(&id),
                            "{view}"
                        );
                    }
                }
                // pin: both supervisor notices point to the actionable status lookup.
                assert!(row.prompt.contains("message_status"));
            }
        };
        check(&[one, two]);
        let (first, last) = if reverse { (two, one) } else { (one, two) };
        answer(&store, session, first);
        check(&[last]);
        assert_eq!(report(first).channel_stalled_notice_id, None);
        assert_eq!(report(last).channel_stalled_notice_id, Some(shared));
        assert_eq!(
            report(last).pending_reason,
            Some(PendingReason::OperatorDeliveryExpired)
        );
        answer(&store, session, last);
        assert!(inbox().is_empty());

        if !reverse {
            let claimed = ask("Claimed?");
            let notice = stall(claimed).unwrap();
            let seen = store
                .poll_named_for_recipient("supervisor", Some(session), &[notice])
                .unwrap();
            let sibling = ask("Later?");
            assert!(stall(sibling).is_none());
            assert!(report(sibling).delivery_stalled_notified_at.is_none());
            assert!(report(sibling).channel_stalled_notice_id.is_none());
            answer(&store, session, claimed);
            let history = store.queued_prompt(notice).unwrap().unwrap();
            assert_eq!(history.prompt, seen[0].prompt);
            assert_eq!(history.summary, seen[0].summary);
            assert!(stall(sibling).is_some());
        }
    }
}
