use super::{
    ClaudeRedelivery, DeferredInboxOutcome, INBOX_DRAIN_TURN_WINDOW, PaneWakeState,
    RecipientWakeEvidence, ToolCallEvidence, TurnAwareRetry, UrgentWakeOutcome,
    claude_redelivery_decision_after_turn, claude_turn_aware_retry,
    claude_turn_aware_retry_with_evidence, deferred_inbox_drain_phase, deferred_inbox_outcome,
    idle_unacked_relay_due, wake_retry_due_to_turn_end, wake_starved_needs_supervisor,
};
use chrono::{Duration as Chrono, TimeZone, Utc};
use std::time::Duration;

/// cas-d1659 (AC2): "wake failed: reassign or recycle" is for a silent
/// recipient only. A worker still writing its transcript, holding a tool
/// call open, or still booting is busy, and its message waits for its
/// next turn instead of paging the supervisor.
// app-test #[test]
pub fn cas_d1659_only_a_silent_recipient_escalates_a_spent_wake_budget() {
    let busy = RecipientWakeEvidence {
        recently_active: true,
        awaiting_first_prompt: false,
    };
    let booting = RecipientWakeEvidence {
        recently_active: false,
        awaiting_first_prompt: true,
    };
    let silent = RecipientWakeEvidence::default();
    assert!(!wake_starved_needs_supervisor(busy));
    assert!(!wake_starved_needs_supervisor(booting));
    assert!(wake_starved_needs_supervisor(silent));
}

fn pane(silent_for: Duration) -> PaneWakeState {
    PaneWakeState {
        composer_dirty: false,
        ready_for_injection: true,
        silent_for: Some(silent_for),
        tool_call: ToolCallEvidence::Idle,
    }
}

// app-test #[test]
pub fn declined_wake_is_retried_when_the_recipients_turn_ends_cas_913c() {
    let written = Utc
        .with_ymd_and_hms(2026, 10, 2, 0, 15, 58)
        .single()
        .unwrap();

    // 00:15:58 — the pane is mid-turn, so the wake is declined.
    assert!(
        pane(Duration::from_millis(200))
            .veto_for_idle_recipient()
            .is_some(),
        "precondition: a rendering pane declines the wake"
    );

    // +0.86s — the inbox copy is drained and the busy pane has printed.
    // The row must stay pending: that output is the in-flight turn's.
    let drained = deferred_inbox_outcome(
        true,
        false,
        deferred_inbox_drain_phase(true, Duration::from_millis(860), INBOX_DRAIN_TURN_WINDOW),
    );
    assert_eq!(drained, DeferredInboxOutcome::DrainedProbing);
    assert_ne!(drained, DeferredInboxOutcome::HarnessConsumed);

    // Past the window it is handed to the nudge path, never consumed.
    assert_eq!(
        deferred_inbox_outcome(
            true,
            false,
            deferred_inbox_drain_phase(true, INBOX_DRAIN_TURN_WINDOW, INBOX_DRAIN_TURN_WINDOW),
        ),
        DeferredInboxOutcome::DrainedAwaitingWake
    );

    // While the turn runs, a transcript-backed retry waits for its end
    // instead of spending the budget on refusals...
    let mid_run = written + Chrono::seconds(10 * 60);
    assert_eq!(
        claude_turn_aware_retry(1, Some(true), false, Some(written), mid_run),
        TurnAwareRetry::Wait
    );
    // ...and right after the turn ends it waits for the pane to settle,
    // then re-offers at once.
    assert_eq!(
        claude_turn_aware_retry(1, Some(false), false, Some(written), mid_run),
        TurnAwareRetry::Wait
    );
    assert_eq!(
        claude_turn_aware_retry(2, Some(false), true, Some(written), mid_run),
        TurnAwareRetry::OfferNow
    );
    assert_eq!(
        claude_turn_aware_retry(1, None, true, Some(written), mid_run),
        TurnAwareRetry::UseCadence,
        "without a transcript the bounded cadence applies"
    );
    assert_eq!(
        claude_turn_aware_retry(
            1,
            Some(true),
            false,
            Some(written),
            written + Chrono::seconds(16 * 60)
        ),
        TurnAwareRetry::UseCadence,
        "a possibly wedged turn falls back to the cadence and its escalation"
    );

    // Before the turn ends the retry waits on its cooldown.
    let before_turn_end = written + Chrono::seconds(10);
    assert_eq!(
        claude_redelivery_decision_after_turn(false, 1, Some(written), before_turn_end, false),
        ClaudeRedelivery::Cooldown
    );

    // The turn ends; the retry is granted at once and the now-quiet pane
    // passes the wake gate: a wake attempt is made.
    let turn_end = written + Chrono::seconds(20);
    assert!(wake_retry_due_to_turn_end(Some(written), Some(turn_end)));
    assert_eq!(
        claude_redelivery_decision_after_turn(
            false,
            1,
            Some(written),
            turn_end + Chrono::seconds(3),
            true
        ),
        ClaudeRedelivery::Deliver
    );
    assert!(
        pane(Duration::from_secs(3)).is_safe_to_type_into(),
        "the idle pane accepts the retried wake"
    );

    // Still unread five minutes after the idle turn end: the supervisor
    // is told, once (the relay is keyed per message).
    let quiet = Some(Duration::from_secs(5 * 60));
    assert!(!idle_unacked_relay_due(
        turn_end + Chrono::seconds(4 * 60),
        written,
        Some(turn_end),
        quiet
    ));
    assert!(idle_unacked_relay_due(
        turn_end + Chrono::seconds(5 * 60),
        written,
        Some(turn_end),
        quiet
    ));
    assert!(
        !idle_unacked_relay_due(
            turn_end + Chrono::seconds(10 * 60),
            written,
            Some(turn_end),
            Some(Duration::from_secs(2))
        ),
        "a recipient working again is not idle"
    );
}

/// cas-5129: the wake budget is not spent on a Claude worker that is
/// visibly working through a long turn, or still booting its first
/// session. A long silent turn and a worker past its boot grace still fall
/// back to the cadence and its supervisor escalation.
// app-test #[test]
pub fn busy_or_booting_claude_recipient_keeps_its_wake_budget_cas_5129() {
    let declined = Utc
        .with_ymd_and_hms(2026, 10, 2, 22, 50, 0)
        .single()
        .unwrap();
    let active = RecipientWakeEvidence { recently_active: true, awaiting_first_prompt: false };
    let silent = RecipientWakeEvidence::default();
    let booting = RecipientWakeEvidence { recently_active: false, awaiting_first_prompt: true };

    // Mid-turn well past the 15-minute bound (a long build or test run):
    // still writing its transcript, so the message waits for the turn end.
    for minutes in [16, 30, 90] {
        let now = declined + Chrono::seconds(minutes * 60);
        for attempts in [1, 2] {
            assert_eq!(
                claude_turn_aware_retry_with_evidence(attempts, Some(true), false, Some(declined), now, active),
                TurnAwareRetry::Wait,
                "active mid-turn at +{minutes}m, attempt {attempts}"
            );
            // The same turn with no sign of progress is treated as wedged.
            assert_eq!(
                claude_turn_aware_retry_with_evidence(attempts, Some(true), false, Some(declined), now, silent),
                TurnAwareRetry::UseCadence
            );
        }
    }
    // Evidence never holds an idle, settled recipient: inside the bound it
    // is offered at once, past it the cadence offers it (no Wait).
    let within = declined + Chrono::seconds(5 * 60);
    assert_eq!(
        claude_turn_aware_retry_with_evidence(1, Some(false), true, Some(declined), within, active),
        TurnAwareRetry::OfferNow
    );
    let later = declined + Chrono::seconds(40 * 60);
    assert_eq!(
        claude_turn_aware_retry_with_evidence(1, Some(false), true, Some(declined), later, active),
        TurnAwareRetry::UseCadence
    );

    // No transcript yet: a worker inside its boot grace keeps its budget;
    // one without that evidence uses the cadence as before.
    let soon = declined + Chrono::seconds(45);
    assert_eq!(
        claude_turn_aware_retry_with_evidence(1, None, true, Some(declined), soon, booting),
        TurnAwareRetry::Wait
    );
    assert_eq!(
        claude_turn_aware_retry_with_evidence(1, None, true, Some(declined), soon, silent),
        TurnAwareRetry::UseCadence
    );
    // The first offer is never held back.
    for evidence in [active, silent, booting] {
        assert_eq!(
            claude_turn_aware_retry_with_evidence(0, Some(true), false, None, soon, evidence),
            TurnAwareRetry::UseCadence
        );
        assert_eq!(
            claude_turn_aware_retry_with_evidence(0, None, true, None, soon, evidence),
            TurnAwareRetry::UseCadence
        );
    }
    // Waiting spends nothing: with three cadence slots, a waiting
    // recipient never reaches StopUndelivered.
    assert_eq!(
        claude_redelivery_decision_after_turn(false, 2, Some(declined), later, false),
        ClaudeRedelivery::Deliver,
        "the cadence itself is unchanged once evidence stops holding it"
    );
}

/// The mid-turn wait spends no budget however long the turn runs (up to
/// the 15-minute bound), and the re-offer after the turn ends bypasses the
/// cadence while still honouring the attempt budget and acknowledgement.
// app-test #[test]
pub fn turn_aware_retry_waits_mid_turn_and_reoffers_once_the_turn_ends_cas_913c() {
    let declined = Utc
        .with_ymd_and_hms(2026, 10, 2, 0, 15, 58)
        .single()
        .unwrap();
    for minutes in [0, 1, 5, 14] {
        let now = declined + Chrono::seconds(minutes * 60 + 30);
        assert_eq!(
            claude_turn_aware_retry(1, Some(true), true, Some(declined), now),
            TurnAwareRetry::Wait,
            "mid-turn at +{minutes}m"
        );
        assert_eq!(
            claude_turn_aware_retry(1, Some(true), false, Some(declined), now),
            TurnAwareRetry::Wait
        );
    }

    let turn_end = declined + Chrono::seconds(8 * 60);
    let settled = turn_end + Chrono::seconds(3);
    assert_eq!(
        claude_turn_aware_retry(1, Some(false), true, Some(declined), settled),
        TurnAwareRetry::OfferNow
    );
    // The re-offer is granted inside what would have been a cadence
    // cooldown (attempt 2 waits 60s on the cadence)...
    assert_eq!(
        claude_redelivery_decision_after_turn(false, 2, Some(settled), settled, true),
        ClaudeRedelivery::Deliver
    );
    // ...but never past the budget or after an acknowledgement.
    assert_eq!(
        claude_redelivery_decision_after_turn(false, 3, Some(settled), settled, true),
        ClaudeRedelivery::StopUndelivered
    );
    assert_eq!(
        claude_redelivery_decision_after_turn(true, 1, Some(settled), settled, true),
        ClaudeRedelivery::StopAcknowledged
    );
    // A first offer (no decline yet) is never held.
    assert_eq!(
        claude_turn_aware_retry(0, Some(true), false, None, settled),
        TurnAwareRetry::UseCadence
    );
}

/// No transcript (a Claude session under an unresolvable config dir):
/// pane output while the wake was declined never consumes the row; only
/// the nudge the wake gate later delivers does. The idle relay falls back
/// to sustained pane silence.
// app-test #[test]
pub fn pane_output_after_a_declined_wake_never_consumes_without_a_transcript_cas_913c() {
    for elapsed_ms in [100, 860, 5_000, 14_900] {
        let phase = deferred_inbox_drain_phase(
            true,
            Duration::from_millis(elapsed_ms),
            INBOX_DRAIN_TURN_WINDOW,
        );
        assert_eq!(phase, UrgentWakeOutcome::Pending, "{elapsed_ms}ms");
        assert_ne!(
            deferred_inbox_outcome(true, false, phase),
            DeferredInboxOutcome::HarnessConsumed
        );
    }
    assert_eq!(
        deferred_inbox_drain_phase(false, Duration::from_millis(100), INBOX_DRAIN_TURN_WINDOW),
        UrgentWakeOutcome::Unobserved,
        "a vanished pane goes straight to the nudge/escalation path"
    );

    let written = Utc
        .with_ymd_and_hms(2026, 10, 2, 0, 15, 58)
        .single()
        .unwrap();
    let later = written + Chrono::seconds(6 * 60);
    assert!(idle_unacked_relay_due(
        later,
        written,
        None,
        Some(Duration::from_secs(5 * 60))
    ));
    assert!(!idle_unacked_relay_due(
        later,
        written,
        None,
        Some(Duration::from_secs(60))
    ));
    assert!(!idle_unacked_relay_due(
        written + Chrono::seconds(4 * 60),
        written,
        None,
        Some(Duration::from_secs(4 * 60))
    ));
}
