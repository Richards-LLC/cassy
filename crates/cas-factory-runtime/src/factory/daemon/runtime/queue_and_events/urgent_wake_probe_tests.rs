use super::{
    LIFECYCLE_RENUDGE_INTERVAL, LifecycleRedelivery, URGENT_WAKE_OBSERVE_WINDOW,
    UrgentProbeAction, UrgentWakeOutcome, classify_urgent_wake, lifecycle_redelivery_decision,
    row_needs_renudge_cadence, urgent_probe_action, urgent_wake_is_unresolved,
};
use std::time::{Duration, Instant};

/// The 7206 shape: the daemon broke the turn and typed the redirect at
/// 20:23:57, the pane produced nothing, and the recipient acted only on a
/// manual re-send. Before this task the row was stamped Delivered on the
/// strength of the write alone; now the verdict is `Unobserved`, which is
/// what keeps it pending.
#[test]
pub fn a_pane_that_never_reacts_resolves_unobserved() {
    assert_eq!(
        classify_urgent_wake(
            4_096,
            Some(4_096),
            URGENT_WAKE_OBSERVE_WINDOW,
            URGENT_WAKE_OBSERVE_WINDOW,
        ),
        UrgentWakeOutcome::Unobserved,
        "a frozen output counter across the whole window is not a granted turn"
    );
}

#[test]
pub fn a_pane_that_renders_after_the_interrupt_resolves_observed() {
    assert_eq!(
        classify_urgent_wake(
            4_096,
            Some(4_097),
            Duration::from_millis(120),
            URGENT_WAKE_OBSERVE_WINDOW
        ),
        UrgentWakeOutcome::Observed,
        "one byte of reaction is weak evidence, but it is evidence; the previous \
         rule was none at all"
    );
}

#[test]
pub fn silence_inside_the_window_is_not_yet_a_verdict() {
    assert_eq!(
        classify_urgent_wake(
            4_096,
            Some(4_096),
            URGENT_WAKE_OBSERVE_WINDOW / 2,
            URGENT_WAKE_OBSERVE_WINDOW,
        ),
        UrgentWakeOutcome::Pending,
        "declaring a wake missed before the harness has had time to render \
         would re-interrupt a worker that is about to answer"
    );
}

#[test]
pub fn a_pane_that_disappeared_mid_probe_resolves_unobserved() {
    assert_eq!(
        classify_urgent_wake(
            4_096,
            None,
            Duration::from_millis(10),
            URGENT_WAKE_OBSERVE_WINDOW
        ),
        UrgentWakeOutcome::Unobserved,
        "a dead pane will never produce the evidence, so the row must not be \
         left waiting on it"
    );
}

/// The verdict being right is worthless if the branch that consumes it is
/// inverted. `resolve_urgent_wake_probes` matches on exactly this mapping,
/// so an inverted arm fails here rather than in production as either a
/// re-run of 7206 (missed wake stamped delivered) or its mirror image
/// (observed wake never consumed, re-interrupting a working recipient).
#[test]
pub fn only_an_observed_wake_consumes_the_row() {
    assert_eq!(
        urgent_probe_action(UrgentWakeOutcome::Observed),
        UrgentProbeAction::ConsumeRow
    );
    assert_eq!(
        urgent_probe_action(UrgentWakeOutcome::Unobserved),
        UrgentProbeAction::HoldRowPending,
        "an unobserved wake must NOT consume the row — that is the 7206 defect"
    );
    assert_eq!(
        urgent_probe_action(UrgentWakeOutcome::Pending),
        UrgentProbeAction::KeepProbing
    );
}

/// The storm guard's real condition, as passed at the delivery-loop call
/// site. Pinned here because it is the third `bool` in a three-`bool`
/// argument list — the one shape where a transposition compiles cleanly.
#[test]
pub fn only_an_urgent_row_with_a_recorded_attempt_is_cadence_gated_for_wake() {
    assert!(urgent_wake_is_unresolved(true, true));
    assert!(
        !urgent_wake_is_unresolved(true, false),
        "an urgent row's FIRST interrupt must not be held back by the cadence"
    );
    assert!(
        !urgent_wake_is_unresolved(false, true),
        "an ordinary row carries the cadence for inbox reasons, not wake reasons; \
         conflating them would gate normal traffic behind the 60s interrupt clock"
    );
    assert!(!urgent_wake_is_unresolved(false, false));
}

/// End-to-end over the two extracted seams: an unobserved wake must both
/// hold the row AND be cadence-gated, because either one alone is a bug
/// (consume = 7206 again; ungated = a 10Hz re-interrupt storm).
#[test]
pub fn an_unobserved_wake_both_holds_the_row_and_gates_the_retry() {
    let outcome = classify_urgent_wake(
        4_096,
        Some(4_096),
        URGENT_WAKE_OBSERVE_WINDOW,
        URGENT_WAKE_OBSERVE_WINDOW,
    );
    assert_eq!(
        urgent_probe_action(outcome),
        UrgentProbeAction::HoldRowPending
    );
    assert!(row_needs_renudge_cadence(
        false,
        false,
        urgent_wake_is_unresolved(true, true)
    ));
}

/// An unobserved urgent wake leaves the row pending, and `process_prompt_queue`
/// re-selects pending rows every ~100ms. Without the cadence gate that is a
/// re-interrupt at 10Hz — the GH #119/#124 storm aimed at the one transport
/// that destroys the recipient's in-flight work. Simulate 10 minutes of
/// polling and assert the re-interrupt rate.
#[test]
pub fn an_unobserved_urgent_wake_cannot_storm_the_pane() {
    let start = std::time::Instant::now();
    let poll = Duration::from_millis(100);
    let total = Duration::from_secs(600);

    let mut last_attempt: Option<std::time::Instant> = None;
    let mut interrupts = 0usize;
    let mut elapsed = Duration::ZERO;
    while elapsed <= total {
        let now = start + elapsed;
        // The row is urgent and has a recorded attempt, i.e. its wake was
        // typed and never corroborated.
        let cadence_applies = row_needs_renudge_cadence(false, false, last_attempt.is_some());
        let may_deliver = !cadence_applies
            || matches!(
                lifecycle_redelivery_decision(
                    false,
                    last_attempt,
                    now,
                    LIFECYCLE_RENUDGE_INTERVAL,
                    0,
                ),
                LifecycleRedelivery::Deliver
            );
        if may_deliver {
            interrupts += 1;
            last_attempt = Some(now);
        }
        elapsed += poll;
    }

    assert!(
        interrupts <= 11,
        "10 minutes of polling produced {interrupts} interrupts; the cadence \
         contract allows at most one per {}s interval",
        LIFECYCLE_RENUDGE_INTERVAL.as_secs()
    );
    assert!(
        interrupts >= 2,
        "the redirect must still be RETRIED — holding it forever is the \
         stranding this task fixes, not a fix for it"
    );
}

#[test]
pub fn normal_watchdog_retries_idle_codex_then_flags_cas_6e76() {
    use super::{
        NORMAL_DELIVERY_MAX_NUDGES, NormalDeliveryProbeAction, NormalDeliveryTurnEvidence,
        normal_delivery_probe_action, normal_delivery_probe_due,
    };

    let start = Instant::now();
    assert!(
        !normal_delivery_probe_due(start, None, start + Duration::from_secs(20)),
        "inside the first window the probe reads no evidence at all"
    );
    // cas-badb (GH #1302): the first check is 30s after delivery.
    assert!(normal_delivery_probe_due(start, None, start + Duration::from_secs(30)));
    // cas-badb (GH #1302): a turnless recipient is re-woken at every
    // check until the nudges run out, never just once.
    for nudges in 0..NORMAL_DELIVERY_MAX_NUDGES {
        assert_eq!(
            normal_delivery_probe_action(NormalDeliveryTurnEvidence::NoTurn, nudges),
            NormalDeliveryProbeAction::RetryNormalNudge,
            "nudge {nudges} of {NORMAL_DELIVERY_MAX_NUDGES}"
        );
    }
    assert_eq!(
        normal_delivery_probe_action(NormalDeliveryTurnEvidence::TurnStarted, 1),
        NormalDeliveryProbeAction::Observed,
        "a recipient that takes a turn after a normal nudge retires the probe"
    );
    assert_eq!(
        normal_delivery_probe_action(NormalDeliveryTurnEvidence::NoTurn, NORMAL_DELIVERY_MAX_NUDGES),
        NormalDeliveryProbeAction::FlagSupervisor,
        "after the last nudge the stall is a supervisor-visible flag, never an auto-urgent"
    );
    assert_eq!(
        normal_delivery_probe_action(
            NormalDeliveryTurnEvidence::Unavailable {
                pane_output_grew: true
            },
            0,
        ),
        NormalDeliveryProbeAction::Observed,
        "without a readable transcript, post-delivery pane output stays the fallback"
    );
    assert_eq!(
        normal_delivery_probe_action(
            NormalDeliveryTurnEvidence::Unavailable {
                pane_output_grew: false
            },
            0,
        ),
        NormalDeliveryProbeAction::RetryNormalNudge
    );
}

/// cas-ac97 (GH #1153): the PTY echo of the injected text grows pane
/// output (measured in `cas-mux` pane test
/// `injected_echo_grows_pane_output_without_any_turn`). The old verdict
/// treated that growth as a surfaced message and retired the watchdog, so
/// an idle worker that never started a turn was neither nudged nor
/// flagged. With a transcript that records no turn, growth is ignored.
#[test]
pub fn echo_growth_without_a_transcript_turn_still_nudges_then_flags_gh_1153() {
    use super::{
        NormalDeliveryProbeAction, NormalDeliveryTurnEvidence, normal_delivery_probe_action,
    };

    let echo_only = NormalDeliveryTurnEvidence::NoTurn;
    assert_eq!(
        normal_delivery_probe_action(echo_only, 0),
        NormalDeliveryProbeAction::RetryNormalNudge
    );
    assert_eq!(
        normal_delivery_probe_action(echo_only, super::NORMAL_DELIVERY_MAX_NUDGES),
        NormalDeliveryProbeAction::FlagSupervisor
    );
    assert_eq!(
        normal_delivery_probe_action(NormalDeliveryTurnEvidence::RecipientBusy, 0),
        NormalDeliveryProbeAction::WaitForTurnBoundary,
        "a recipient still inside an earlier turn has the message queued; typing a \
         nudge into a working pane is not the fix"
    );
}

#[test]
pub fn transcript_turn_classification_gh_1153() {
    use super::{NormalDeliveryTurnEvidence, classify_normal_delivery_turn};
    use chrono::{Duration as Chrono, TimeZone, Utc};

    let delivered = Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap();
    let before = delivered - Chrono::seconds(30);
    let after = delivered + Chrono::seconds(1);
    assert_eq!(
        classify_normal_delivery_turn(delivered, None, Some(before), Some(before)),
        NormalDeliveryTurnEvidence::NoTurn,
        "idle since before delivery, nothing after: the GH #1153 shape"
    );
    assert_eq!(
        classify_normal_delivery_turn(delivered, None, None, None),
        NormalDeliveryTurnEvidence::NoTurn
    );
    assert_eq!(
        classify_normal_delivery_turn(delivered, None, Some(after), None),
        NormalDeliveryTurnEvidence::TurnStarted
    );
    assert_eq!(
        classify_normal_delivery_turn(delivered, Some(after), Some(before), Some(before)),
        NormalDeliveryTurnEvidence::TurnStarted,
        "a per-message match is a started turn even if the turn index lags"
    );
    assert_eq!(
        classify_normal_delivery_turn(delivered, None, Some(before), None),
        NormalDeliveryTurnEvidence::RecipientBusy
    );
    assert_eq!(
        classify_normal_delivery_turn(
            delivered,
            None,
            Some(before),
            Some(before - Chrono::seconds(5))
        ),
        NormalDeliveryTurnEvidence::RecipientBusy
    );
    assert_eq!(
        classify_normal_delivery_turn(delivered, None, Some(before), Some(after)),
        NormalDeliveryTurnEvidence::NoTurn,
        "the in-flight turn ended after delivery and no new turn carried the message"
    );
}

#[test]
pub fn watchdog_row_records_are_truthful_gh_1153() {
    use super::{
        NormalDeliveryTurnEvidence, normal_delivery_watchdog_flag_detail,
        normal_delivery_watchdog_nudge_record,
    };

    // cas-02e81c1a: a record never changes which transport carried the row.
    for typed in [true, false] {
        for (nudge, expected) in [
            (Ok(cas_mux::InjectOutcome::Delivered), cas_store::WakeAttempt::Fired),
            (Ok(cas_mux::InjectOutcome::DeferredComposerDirty), cas_store::WakeAttempt::Failed),
        ] {
            let (attempt, detail) = normal_delivery_watchdog_nudge_record(
                &nudge, NormalDeliveryTurnEvidence::NoTurn, typed,
            );
            assert_eq!(attempt, expected);
            assert_eq!(detail.starts_with(cas_store::PANE_DELIVERY_DETAIL_PREFIX), typed);
        }
        let flag = normal_delivery_watchdog_flag_detail(NormalDeliveryTurnEvidence::NoTurn, false, true, typed);
        assert_eq!(flag.starts_with(cas_store::PANE_DELIVERY_DETAIL_PREFIX), typed);
    }
}

#[test]
pub fn normal_delivery_watchdog_never_labels_the_supervisor_as_a_worker() {
    use super::normal_delivery_probe_targets_worker;

    assert!(!normal_delivery_probe_targets_worker(
        "supervisor-pane",
        "worker",
        "supervisor-pane"
    ));
    assert!(!normal_delivery_probe_targets_worker(
        "supervisor-pane",
        "supervisor",
        "other-supervisor-pane"
    ));
    assert!(normal_delivery_probe_targets_worker(
        "quiet-ibis",
        "quiet-ibis",
        "supervisor-pane"
    ));
}
