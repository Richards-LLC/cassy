use super::receipts::pending_deadline_narrative;
use cas_store::{DeliveryStage, InboxHandoffState};

/// The 15 minutes two supervisors spent watching "awaiting_delivery" must
/// now say how much of the budget is left.
#[test]
fn a_pending_row_states_how_long_before_it_is_abandoned() {
    let line = pending_deadline_narrative(
        DeliveryStage::Enqueued,
        None,
        None,
        Some(60),
        InboxHandoffState::NotHeld,
    );
    assert!(
        line.contains("abandoned as undeliverable in 840s"),
        "{line}"
    );
    assert!(line.contains("waited 60s of 900s"), "{line}");
}

/// Past the deadline the row is doomed, not in flight. Saying "still
/// pending" there is the claimed-green shape this task exists to remove.
/// cas-a1ed: messages 4189870, 4189912 and 4189924 were held because
/// their busy recipients' panes were never silent. Status said "PAST — the
/// sweep will mark this undeliverable" although no sweep abandons a row
/// held for a live recipient, so a supervisor read a delivery as lost.
#[test]
fn a_row_held_for_a_busy_recipient_is_not_on_the_abandonment_deadline_cas_a1ed() {
    for waited in [60, 1200] {
        let line = pending_deadline_narrative(
            DeliveryStage::Gated,
            Some(cas_store::PendingReason::GatedNotReady),
            Some(
                "wake deferred — pane busy, tool call in flight, operator composing, or wake slot taken",
            ),
            Some(waited),
            InboxHandoffState::HeldTeamsInbox,
        );
        assert!(line.contains("still pending"), "{line}");
        assert!(line.contains("next tool"), "{line}");
        assert!(!line.contains("abandoned as undeliverable"), "{line}");
        assert!(!line.contains("PAST"), "{line}");
        assert!(!line.contains("retry budget"), "{line}");
    }
}

#[test]
fn a_row_past_the_deadline_says_it_is_not_in_flight() {
    let line = pending_deadline_narrative(
        DeliveryStage::Enqueued,
        None,
        None,
        Some(1200),
        InboxHandoffState::NotHeld,
    );
    assert!(line.contains("PAST"), "{line}");
    assert!(line.contains("not still in flight"), "{line}");
}

#[test]
fn an_abandoned_row_names_its_reason_instead_of_reporting_progress() {
    let line = pending_deadline_narrative(
        DeliveryStage::Abandoned,
        None,
        Some("target no longer belongs to factory session"),
        Some(1800),
        InboxHandoffState::NotHeld,
    );
    assert!(line.contains("undeliverable"), "{line}");
    assert!(
        line.contains("target no longer belongs to factory session"),
        "{line}"
    );
    assert!(line.contains("will never be delivered"), "{line}");
}

#[test]
fn an_abandoned_row_without_a_recorded_reason_says_so() {
    let line = pending_deadline_narrative(
        DeliveryStage::Abandoned,
        None,
        None,
        None,
        InboxHandoffState::NotHeld,
    );
    assert!(line.contains("no reason was recorded"), "{line}");
}

/// cas-d1659: a busy recipient's parked row is still pending and will
/// surface; it is neither abandoned nor on the selection deadline.
#[test]
fn a_busy_recipient_row_says_it_is_pending_for_the_next_turn() {
    let line = pending_deadline_narrative(
        DeliveryStage::Gated,
        Some(cas_store::PendingReason::AwaitingBusyRecipient),
        Some("recipient busy: wake budget spent after 3 attempts"),
        Some(1200),
        InboxHandoffState::NotHeld,
    );
    assert!(line.contains("busy recipient: still pending"), "{line}");
    assert!(line.contains("next turn start or tool call"), "{line}");
    assert!(!line.contains("never be delivered"), "{line}");
    assert!(!line.contains("PAST"), "{line}");
    for detail in ["directed supervisor message burst debounce", "directed supervisor message held by sender-pair wake cap"] {
        let policy=pending_deadline_narrative(DeliveryStage::Gated,Some(cas_store::PendingReason::AwaitingBusyRecipient),Some(detail),Some(1200),InboxHandoffState::NotHeld);
        assert!(policy.contains("supervisor wake policy"),"{policy}");
        assert!(!policy.contains("busy recipient"),"a policy hold is not evidence the recipient works: {policy}");
    }

}

#[test]
fn a_delivered_row_adds_no_deadline_noise() {
    assert!(
        pending_deadline_narrative(
            DeliveryStage::Delivered,
            None,
            None,
            Some(30),
            InboxHandoffState::NotHeld
        )
        .is_empty()
    );
}
