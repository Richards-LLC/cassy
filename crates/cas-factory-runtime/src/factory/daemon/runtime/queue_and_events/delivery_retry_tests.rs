use super::{
    CLAUDE_REDELIVERY_BASE_INTERVAL, CLAUDE_REDELIVERY_MAX_ATTEMPTS, ClaudeRedelivery,
    DeferredInboxOutcome, INBOX_DRAIN_TURN_WINDOW, LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
    LIFECYCLE_RENUDGE_INTERVAL, LifecycleRedelivery, UrgentWakeOutcome, claude_redelivery_decision,
    claude_redelivery_decision_after_turn, deferred_inbox_outcome, deferred_inbox_reaction_consumes,
    lifecycle_redelivery_decision, row_needs_renudge_cadence, wake_retry_due_to_turn_end,
};

// -----------------------------------------------------------------------
// cas-d732 (GH #119): one transition, one delivery per nudge interval
// -----------------------------------------------------------------------


// app-test #[test]
pub fn gh_751_non_acking_claude_dispatch_has_bounded_exponential_redelivery() {
    let start = chrono::DateTime::parse_from_rfc3339("2026-09-08T14:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let before_first_retry = start + chrono::Duration::seconds(29);
    assert_eq!(
        claude_redelivery_decision(false, 0, None, start),
        ClaudeRedelivery::Deliver
    );
    assert_eq!(
        claude_redelivery_decision(false, 1, Some(start), before_first_retry),
        ClaudeRedelivery::Cooldown,
        "the first retry waits for the base spacing"
    );
    let second = start + chrono::Duration::seconds(CLAUDE_REDELIVERY_BASE_INTERVAL.as_secs() as i64);
    assert_eq!(
        claude_redelivery_decision(false, 1, Some(start), second),
        ClaudeRedelivery::Deliver
    );
    assert_eq!(
        claude_redelivery_decision(false, 2, Some(second), second + chrono::Duration::seconds(59)),
        ClaudeRedelivery::Cooldown,
        "the second retry doubles the spacing"
    );
    let third = second + chrono::Duration::seconds(60);
    assert_eq!(
        claude_redelivery_decision(false, 2, Some(second), third),
        ClaudeRedelivery::Deliver
    );
    assert_eq!(
        claude_redelivery_decision(
            false,
            CLAUDE_REDELIVERY_MAX_ATTEMPTS,
            Some(third),
            third + chrono::Duration::days(1),
        ),
        ClaudeRedelivery::StopUndelivered,
        "a non-acking Claude worker must reach a terminal supervisor escalation"
    );
    assert_eq!(
        claude_redelivery_decision(true, 999, Some(third), third),
        ClaudeRedelivery::StopAcknowledged,
        "an explicit ack always wins over the retry budget"
    );
}

// app-test #[test]
pub fn a_completed_turn_bypasses_redelivery_cooldown_but_not_terminal_guards() {
    let start = chrono::DateTime::parse_from_rfc3339("2026-09-08T14:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let completed = start + chrono::Duration::seconds(1);
    let now = start + chrono::Duration::seconds(2);

    assert!(wake_retry_due_to_turn_end(Some(start), Some(completed)));
    assert!(!wake_retry_due_to_turn_end(Some(completed), Some(start)));
    assert_eq!(
        claude_redelivery_decision_after_turn(false, 1, Some(start), now, true),
        ClaudeRedelivery::Deliver,
        "the recipient's completed turn grants the pending wake immediately"
    );
    assert_eq!(
        claude_redelivery_decision_after_turn(
            false,
            CLAUDE_REDELIVERY_MAX_ATTEMPTS,
            Some(start),
            now,
            true,
        ),
        ClaudeRedelivery::StopUndelivered,
        "turn completion must not bypass the bounded retry budget"
    );
    assert_eq!(
        claude_redelivery_decision_after_turn(true, 1, Some(start), now, true),
        ClaudeRedelivery::StopAcknowledged,
        "an explicit ack must still stop the row"
    );
}

/// The reported storm, simulated on the decision the daemon actually
/// makes: a wake-eligible lifecycle row that never wakes the pane stays
/// pending, so `process_prompt_queue` re-selects it on EVERY 100ms poll.
/// Before this fix each of those passes re-delivered — ~50 byte-identical
/// blocks in one supervisor turn, and 9+ waves across the session.
// app-test #[test]
pub fn repeated_nudge_ticks_deliver_one_unanswered_transition_once_per_interval() {
    let interval = LIFECYCLE_RENUDGE_INTERVAL;
    let poll = std::time::Duration::from_millis(100);
    let start = std::time::Instant::now();

    let mut last_attempt: Option<std::time::Instant> = None;
    let mut delivered = 0usize;

    // Six minutes of polls — the live incident kept rows 3109/3110
    // pending for ~6.5 minutes.
    let ticks = (interval.as_millis() as u64 * 6) / poll.as_millis() as u64;
    for tick in 0..ticks {
        let now = start + poll * tick as u32;
        match lifecycle_redelivery_decision(false, last_attempt, now, interval, 0) {
            LifecycleRedelivery::Deliver => {
                delivered += 1;
                last_attempt = Some(now);
            }
            LifecycleRedelivery::Cooldown => {}
            LifecycleRedelivery::StopAcknowledged => {
                panic!("nothing acknowledged this transition")
            }
            LifecycleRedelivery::StopUndelivered => {
                panic!("budget is passed as 0 on every tick here — it cannot exhaust")
            }
        }
    }

    assert_eq!(
        delivered, 6,
        "an unanswered transition must re-nudge once per interval, not once per poll \
         (would have been {ticks} deliveries before cas-d732)"
    );
}

/// cas-7787 (GH #160), supervisor ruling 1: an undelivered lifecycle relay
/// whose supervisor NEVER returns must end as a visible failure — not as a
/// zombie that re-wakes forever, and not back into silence.
///
/// This is the gap the staleness suppressor cannot close: it only fires
/// when the task leaves the state, so a lane parked behind a supervisor
/// who never comes back had no terminal state at all. Drives the real
/// cadence across a simulated 60-minute absence and asserts the row stops
/// retrying at a bounded budget and lands on the failure arm.
// app-test #[test]
pub fn a_relay_whose_supervisor_never_returns_ends_as_a_failure_not_a_zombie() {
    let start = std::time::Instant::now();
    let poll = std::time::Duration::from_millis(100);
    let ticks = (LIFECYCLE_RENUDGE_INTERVAL.as_millis() as u64 * 60) / poll.as_millis() as u64;

    let mut attempts = 0u32;
    let mut last_attempt: Option<std::time::Instant> = None;
    let mut terminal = None;

    for tick in 0..ticks {
        let now = start + poll * tick as u32;
        // Never acked, never consumed: the supervisor is simply gone.
        match lifecycle_redelivery_decision(
            false,
            last_attempt,
            now,
            LIFECYCLE_RENUDGE_INTERVAL,
            attempts,
        ) {
            LifecycleRedelivery::Deliver => {
                attempts += 1;
                last_attempt = Some(now);
            }
            LifecycleRedelivery::Cooldown => {}
            LifecycleRedelivery::StopAcknowledged => {
                panic!("nothing ever acknowledged this relay")
            }
            LifecycleRedelivery::StopUndelivered => {
                terminal = Some(tick);
                break;
            }
        }
    }

    assert!(
        terminal.is_some(),
        "a relay nobody will ever read must terminate — it retried all {ticks} ticks \
         and never reached an end state (the zombie ruling 1 forbids)"
    );
    assert_eq!(
        attempts, LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
        "the retry budget must be spent exactly once before the failure arm"
    );
    // The failure arm stops active wakes. Current/unknown task messages
    // retain their body and an exhaustion detail for the next inbox poll;
    // a worker-death relay keeps its dedicated terminal failure report.
    assert_eq!(
        lifecycle_redelivery_decision(
            false,
            Some(start),
            start + LIFECYCLE_RENUDGE_INTERVAL * 100,
            LIFECYCLE_RENUDGE_INTERVAL,
            LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
        ),
        LifecycleRedelivery::StopUndelivered,
        "budget exhaustion must be terminal regardless of how much time has passed"
    );
}

// -----------------------------------------------------------------------
// cas-5c50 (GH #166): a stuck row logs O(retries), not O(poll ticks)
// -----------------------------------------------------------------------

/// The measured incident, replayed on the real predicates.
///
/// Message 7953 (source=director, target=clever-owl-55) wrote 16,604
/// `stage="inbox_drain_unsurfaced"` lines between 22:24:15Z and 22:54:20Z
/// on 2026-08-07 — a flat ~550/min (~9.2/s, i.e. the 100ms poll tick) that
/// never decayed and was ended only by the daemon shutting down 83ms after
/// the last line. It was 12.5% of every line the daemon wrote that day.
///
/// The cause was ORDERING, not policy: the `DrainedAwaitingWake` arm
/// emitted its `tracing::info!` before the cas-d732/cas-ceae re-nudge
/// cadence gate ran, so the gate correctly declined the re-nudge and the
/// line was printed anyway. This asserts the two counts the fix separates:
/// the arm is still entered every tick (that is the daemon's job), but an
/// announcement now costs an actual re-offer.
/// Replay a row that is drained-but-unsurfaced on every poll and count the
/// `stage="inbox_drain_unsurfaced"` lines it would emit.
///
/// `defer_to_cadence` switches the fix, following the `cas_ceae_guards`
/// idiom already used by [`replay_pending_inbox_row`]: `false` places the
/// announcement where the `DrainedAwaitingWake` arm used to emit it
/// (before the gate), `true` places it on the gate's `Deliver` arm. Both
/// arms of the same simulation, so the fix cannot be proven by a test that
/// would have passed anyway.
fn replay_drain_unsurfaced_announcements(
    minutes: u64,
    poll_ms: u64,
    defer_to_cadence: bool,
) -> usize {
    let poll = std::time::Duration::from_millis(poll_ms);
    let start = std::time::Instant::now();
    let mut announcements = 0usize;
    let mut attempts = 0u32;
    let mut last_attempt: Option<std::time::Instant> = None;

    for tick in 0..(minutes * 60 * 1000) / poll.as_millis() as u64 {
        let now = start + poll * tick as u32;

        // The row is re-selected and re-classified as drained-but-unsurfaced
        // on every pass: the harness filed the inbox copy and the pane never
        // spoke. This is the point the log line used to be emitted from.
        if !defer_to_cadence {
            announcements += 1;
        }

        // A row can only BE `DrainedAwaitingWake` if the daemon already
        // wrote it to an inbox — `deferred_inbox_outcome_for` returns
        // `Deliver` outright when `inbox_deferred_writes` has no entry — so
        // the cadence gate always governs this path. The fix depends on that
        // invariant (otherwise deferring the line would silence it), so it
        // is asserted rather than assumed.
        assert!(
            row_needs_renudge_cadence(false, true, false),
            "the re-nudge cadence must govern a drained-but-unsurfaced row"
        );

        match lifecycle_redelivery_decision(
            false,
            last_attempt,
            now,
            LIFECYCLE_RENUDGE_INTERVAL,
            attempts,
        ) {
            LifecycleRedelivery::Deliver => {
                if defer_to_cadence {
                    announcements += 1;
                }
                attempts += 1;
                last_attempt = Some(now);
            }
            LifecycleRedelivery::Cooldown => {}
            LifecycleRedelivery::StopAcknowledged => panic!("nothing acked this row"),
            LifecycleRedelivery::StopUndelivered => break,
        }
    }
    announcements
}

// app-test #[test]
pub fn a_never_surfaced_row_logs_once_per_retry_not_once_per_poll() {
    // The measured incident window: 30 minutes at the production 100ms poll.
    let before = replay_drain_unsurfaced_announcements(30, 100, false);
    let after = replay_drain_unsurfaced_announcements(30, 100, true);

    assert_eq!(
        after, LIFECYCLE_MAX_RENUDGE_ATTEMPTS as usize,
        "post-fix a stuck row announces once per real retry and then stops"
    );
    assert!(
        before > 11_000,
        "pre-fix the line rides the poll tick for the row's whole life — got {before}, the \
         same order as the 16,604 lines message 7953 actually wrote in this window"
    );
    assert!(
        after * 500 < before,
        "O(retries) must be orders of magnitude below O(poll ticks): {after} vs {before}"
    );
}

/// The distinction is not "fewer lines", it is a different variable.
///
/// Pre-fix the count is a function of the POLL INTERVAL — an implementation
/// detail no operator chose — so making the daemon more responsive makes
/// the logs proportionally worse. Post-fix it is a function of the RETRY
/// BUDGET, which is a deliberate policy number. Halving the poll interval
/// doubles the pre-fix count and leaves the post-fix count untouched.
// app-test #[test]
pub fn the_log_volume_stops_being_a_function_of_the_poll_interval() {
    let slow_before = replay_drain_unsurfaced_announcements(30, 200, false);
    let fast_before = replay_drain_unsurfaced_announcements(30, 100, false);
    let slow_after = replay_drain_unsurfaced_announcements(30, 200, true);
    let fast_after = replay_drain_unsurfaced_announcements(30, 100, true);

    assert!(
        fast_before >= slow_before * 2 - 2,
        "pre-fix, halving the poll interval must roughly double the lines: \
         {slow_before} -> {fast_before}"
    );
    assert_eq!(
        slow_after, fast_after,
        "post-fix the poll interval must not appear in the line count at all"
    );
    assert_eq!(fast_after, LIFECYCLE_MAX_RENUDGE_ATTEMPTS as usize);
}

/// The bound is not merely small — it is a CONSTANT. Doubling how long the
/// recipient stays stuck must not buy a single extra log line, which is
/// what makes the 464MB log day impossible rather than merely unlikely.
// app-test #[test]
pub fn the_log_bound_does_not_grow_with_how_long_a_row_stays_stuck() {
    let half_hour = replay_drain_unsurfaced_announcements(30, 100, true);
    let all_day = replay_drain_unsurfaced_announcements(24 * 60, 100, true);
    assert_eq!(
        half_hour, all_day,
        "30 minutes and 24 hours of being stuck must cost the same {half_hour} lines — \
         the bound is a constant, which is what makes the 464MB log day impossible \
         rather than merely unlikely"
    );
    assert_eq!(half_hour, LIFECYCLE_MAX_RENUDGE_ATTEMPTS as usize);
}

/// The bound must never pre-empt a real delivery: an acknowledged relay
/// stops as acknowledged, and a relay inside its budget keeps its normal
/// deliver/cooldown behaviour.
// app-test #[test]
pub fn the_retry_bound_does_not_pre_empt_delivery_or_acknowledgement() {
    let now = std::time::Instant::now();
    assert_eq!(
        lifecycle_redelivery_decision(true, None, now, LIFECYCLE_RENUDGE_INTERVAL, 999),
        LifecycleRedelivery::StopAcknowledged,
        "an acked relay is a success, not a failure, whatever its attempt count"
    );
    assert_eq!(
        lifecycle_redelivery_decision(
            false,
            None,
            now,
            LIFECYCLE_RENUDGE_INTERVAL,
            LIFECYCLE_MAX_RENUDGE_ATTEMPTS - 1,
        ),
        LifecycleRedelivery::Deliver,
        "the last attempt in the budget must still be attempted"
    );
}

/// The first pass always delivers: the fix throttles RETRIES, it must not
/// add latency to the push cas-f02b exists to provide.
// app-test #[test]
pub fn a_transitions_first_delivery_is_never_delayed() {
    assert_eq!(
        lifecycle_redelivery_decision(
            false,
            None,
            std::time::Instant::now(),
            LIFECYCLE_RENUDGE_INTERVAL,
            0,
        ),
        LifecycleRedelivery::Deliver,
        "a freshly queued lifecycle row must go out on the very next poll"
    );
}

/// Acknowledgement is terminal, not another cooldown: the live storm
/// continued through an explicit `message_ack` of the exact notification
/// ids, then through the triggering task being closed.
// app-test #[test]
pub fn acknowledged_transitions_stop_being_redelivered_forever() {
    let start = std::time::Instant::now();
    for elapsed in [
        std::time::Duration::ZERO,
        LIFECYCLE_RENUDGE_INTERVAL,
        LIFECYCLE_RENUDGE_INTERVAL * 100,
    ] {
        assert_eq!(
            lifecycle_redelivery_decision(
                true,
                Some(start),
                start + elapsed,
                LIFECYCLE_RENUDGE_INTERVAL,
                0,
            ),
            LifecycleRedelivery::StopAcknowledged,
            "an acked transition must never be re-nudged again, however long it has been"
        );
    }
}

/// The throttle is keyed per row, so two genuinely distinct transitions
/// parked in the same tick both reach the supervisor. Batching them into
/// one would trade a storm for a silent drop.
// app-test #[test]
pub fn distinct_transitions_do_not_share_a_cooldown() {
    let now = std::time::Instant::now();
    let mut attempts: std::collections::HashMap<i64, std::time::Instant> =
        std::collections::HashMap::new();

    for row_id in [6984_i64, 6985] {
        let decision = lifecycle_redelivery_decision(
            false,
            attempts.get(&row_id).copied(),
            now,
            LIFECYCLE_RENUDGE_INTERVAL,
            0,
        );
        assert_eq!(
            decision,
            LifecycleRedelivery::Deliver,
            "row {row_id} is its own transition and must not be suppressed by its sibling"
        );
        attempts.insert(row_id, now);
    }

    assert_eq!(
        lifecycle_redelivery_decision(
            false,
            attempts.get(&6984).copied(),
            now,
            LIFECYCLE_RENUDGE_INTERVAL,
            0,
        ),
        LifecycleRedelivery::Cooldown,
        "the same row inside the interval is exactly what must be held back"
    );
}

// -----------------------------------------------------------------------
// cas-ceae (GH #124 + #123): an inbox write the harness took IS delivery
// -----------------------------------------------------------------------


// app-test #[test]
pub fn claude_reaction_consumes_without_explicit_message_ack() {
    assert!(deferred_inbox_reaction_consumes(true, true));
    assert!(
        !deferred_inbox_reaction_consumes(true, false),
        "a drained inbox without a transcript reaction must remain pending"
    );
    assert!(
        !deferred_inbox_reaction_consumes(false, true),
        "a reaction cannot consume a row Cassy never deferred"
    );
}

/// Outcome of replaying one pending queue row across a window of daemon
/// polls while the recipient's harness drains its inbox on its own cadence.
#[derive(Debug)]
struct InboxStorm {
    /// Fresh copies appended into the recipient's inbox — i.e. how many
    /// times the message is injected into the recipient's context.
    copies: usize,
    /// Elapsed ms at which the queue row was finally consumed, if ever.
    consumed_after_ms: Option<u64>,
}

/// Replay the live incident shape (task note 18:02) as the daemon's own
/// decisions, with the two cas-ceae guards switchable so the same simulation
/// reproduces both the pre-fix flood and the post-fix contract.
///
/// Model of the transport, taken from the observed evidence:
/// - the daemon polls the queue every `poll_ms` (~100ms in production);
/// - the recipient's row stays pending because the wake is deferred (a busy
///   worker vetoes `delivery_should_nudge_pane` for its whole turn);
/// - the write is content-deduped only while OUR copy is still in the file;
/// - the harness DRAINS the file every `drain_every_ms`, removing our copy —
///   which silently re-arms the append.
///
/// cas-ef14 (GH #139) adds `pane_speaks_after_drain`: whether the
/// recipient's pane produces output once the harness has taken the copy.
/// `true` models a recipient that actually surfaced the message as a turn
/// (the busy worker of the original incident); `false` models the GH #139
/// shape where the harness filed the message into its own pending-message
/// store and the recipient stayed parked at its prompt.
fn replay_pending_inbox_row(
    poll_ms: u64,
    window_ms: u64,
    drain_every_ms: u64,
    is_supervisor_wake: bool,
    cas_ceae_guards: bool,
    pane_speaks_after_drain: bool,
) -> InboxStorm {
    let start = std::time::Instant::now();
    let mut copies = 0usize;
    let mut consumed_after_ms = None;
    let mut written_earlier = false;
    let mut copy_in_inbox = false;
    let mut last_attempt_ms: Option<u64> = None;
    let mut last_drain_ms = 0u64;

    let mut elapsed = 0u64;
    while elapsed <= window_ms {
        // The harness takes whatever is in the file on its own cadence.
        if elapsed >= last_drain_ms + drain_every_ms {
            last_drain_ms = elapsed;
            copy_in_inbox = false;
        }

        // Guard 1: an inbox write the harness took AND then surfaced as a
        // turn is delivery (cas-ceae + cas-ef14). Drain alone is not.
        let pane_turn = if copy_in_inbox {
            UrgentWakeOutcome::Pending
        } else if pane_speaks_after_drain {
            UrgentWakeOutcome::Observed
        } else if std::time::Duration::from_millis(elapsed) >= INBOX_DRAIN_TURN_WINDOW {
            UrgentWakeOutcome::Unobserved
        } else {
            UrgentWakeOutcome::Pending
        };
        let guard_outcome = deferred_inbox_outcome(written_earlier, copy_in_inbox, pane_turn);
        if cas_ceae_guards {
            match guard_outcome {
                DeferredInboxOutcome::HarnessConsumed => {
                    consumed_after_ms = Some(elapsed);
                    break;
                }
                // cas-ef14: drained but never surfaced — never re-write the
                // inbox, never consume; wait for the pane nudge.
                DeferredInboxOutcome::DrainedProbing
                | DeferredInboxOutcome::DrainedAwaitingWake => {
                    elapsed += poll_ms;
                    continue;
                }
                DeferredInboxOutcome::StillPending | DeferredInboxOutcome::Deliver => {}
            }
        }

        // Guard 2: the cas-d732 cadence, generalized past supervisor rows.
        let cadence_applies = if cas_ceae_guards {
            row_needs_renudge_cadence(is_supervisor_wake, written_earlier, false)
        } else {
            is_supervisor_wake
        };
        let may_deliver = !cadence_applies
            || match lifecycle_redelivery_decision(
                false,
                last_attempt_ms.map(|ms| start + std::time::Duration::from_millis(ms)),
                start + std::time::Duration::from_millis(elapsed),
                LIFECYCLE_RENUDGE_INTERVAL,
                0,
            ) {
                LifecycleRedelivery::Deliver => true,
                LifecycleRedelivery::Cooldown => false,
                LifecycleRedelivery::StopAcknowledged
                | LifecycleRedelivery::StopUndelivered => break,
            };

        if may_deliver {
            last_attempt_ms = Some(elapsed);
            // The write only appends when our copy is absent (dedup guard).
            if !copy_in_inbox {
                copies += 1;
                copy_in_inbox = true;
            }
            written_earlier = true;
        }

        elapsed += poll_ms;
    }

    InboxStorm {
        copies,
        consumed_after_ms,
    }
}

/// GH #124, the operator's screenshot: 5 real supervisor messages arrived as
/// "385 messages from @supervisor" and flooded the worker into forced
/// compaction. Two confirmed worker deaths in one hour.
///
/// The worker inbox had NO cadence protection at all (cas-d732 gated on
/// supervisor wake rows), so a row pending for 13 minutes was re-appended
/// once per harness drain — the file was observed rewritten with fresh
/// timestamps every ~2s.
// app-test #[test]
pub fn a_pending_worker_inbox_row_is_injected_exactly_once_cas_ceae() {
    let thirteen_minutes_ms = 13 * 60 * 1000;
    let before = replay_pending_inbox_row(100, thirteen_minutes_ms, 2_000, false, false, true);
    assert!(
        before.copies > 300,
        "the simulation must reproduce the reported flood before asserting the fix; \
         got {} copies",
        before.copies
    );
    assert_eq!(
        before.consumed_after_ms, None,
        "pre-fix the row was never consumed — that is why it stormed forever"
    );

    let after = replay_pending_inbox_row(100, thirteen_minutes_ms, 2_000, false, true, true);
    assert_eq!(
        after.copies, 1,
        "a worker may never receive more injected copies of one message than the \
         cadence contract allows (was {} copies)",
        before.copies
    );
    assert_eq!(
        after.consumed_after_ms,
        Some(2_000),
        "the row must be consumed on the first poll after the harness drains our copy"
    );
}

/// GH #123 is the SAME defect behind cas-d732's 60s throttle: the
/// supervisor's lifecycle pair (notification ids 3140/3141) stayed pending
/// 11.3 minutes and was re-appended after each inbox drain, so one
/// notification id landed twice in a single injected batch — and kept being
/// redelivered after the task it referred to had closed.
// app-test #[test]
pub fn a_pending_supervisor_lifecycle_row_stops_duplicating_per_batch_cas_ceae() {
    let eleven_minutes_ms = 11 * 60 * 1000 + 18_000;
    let before = replay_pending_inbox_row(100, eleven_minutes_ms, 2_000, true, false, true);
    assert!(
        before.copies > 1,
        "pre-fix the supervisor batch carried repeat copies of one transition; got {}",
        before.copies
    );

    let after = replay_pending_inbox_row(100, eleven_minutes_ms, 2_000, true, true, true);
    assert_eq!(
        after.copies, 1,
        "one transition, one injected copy — no duplicate notification id in a batch"
    );
    assert!(
        after.consumed_after_ms.is_some(),
        "the drained row must terminalize instead of outliving the task it names"
    );
}

/// The fix throttles REPEATS. A row nobody has written yet must go out on
/// the very next poll — cas-f02b/cas-45c4 exist to remove exactly that
/// latency, and the AC forbids trading a storm for a silent stall.
// app-test #[test]
pub fn the_first_delivery_of_a_worker_row_is_never_delayed_cas_ceae() {
    assert_eq!(
        deferred_inbox_outcome(false, false, UrgentWakeOutcome::Unobserved),
        DeferredInboxOutcome::Deliver,
        "a row this daemon has not written is plain first-time delivery"
    );
    assert_eq!(
        deferred_inbox_outcome(false, true, UrgentWakeOutcome::Observed),
        DeferredInboxOutcome::Deliver,
        "inbox contents cannot gate a row we never wrote"
    );
    assert!(
        !row_needs_renudge_cadence(false, false, false),
        "an ordinary worker message must reach its first delivery unthrottled"
    );
}

/// An unread copy still in the file means the recipient has NOT seen the
/// message: the row must stay pending (so the pane wake can still fire)
/// rather than being consumed as delivered.
// app-test #[test]
pub fn an_unread_inbox_copy_keeps_its_row_pending_cas_ceae() {
    assert_eq!(
        deferred_inbox_outcome(true, true, UrgentWakeOutcome::Unobserved),
        DeferredInboxOutcome::StillPending,
        "our copy is unread — consuming here would be the silent stall cas-f02b fixed"
    );
    assert_eq!(
        deferred_inbox_outcome(true, false, UrgentWakeOutcome::Observed),
        DeferredInboxOutcome::HarnessConsumed,
        "our copy is gone AND the pane spoke — the recipient surfaced it as a turn"
    );
    assert!(
        row_needs_renudge_cadence(false, true, false),
        "a worker row already written to an inbox is under the cadence contract"
    );
}

// -----------------------------------------------------------------------
// cas-ef14 (GH #139): the drain is not a turn
// -----------------------------------------------------------------------

/// The load-bearing regression. Four overnight incidents had this exact
/// shape: the daemon wrote the inbox copy, deferred the wake, saw the copy
/// disappear ~0.5s later (Claude Code's teammate watcher filing it into its
/// own pending-message store) and consumed the row on that alone. The
/// recipient stayed parked and the message was never surfaced — worst case
/// 2.5 hours, cleared only by an urgent interrupt.
// app-test #[test]
pub fn a_drained_but_unsurfaced_copy_must_not_consume_its_row_cas_ef14() {
    assert_eq!(
        deferred_inbox_outcome(true, false, UrgentWakeOutcome::Unobserved),
        DeferredInboxOutcome::DrainedAwaitingWake,
        "the harness filing our copy is not evidence the recipient took a turn — consuming \
         here is GH #139"
    );
    assert_eq!(
        deferred_inbox_outcome(true, false, UrgentWakeOutcome::Pending),
        DeferredInboxOutcome::DrainedProbing,
        "inside the observation window the row is held: neither re-written (GH #124 storm) \
         nor consumed (GH #139 stall)"
    );
    assert!(
        row_needs_renudge_cadence(false, true, false),
        "the drained-awaiting-wake retry must stay on the 60s cadence, not the 100ms poll"
    );
}

/// AC3 counterpart to the storm replay: with the recipient's pane silent
/// after the drain — the GH #139 shape — the fix must still emit exactly
/// ONE inbox copy (GH #124 stays fixed) while refusing to terminalize the
/// row (GH #139 is fixed). Silent limbo is what the pane nudge, retried on
/// the cadence, then resolves.
// app-test #[test]
pub fn a_silent_recipient_gets_one_copy_and_keeps_its_row_pending_cas_ef14() {
    let ten_minutes_ms = 10 * 60 * 1_000;
    let stalled = replay_pending_inbox_row(100, ten_minutes_ms, 2_000, false, true, false);
    assert_eq!(
        stalled.copies, 1,
        "a recipient that never surfaces the message must still receive exactly one copy — \
         re-writing is the GH #124 385x flood"
    );
    assert!(
        stalled.consumed_after_ms.is_none(),
        "the row must stay pending so the wake is still owed and `message_status` keeps \
         telling the sender the truth"
    );
}
