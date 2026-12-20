use super::*;

// ---- cas-7a01 (GH #155): wake observability + turn-start surfacing ----

/// AC1. `wake: unobserved` used to be a constant with no backing column,
/// so a nudge that fired, one that failed and one that was never attempted
/// were the same string in `message_status`. Each must now round-trip.
#[test]
fn wake_attempt_states_round_trip_through_the_report() {
    let (_temp, store) = create_test_store();
    for (attempt, detail) in [
        (WakeAttempt::Fired, None),
        (WakeAttempt::Failed, Some("pane inject failed: broken pipe")),
        (WakeAttempt::NotAttempted, Some("idle gate declined")),
    ] {
        let id = store.enqueue("supervisor", "worker-a", "work").unwrap();
        store.record_wake_attempt(id, attempt, detail).unwrap();
        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.wake_attempt, attempt);
        assert_eq!(report.wake_attempt_detail.as_deref(), detail);
        assert!(
            report.wake_attempt_at.is_some(),
            "a recorded attempt must carry when it happened"
        );
    }
}

/// A row with no wake bookkeeping at all — every row written before this
/// column existed — must read as `NotAttempted`, never as a fired nudge.
#[test]
fn a_row_with_no_wake_record_reports_not_attempted() {
    let (_temp, store) = create_test_store();
    let id = store.enqueue("supervisor", "worker-a", "work").unwrap();
    let report = store.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.wake_attempt, WakeAttempt::NotAttempted);
    assert_eq!(report.wake_attempt_at, None);
}

/// A later pass that declines to nudge says nothing about a wake this row
/// already received. Letting it overwrite `Fired` would recreate the blind
/// spot the column exists to remove.
#[test]
fn a_later_non_attempt_cannot_erase_a_recorded_wake() {
    let (_temp, store) = create_test_store();
    let id = store.enqueue("supervisor", "worker-a", "work").unwrap();
    store
        .record_wake_attempt(id, WakeAttempt::Fired, None)
        .unwrap();
    store
        .record_wake_attempt(id, WakeAttempt::NotAttempted, Some("gate declined"))
        .unwrap();
    assert_eq!(
        store
            .message_delivery_report(id)
            .unwrap()
            .unwrap()
            .wake_attempt,
        WakeAttempt::Fired
    );
}

/// A genuine failure after a fired nudge IS newer information and must land.
#[test]
fn a_failure_after_a_fire_is_recorded() {
    let (_temp, store) = create_test_store();
    let id = store.enqueue("supervisor", "worker-a", "work").unwrap();
    store
        .record_wake_attempt(id, WakeAttempt::Fired, None)
        .unwrap();
    store
        .record_wake_attempt(id, WakeAttempt::Failed, Some("pane gone"))
        .unwrap();
    assert_eq!(
        store
            .message_delivery_report(id)
            .unwrap()
            .unwrap()
            .wake_attempt,
        WakeAttempt::Failed
    );
}

/// AC2/AC3, the reproduction. A message enqueued seconds AFTER the worker
/// drained its inbox to "No unread messages" is the exact shape reported in
/// GH #155: the drain consumed nothing because nothing had arrived yet, and
/// the row then had no path to the worker. It must surface at the next turn
/// start.
#[test]
fn a_message_arriving_just_after_a_drain_surfaces_at_the_next_turn() {
    let (_temp, store) = create_test_store();

    // The worker drains: empty inbox, exactly as the incident reported.
    let drained = store
        .poll_unseen_for_recipient("ready-cheetah-71", Some("session"), 10)
        .unwrap();
    assert!(drained.is_empty(), "precondition: the inbox drained empty");

    // The supervisor's message lands seconds later.
    let id = store
        .enqueue_with_session(
            "supervisor",
            "ready-cheetah-71",
            "start cas-7a01",
            "session",
        )
        .unwrap();

    // The worker takes its next turn.
    let surfaced = store
        .surface_unseen_for_recipient("ready-cheetah-71", Some("session"), 10)
        .unwrap();
    assert_eq!(
        surfaced.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![id],
        "a post-drain message must reach the worker's next turn"
    );
    // pin: the surfaced body is the durable next-turn contract.
    assert_eq!(surfaced[0].prompt, "start cas-7a01");
}

/// AC1's recipient-side half: once the hook has injected a row into a turn,
/// `message_status` reports an OBSERVED wake with concrete provenance —
/// not the blanket `unobserved` that made three incidents unreadable.
#[test]
fn a_hook_surfaced_row_reports_an_observed_wake_with_evidence() {
    let (_temp, store) = create_test_store();
    let id = store
        .enqueue_with_session("supervisor", "worker-a", "work", "session")
        .unwrap();

    let before = store.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(before.wake, ObservationStatus::Unobserved);

    store
        .surface_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();

    let after = store.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(after.wake, ObservationStatus::Observed);
    assert!(after.wake_observed_at.is_some());
    assert!(
        after.wake_evidence.is_some(),
        "an observed wake must name the artifact that proves it: {:?}",
        after.wake_evidence
    );
    assert_eq!(after.confirmation_source, ConfirmationSource::HookSurfaced);
    assert!(
        after.confirmation_source.is_recipient_claim(),
        "a per-message injection record is a claim about THIS message"
    );
}

/// An `inbox_poll` drain must NOT raise the wake observation: a recipient
/// that polled demonstrably took a turn on its own. Conflating the two
/// would make every healthy poll look like a rescued message.
#[test]
fn an_inbox_poll_drain_does_not_claim_an_observed_wake() {
    let (_temp, store) = create_test_store();
    let id = store
        .enqueue_with_session("supervisor", "worker-a", "work", "session")
        .unwrap();
    store
        .poll_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();
    let report = store.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.wake, ObservationStatus::Unobserved);
    assert_ne!(report.confirmation_source, ConfirmationSource::HookSurfaced);
}

#[test]
fn source_filtered_surface_leaves_unrelated_startup_mail_unread() {
    let (_temp, store) = create_test_store();
    let correction = store
        .enqueue_with_session(
            "bright-supervisor",
            "worker-a",
            "Do not touch the generated files.",
            "session",
        )
        .unwrap();
    let task_brief = store
        .enqueue_with_session(
            "director",
            "worker-a",
            "Start the pre-assigned task.",
            "session",
        )
        .unwrap();

    let surfaced = store
        .surface_unseen_from_sources_for_recipient(
            "worker-a",
            Some("session"),
            &["BRIGHT-SUPERVISOR"],
            10,
        )
        .unwrap();
    assert_eq!(
        surfaced.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![correction],
        "the transition gate must surface only the supervisor correction"
    );

    let still_unread = store
        .peek_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();
    assert_eq!(
        still_unread.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![task_brief],
        "the daemon-generated task brief must remain on its normal delivery path"
    );
}

/// The GH #124 / cas-ceae storm guard, stated as the supervisor required:
/// a receipted row is never injected again, on any later turn.
#[test]
fn a_receipted_row_is_never_injected_into_a_second_turn() {
    let (_temp, store) = create_test_store();
    store
        .enqueue_with_session("supervisor", "worker-a", "do it", "session")
        .unwrap();

    let first = store
        .surface_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();
    assert_eq!(first.len(), 1);

    for turn in 0..3 {
        let later = store
            .surface_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();
        assert!(
            later.is_empty(),
            "turn {turn} re-injected an already-surfaced row (the #124 storm)"
        );
    }
}

/// The other half of the same invariant: selection and receipt share one
/// transaction, so a single surfacing call can never hand back the same row
/// twice — no duplicate content within one turn.
#[test]
fn one_surfacing_call_never_returns_a_row_twice() {
    let (_temp, store) = create_test_store();
    for n in 0..5 {
        store
            .enqueue_with_session("supervisor", "worker-a", &format!("msg {n}"), "session")
            .unwrap();
    }
    let surfaced = store
        .surface_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();
    let mut ids: Vec<i64> = surfaced.iter().map(|r| r.id).collect();
    let total = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(
        ids.len(),
        total,
        "the same row was injected twice in one turn"
    );
    assert_eq!(total, 5);
}

/// Surfacing and polling must agree on what is deliverable: they are the
/// same rows read by two paths, so any eligibility drift would make a
/// message visible to one and invisible to the other.
#[test]
fn surfacing_and_polling_select_the_same_rows() {
    let (_temp, store) = create_test_store();
    let abandoned = store.enqueue("supervisor", "worker-a", "stale").unwrap();
    store
        .mark_abandoned(abandoned, Some("target gone"))
        .unwrap();
    let live = store
        .enqueue("supervisor", "worker-a", "real work")
        .unwrap();

    let surfaced = store
        .surface_unseen_for_recipient("worker-a", None, 10)
        .unwrap();
    assert_eq!(
        surfaced.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![live]
    );
}

/// A broadcast has one row and many recipients. One agent's turn must not
/// confirm it for peers who have never seen it.
#[test]
fn surfacing_a_broadcast_does_not_confirm_it_for_peers() {
    let (_temp, store) = create_test_store();
    let id = store
        .enqueue_with_session("supervisor", "all_workers", "stand down", "session")
        .unwrap();

    let first = store
        .surface_unseen_for_recipient("worker-a", Some("session"), 10)
        .unwrap();
    assert_eq!(first.len(), 1, "the first worker sees the broadcast");

    let report = store.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(
        report.confirmed_at, None,
        "one recipient's turn must not ack a broadcast for everyone"
    );

    let peer = store
        .surface_unseen_for_recipient("worker-b", Some("session"), 10)
        .unwrap();
    assert_eq!(peer.len(), 1, "a peer must still receive the broadcast");
}
