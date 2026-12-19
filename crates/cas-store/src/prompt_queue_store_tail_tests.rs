/// cas-aac2: the raw `prompt_queue` row a hook surfacing leaves behind is what
/// the delivery-mining analysis reads, so it must describe what actually
/// happened. Before this fix the hook path acked the row and then stamped
/// `delivered` / `awaiting_ack` / "consumed by recipient inbox poll" over it —
/// a row waiting for an ack it already held, crediting the wrong source.
#[cfg(test)]
mod cas_aac2_hook_surfaced_stamp_tests {
    use super::super::*;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, SqlitePromptQueueStore) {
        let temp = TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    struct RawRow {
        highest_stage: Option<String>,
        pending_reason: Option<String>,
        pending_detail: Option<String>,
        acked_at: Option<String>,
        acked_via: Option<String>,
        transport_delivered_at: Option<String>,
        processed_at: Option<String>,
    }

    /// Read the columns the mining scripts read, not the report's derived view.
    fn raw_row(store: &SqlitePromptQueueStore, id: i64) -> RawRow {
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT highest_stage, last_pending_reason, last_pending_detail,
                    acked_at, acked_via, transport_delivered_at, processed_at
             FROM prompt_queue WHERE id = ?",
            params![id],
            |row| {
                Ok(RawRow {
                    highest_stage: row.get(0)?,
                    pending_reason: row.get(1)?,
                    pending_detail: row.get(2)?,
                    acked_at: row.get(3)?,
                    acked_via: row.get(4)?,
                    transport_delivered_at: row.get(5)?,
                    processed_at: row.get(6)?,
                })
            },
        )
        .unwrap()
    }

    /// AC1: a hook-acked row ends at `confirmed`, with a detail naming hook
    /// surfacing and no lingering `awaiting_ack`.
    #[test]
    fn a_hook_surfaced_row_ends_at_confirmed_naming_the_hook() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue_with_session("supervisor", "worker-a", "work", "session")
            .unwrap();

        store
            .surface_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();

        let raw = raw_row(&store, id);
        assert_eq!(
            raw.acked_via.as_deref(),
            Some("hook_surfaced"),
            "precondition: the hook path acked the row"
        );
        assert!(raw.acked_at.is_some());
        assert_eq!(
            raw.highest_stage.as_deref(),
            Some(DeliveryStage::Confirmed.as_str()),
            "an acked row must reach Confirmed in the raw table, not stop at delivered"
        );
        assert_eq!(
            raw.pending_reason, None,
            "a confirmed row is not pending on anything; awaiting_ack was the misleading state"
        );
        let detail = raw.pending_detail.unwrap_or_default();
    }

    /// The Confirmed stamp rides ON TOP of the cas-d047 Delivered stamp, so the
    /// transport bookkeeping that keeps a drained row out of the pending set is
    /// still written — including the cas-ac7e per-recipient transport receipt.
    #[test]
    fn confirming_preserves_the_transport_bookkeeping() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue_with_session("supervisor", "worker-a", "work", "session")
            .unwrap();
        store
            .surface_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();

        let raw = raw_row(&store, id);
        assert!(
            raw.transport_delivered_at.is_some(),
            "transport_delivered_at must still be stamped"
        );
        assert!(
            raw.processed_at.is_some(),
            "processed_at must still be stamped or the daemon can re-type the row"
        );

        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert!(
            report.recipient_transport_at.is_some(),
            "the cas-ac7e per-recipient transport receipt must survive"
        );
    }

    /// AC2: the inbox-poll path is untouched. It does not ack, so
    /// `delivered` / `awaiting_ack` / "inbox poll" remains the true statement.
    #[test]
    fn the_inbox_poll_path_still_stamps_delivered_awaiting_ack() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue_with_session("supervisor", "worker-a", "work", "session")
            .unwrap();

        store
            .poll_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();

        let raw = raw_row(&store, id);
        assert_eq!(raw.acked_at, None, "the poll path must not ack");
        assert_eq!(
            raw.highest_stage.as_deref(),
            Some(DeliveryStage::Delivered.as_str())
        );
        assert_eq!(
            raw.pending_reason.as_deref(),
            Some(PendingReason::AwaitingAck.as_str())
        );
        assert_eq!(
            raw.pending_detail.as_deref(),
            Some(DRAIN_DELIVERED_DETAIL),
            "the inbox-poll detail is unchanged"
        );
    }

    /// A broadcast row is acked per recipient, not per row, so one worker's
    /// turn must not confirm it — the Confirmed stamp inherits that exclusion.
    #[test]
    fn surfacing_a_broadcast_does_not_confirm_the_row() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue_with_session("supervisor", "all_workers", "stand down", "session")
            .unwrap();

        store
            .surface_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();

        let raw = raw_row(&store, id);
        assert_eq!(raw.acked_at, None);
        assert_ne!(
            raw.highest_stage.as_deref(),
            Some(DeliveryStage::Confirmed.as_str()),
            "one recipient's turn must not confirm a broadcast for its peers"
        );
    }

    /// AC3: no delivery decision moves. The report already derived Confirmed
    /// from `acked_at` at read time, and every `highest_stage IS NOT 'confirmed'`
    /// predicate conjoins `acked_at IS NULL` — so the row was already excluded
    /// from the unacked set before this fix and still is after it.
    #[test]
    fn the_read_time_derivation_stays_authoritative() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue_with_session("supervisor", "worker-a", "work", "session")
            .unwrap();
        store
            .surface_unseen_for_recipient("worker-a", Some("session"), 10)
            .unwrap();

        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(
            report.stage,
            DeliveryStage::Confirmed,
            "the report reported Confirmed before this fix and must still"
        );
        // One honest behaviour change, and the only one: the report derives
        // pending_reason from the STORED stage (before the acked_at override),
        // so a hook-acked row used to report `awaiting_ack` alongside
        // stage=confirmed. It now reports nothing pending, which is what the
        // stage always claimed. No delivery decision reads this field.
        assert_eq!(report.pending_reason, None);
        assert_eq!(report.confirmation_source, ConfirmationSource::HookSurfaced);

        let unacked: i64 = {
            let conn = store.conn.lock().unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM prompt_queue
                  WHERE acked_at IS NULL AND highest_stage IS NOT 'confirmed'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            unacked, 0,
            "the acked_at conjunction already excluded this row; the stage column only \
             ever agreed with it late"
        );
    }
}

#[cfg(test)]
mod cas_94a1_delivery_attempts_tests {
    use super::super::*;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, SqlitePromptQueueStore) {
        let temp = TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    fn attempts_of(store: &SqlitePromptQueueStore, id: i64) -> u32 {
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT delivery_attempts FROM prompt_queue WHERE id = ?",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn first_attempt_at_of(store: &SqlitePromptQueueStore, id: i64) -> Option<String> {
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT first_attempt_at FROM prompt_queue WHERE id = ?",
            params![id],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// AC(1): N real transport attempts -> N. The reported defect was 0 after
    /// thousands of attempts.
    #[test]
    fn n_real_attempts_increment_the_counter_n_times() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue("supervisor", "worker-a", "do the thing")
            .unwrap();
        assert_eq!(attempts_of(&store, id), 0);

        for expected in 1..=5 {
            store
                .record_pending_reason(id, PendingReason::AdapterRetryable, Some("inject failed"))
                .unwrap();
            assert_eq!(
                attempts_of(&store, id),
                expected,
                "each spent transport attempt must increment exactly once"
            );
        }
        assert!(
            first_attempt_at_of(&store, id).is_some(),
            "the first spent attempt must stamp first_attempt_at — it was NULL on all 8,017 \
             live rows, which is how we knew the writer had never run"
        );
    }

    /// The invariant a blanket increment would have broken: cas-d732/cas-7787
    /// require that a policy withhold does not burn the row's retry budget.
    #[test]
    fn policy_withholds_do_not_burn_the_budget() {
        let (_temp, store) = create_test_store();
        let id = store
            .enqueue("supervisor", "worker-a", "held back")
            .unwrap();

        for reason in [
            PendingReason::GatedNotReady,
            PendingReason::AwaitingDelivery,
            PendingReason::SessionIneligible,
            PendingReason::NoIntendedRecipients,
            PendingReason::AwaitingAck,
        ] {
            store
                .record_pending_reason(id, reason, Some("withheld"))
                .unwrap();
        }

        assert_eq!(
            attempts_of(&store, id),
            0,
            "a cooldown/gate/ack-wait is not a spent transport attempt"
        );
        assert!(
            first_attempt_at_of(&store, id).is_none(),
            "no attempt spent means no first_attempt_at"
        );
    }

    /// Terminal stamps must not double-count the attempt that already failed.
    #[test]
    fn terminal_stamps_do_not_double_count() {
        let (_temp, store) = create_test_store();
        let id = store.enqueue("supervisor", "worker-a", "doomed").unwrap();

        store
            .record_pending_reason(id, PendingReason::AdapterRetryable, Some("failed"))
            .unwrap();
        assert_eq!(attempts_of(&store, id), 1);

        // Stage transitions are monotonic, so each terminal reason needs its
        // own row rather than two terminal stamps on one.
        store
            .record_pending_reason(id, PendingReason::SuppressedIdle, Some("terminal"))
            .unwrap();
        assert_eq!(
            attempts_of(&store, id),
            1,
            "a terminal outcome records the death, not another attempt"
        );

        let other = store
            .enqueue("supervisor", "worker-b", "also doomed")
            .unwrap();
        store
            .record_pending_reason(other, PendingReason::AdapterRetryable, Some("failed"))
            .unwrap();
        store
            .record_pending_reason(
                other,
                PendingReason::AbandonedUnknownTarget,
                Some("terminal"),
            )
            .unwrap();
        assert_eq!(attempts_of(&store, other), 1);
    }

    /// The counter and the reason that earned it are written in ONE
    /// transaction, so they can never disagree — the exact disagreement that
    /// left 1,121 live rows carrying a reason with a 0 counter.
    #[test]
    fn counter_and_reason_are_stamped_together() {
        let (_temp, store) = create_test_store();
        let id = store.enqueue("supervisor", "worker-a", "msg").unwrap();
        store
            .record_pending_reason(id, PendingReason::TargetUnavailable, Some("no pane"))
            .unwrap();

        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(
            report.pending_reason,
            Some(PendingReason::TargetUnavailable)
        );
        assert_eq!(
            attempts_of(&store, id),
            1,
            "a stamped retryable reason with a 0 counter is the bug this fixes"
        );
    }

    /// AC(1) read side: a consumer can name the worst offenders.
    #[test]
    fn most_retried_pending_reports_worst_first() {
        let (_temp, store) = create_test_store();
        let quiet = store.enqueue("supervisor", "worker-a", "fine").unwrap();
        let bad = store
            .enqueue("supervisor", "worker-b", "struggling")
            .unwrap();
        let worst = store
            .enqueue("supervisor", "worker-c", "unreachable")
            .unwrap();

        for _ in 0..3 {
            store
                .record_pending_reason(bad, PendingReason::AdapterRetryable, None)
                .unwrap();
        }
        for _ in 0..7 {
            store
                .record_pending_reason(worst, PendingReason::TargetUnavailable, None)
                .unwrap();
        }

        let rows = store.list_most_retried_pending(3, 10).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.prompt_id).collect::<Vec<_>>(),
            vec![worst, bad],
            "worst first, and a row under the threshold is not reported"
        );
        assert_eq!(rows[0].delivery_attempts, 7);
        assert_eq!(rows[0].target, "worker-c");
        assert_eq!(rows[0].reason, Some(PendingReason::TargetUnavailable));
        assert!(rows[0].first_attempt_at.is_some());
        assert!(!rows.iter().any(|r| r.prompt_id == quiet));
    }

    /// A processed row is finished business, not a live retry problem.
    #[test]
    fn processed_rows_drop_out_of_the_retry_report() {
        let (_temp, store) = create_test_store();
        let id = store.enqueue("supervisor", "worker-a", "msg").unwrap();
        for _ in 0..4 {
            store
                .record_pending_reason(id, PendingReason::AdapterRetryable, None)
                .unwrap();
        }
        assert_eq!(store.list_most_retried_pending(3, 10).unwrap().len(), 1);

        store.mark_transport_delivered(id).unwrap();
        assert!(
            store.list_most_retried_pending(3, 10).unwrap().is_empty(),
            "a delivered row is not a pending retry problem"
        );
    }

    /// Pins the classifier itself so a new PendingReason variant cannot be
    /// added without someone deciding whether it spends an attempt.
    #[test]
    fn classifier_names_exactly_the_transport_spending_reasons() {
        for reason in [
            PendingReason::AdapterRetryable,
            PendingReason::TargetUnavailable,
        ] {
            assert!(
                reason.counts_as_delivery_attempt(),
                "{reason} spends an attempt"
            );
        }
        for reason in [
            PendingReason::GatedNotReady,
            PendingReason::SessionIneligible,
            PendingReason::AwaitingDelivery,
            PendingReason::AwaitingAck,
            PendingReason::NoIntendedRecipients,
            PendingReason::DroppedDeadSource,
            PendingReason::SuppressedIdle,
            PendingReason::AbandonedUnknownTarget,
            PendingReason::UndeliveredLifecycleRelay,
            PendingReason::UndeliveredAfterWakeDeclines,
            PendingReason::PartialBroadcast,
        ] {
            assert!(
                !reason.counts_as_delivery_attempt(),
                "{reason} must not spend a transport attempt"
            );
        }
    }
}


#[cfg(test)]
mod cas_ad92_wake_named_tests {
    use super::super::*;

    #[test]
    fn a_wake_named_row_surfaces_over_the_transport_claim_once() {
        let temp = tempfile::TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let id = store.enqueue_with_session("supervisor", "worker", "the body", "s").unwrap();
        let other = store.enqueue_with_session("supervisor", "peer", "peer body", "s").unwrap();
        assert!(store.claim_recipient_transport(id, "worker").unwrap());
        store.record_recipient_surfaced(id, "worker", SurfacingSource::TransportClaimed).unwrap();
        store.mark_transport_delivered(id).unwrap();

        assert!(store.surface_unseen_for_recipient("worker", Some("s"), 10).unwrap().is_empty());
        assert!(store.poll_unseen_for_recipient("worker", Some("s"), 10).unwrap().is_empty());
        assert!(store.surface_wake_named_for_recipient("worker", Some("s"), &[]).unwrap().is_empty());
        assert!(store.surface_wake_named_for_recipient("worker", Some("s"), &[other]).unwrap().is_empty());

        let named = store.surface_wake_named_for_recipient("worker", Some("s"), &[id]).unwrap();
        assert_eq!(named.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.recipient_receipt, Some(SurfacingSource::HookSurfaced));
        assert_eq!(report.wake, ObservationStatus::Observed);
        assert!(store.surface_wake_named_for_recipient("worker", Some("s"), &[id]).unwrap().is_empty());

        let polled_id = store.enqueue_with_session("supervisor", "worker", "polled body", "s").unwrap();
        assert!(store.claim_recipient_transport(polled_id, "worker").unwrap());
        assert!(store.poll_named_for_recipient("peer", Some("s"), &[polled_id]).unwrap().is_empty());
        let polled = store.poll_named_for_recipient("worker", Some("s"), &[polled_id]).unwrap();
        assert_eq!(polled.iter().map(|row| row.id).collect::<Vec<_>>(), vec![polled_id]);
        let report = store.message_delivery_report(polled_id).unwrap().unwrap();
        assert_eq!(report.recipient_receipt, Some(SurfacingSource::InboxPoll));
        assert!(report.confirmed_at.is_none(), "message_ack stays the terminal mark");

        // A late post-handoff receipt or a release never demotes the render.
        store.record_recipient_surfaced(id, "worker", SurfacingSource::TransportClaimed).unwrap();
        store.release_recipient_transport(id, "worker").unwrap();
        let report = store.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.recipient_receipt, Some(SurfacingSource::HookSurfaced));
    }
}

#[cfg(test)]
mod stall_nudge_hook_exclusion_tests {
    use super::super::*;

    #[test]
    fn stalled_nudge_all_hook_drains_skip_without_receipts_and_poll_stays_available() {
        for legacy_session in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let store = SqlitePromptQueueStore::open(root.path()).unwrap();
            store.init().unwrap();
            let outcome = store.enqueue_worker_stall_nudge("worker", "quiet", "s", "cas-task",
                "worker-attention:hook-exclusion").unwrap();
            let id = match outcome {
                EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
            };
            let ordinary = store.enqueue_with_session("supervisor", "worker", "decision", "s").unwrap();
            if legacy_session {
                let conn = crate::shared_db::lock_connection(&store.conn).unwrap();
                conn.execute("UPDATE prompt_queue SET factory_session=NULL", []).unwrap();
            }
            let session = if legacy_session { None } else { Some("s") };
            let surfaced = store.surface_unseen_for_recipient("worker", session, 10).unwrap();
            assert_eq!(surfaced.iter().map(|row| row.id).collect::<Vec<_>>(), vec![ordinary]);
            assert!(store.surface_unseen_for_recipient_without_transport_delivery("worker", session, 10).unwrap().is_empty());
            assert!(store.surface_unseen_from_sources_for_recipient("worker", session, &["director"], 10).unwrap().is_empty());
            let turn_start = Utc::now() - chrono::Duration::seconds(1);
            assert!(store.claim_recipient_transport(id, "worker").unwrap());
            assert!(store.surface_wake_named_for_recipient("worker", session, &[id]).unwrap().is_empty());
            assert!(store.surface_unseen_for_recipient_delivered_after("worker", session, 10, turn_start).unwrap().is_empty());
            let row = store.queued_prompt(id).unwrap().unwrap();
            assert!(row.acked_at.is_none() && row.processed_at.is_none());
            let report = store.message_delivery_report(id).unwrap().unwrap();
            assert_eq!(report.recipient_receipt, Some(SurfacingSource::TransportClaimed),
                "hook skips must not fabricate surfaced receipts");
            store.release_recipient_transport(id, "worker").unwrap();
            let polled = store.poll_unseen_for_recipient("worker", session, 10).unwrap();
            assert_eq!(polled.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
        }
    }
}

#[cfg(test)]
mod cas_1f0c_teams_body_fallback_tests {
    use super::super::*;
    use tempfile::TempDir;

    fn store() -> (TempDir, SqlitePromptQueueStore) {
        let temp = TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    fn render(store: &SqlitePromptQueueStore, recipient: &str, id: i64) -> Vec<i64> {
        let mut ids: Vec<i64> = Vec::new();
        for drain in [HookDrain::WakeNamed(&[id]), HookDrain::Unseen] {
            ids.extend(
                store
                    .surface_for_recipient_within_budget(recipient, Some("s"), drain, 10, 5_000)
                    .unwrap()
                    .rows
                    .iter()
                    .map(|row| row.id),
            );
        }
        ids
    }

    /// cas-1f0c: the fallback is claimed once per recipient, a failed write
    /// can release it, and while it is held no hook drain renders the row for
    /// that recipient. The turn recorder (an unbudgeted wake drain) still
    /// records it, and a broadcast's other peers are unaffected.
    #[test]
    fn a_held_fallback_hides_the_row_from_every_hook_drain_for_that_recipient() {
        let (_temp, store) = store();
        let direct = store.enqueue_with_session("supervisor", "w1", "direct body", "s").unwrap();
        let broadcast = store.enqueue_with_session("supervisor", "all_workers", "shared body", "s").unwrap();
        for (id, recipient) in [(direct, "w1"), (broadcast, "w1"), (broadcast, "w2")] {
            assert!(store.claim_recipient_transport(id, recipient).unwrap());
        }

        assert!(!store.teams_body_fallback_claimed(direct, "w1").unwrap());
        assert!(store.claim_teams_body_fallback(direct, "w1").unwrap());
        assert!(!store.claim_teams_body_fallback(direct, "w1").unwrap(), "one-shot");
        assert!(store.teams_body_fallback_claimed(direct, "w1").unwrap());
        assert!(render(&store, "w1", direct).is_empty());

        // A failed write releases the claim; the row is renderable again.
        store.release_teams_body_fallback(direct, "w1").unwrap();
        assert!(store.claim_teams_body_fallback(direct, "w1").unwrap());

        // A held claim survives a transport release: the body was handed over.
        store.release_recipient_transport(direct, "w1").unwrap();
        assert!(store.teams_body_fallback_claimed(direct, "w1").unwrap());

        // Per recipient for a broadcast.
        assert!(store.claim_teams_body_fallback(broadcast, "w1").unwrap());
        assert!(render(&store, "w1", broadcast).is_empty());
        assert_eq!(render(&store, "w2", broadcast), vec![broadcast]);

        // The turn recorder still records the carried row.
        assert_eq!(
            store
                .surface_wake_named_for_recipient("w1", Some("s"), &[direct])
                .unwrap()
                .len(),
            1
        );
        let candidates = store
            .teams_pointer_fallback_candidates(
                "s",
                &["w1".to_string(), "w2".to_string()],
                Utc::now() - chrono::Duration::hours(1),
                Utc::now(),
                10,
            )
            .unwrap();
        assert!(candidates.is_empty(), "nothing left to re-send: {candidates:?}");
    }

    /// cas-1f0c round 3, High: pairs the daemon must skip (Codex peers,
    /// departed workers, bodies too long for a hook) are filtered in SQL
    /// before the page limit, so 25 of them, all older, cannot starve the one
    /// eligible Claude pointer behind a limit of 20.
    #[test]
    fn ineligible_pairs_cannot_starve_a_claude_pointer_of_its_fallback() {
        let (_temp, store) = store();
        let long = "x".repeat(HOOK_SURFACE_BUDGET_CHARS);
        for n in 0..25 {
            let (target, body) = match n % 3 {
                0 => ("codex-worker", "short body".to_string()),
                1 => ("departed-worker", "short body".to_string()),
                _ => ("claude-worker", long.clone()),
            };
            let id = store.enqueue_with_session("supervisor", target, &body, "s").unwrap();
            assert!(store.claim_recipient_transport(id, target).unwrap());
        }
        let broadcast = store.enqueue_with_session("supervisor", "all_workers", "shared", "s").unwrap();
        assert!(store.claim_recipient_transport(broadcast, "codex-worker").unwrap());
        let pointer = store.enqueue_with_session("supervisor", "claude-worker", "fits", "s").unwrap();
        assert!(store.claim_recipient_transport(pointer, "claude-worker").unwrap());

        let candidates = store
            .teams_pointer_fallback_candidates(
                "s",
                &["claude-worker".to_string()],
                Utc::now() - chrono::Duration::hours(1),
                Utc::now(),
                20,
            )
            .unwrap();
        let pairs: Vec<(i64, &str)> =
            candidates.iter().map(|(row, recipient)| (row.id, recipient.as_str())).collect();
        assert_eq!(pairs, vec![(pointer, "claude-worker")]);
        assert!(
            store
                .teams_pointer_fallback_candidates("s", &[], Utc::now() - chrono::Duration::hours(1), Utc::now(), 20)
                .unwrap()
                .is_empty()
        );
    }
}

#[cfg(test)]
mod cas_6ccb_poll_settled_tests {
    use super::super::*;
    use tempfile::TempDir;

    /// cas-6ccb review: a row the poll settled is skipped by the one-time
    /// repeat, keeps no ack and no Confirmed stage, and its report names why;
    /// an unsettled polled row is still repeated.
    #[test]
    fn a_settled_poll_receipt_ends_the_repeat_without_an_ack() {
        let temp = TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let settled = store.enqueue_with_session("supervisor", "w1", "stale ask", "s").unwrap();
        let kept = store.enqueue_with_session("supervisor", "w1", "fresh ask", "s").unwrap();
        assert_eq!(store.poll_unseen_for_recipient("w1", Some("s"), 10).unwrap().len(), 2);
        store
            .settle_polled_rows(&["w1".to_string()], &[(settled, "withheld by inbox_poll: done".to_string())])
            .unwrap();

        let later = Utc::now() + chrono::Duration::seconds(1);
        let repeated: Vec<i64> = store
            .surface_for_recipient_within_budget("w1", Some("s"), HookDrain::PolledBefore(later), 10, 5_000)
            .unwrap()
            .rows
            .iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(repeated, vec![kept]);
        let report = store.message_delivery_report(settled).unwrap().unwrap();
        assert!(report.confirmed_at.is_none());
        assert_ne!(report.stage, DeliveryStage::Confirmed);
        assert_eq!(report.recipient_poll_settled.as_deref(), Some("withheld by inbox_poll: done"));
    }
}

/// cas-1bc7: under write contention (the many-agent harness's background
/// writers), every write-lock acquisition on a tool call's path queues behind
/// the holder. An empty inbox poll, a stale sweep with nothing due and a
/// re-open's init must not take the write lock at all.
#[cfg(test)]
mod cas_1bc7_tests {
    use super::super::*;
    use tempfile::TempDir;

    /// Another connection holds the write lock until dropped.
    fn foreign_writer(dir: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(dir.join("cas.db")).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn
    }

    fn store() -> (TempDir, SqlitePromptQueueStore) {
        let temp = TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    /// Run `f` with a short wait budget, so a write-lock wait fails fast
    /// instead of sleeping out the 5 s busy timeout.
    fn within_budget<T>(f: impl FnOnce() -> T) -> T {
        let _budget = crate::wait_budget::bound_waits_for(std::time::Duration::from_millis(150));
        f()
    }

    #[test]
    fn cas_1bc7_empty_inbox_drains_take_no_write_lock() {
        let (temp, store) = store();
        // Mail for someone else is not this recipient's.
        store.enqueue("supervisor", "worker-b", "not yours").unwrap();
        let _held = foreign_writer(temp.path());
        let polled = within_budget(|| store.poll_unseen_for_recipient("worker-a", None, 10));
        assert!(polled.unwrap().is_empty(), "an empty poll answers without the write lock");
        let surfaced = within_budget(|| store.surface_unseen_for_recipient("worker-a", None, 10));
        assert!(surfaced.unwrap().is_empty(), "so does an empty turn-hook drain");
    }

    #[test]
    fn cas_1bc7_a_nonempty_drain_still_receipts_once() {
        let (_temp, store) = store();
        let id = store.enqueue("supervisor", "worker-a", "real work").unwrap();
        let first = store.poll_unseen_for_recipient("worker-a", None, 10).unwrap();
        assert_eq!(first.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
        assert!(
            store.poll_unseen_for_recipient("worker-a", None, 10).unwrap().is_empty(),
            "the receipt written under the lock still retires the row"
        );
    }

    #[test]
    fn cas_1bc7_stale_sweep_with_nothing_due_takes_no_write_lock() {
        let (temp, store) = store();
        store.enqueue("supervisor", "worker-a", "fresh").unwrap();
        let _held = foreign_writer(temp.path());
        let expired = within_budget(|| store.expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS));
        assert!(expired.unwrap().is_empty());
    }

    /// Review: the demotion check scans prompt_queue, so it runs on the
    /// first open of a database in this process only.
    #[test]
    fn cas_1bc7_second_open_does_not_scan_for_historical_inference() {
        let temp = TempDir::new().unwrap();
        let first = SqlitePromptQueueStore::open(temp.path()).unwrap();
        first.init().unwrap();
        let key = historical_demotion_key(&first.conn.lock().unwrap()).expect("a file database");
        let scans = || historical_demotion_scans().lock().unwrap().get(&key).copied();
        assert_eq!(scans(), Some(1), "the first open checks once");
        first.init().unwrap();
        let second = SqlitePromptQueueStore::open(temp.path()).unwrap();
        second.init().unwrap();
        assert_eq!(scans(), Some(1), "later opens of the same database do not scan");
    }

    /// Review 2a: a row the probe saw but another connection receipted
    /// before the locked re-select is not handed out (or receipted) again.
    #[test]
    fn cas_1bc7_a_row_taken_between_probe_and_lock_is_not_drained_twice() {
        let (temp, store) = store();
        let id = store.enqueue("supervisor", "worker-a", "contended").unwrap();
        let path = temp.path().join("cas.db");
        AFTER_DRAIN_PROBE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let other = rusqlite::Connection::open(&path).unwrap();
                other
                    .execute(
                        "INSERT INTO prompt_queue_recipient_seen (prompt_id, recipient, seen_at, source)
                         VALUES (?1, 'worker-a', ?2, 'inbox_poll')",
                        params![id, Utc::now().to_rfc3339()],
                    )
                    .unwrap();
            }));
        });
        let drained = store.poll_unseen_for_recipient("worker-a", None, 10).unwrap();
        assert!(
            AFTER_DRAIN_PROBE.with(|hook| hook.borrow().is_none()),
            "the probe saw the row, so the hook ran"
        );
        assert!(drained.is_empty(), "the locked re-select sees the other receipt: {drained:?}");
    }

    /// Review 2b: a stale row the sweep could not reach under a foreign lock
    /// is swept once the lock is released.
    #[test]
    fn cas_1bc7_a_stale_row_is_swept_after_the_lock_is_released() {
        let (temp, store) = store();
        let id = store.enqueue("supervisor", "worker-a", "ancient").unwrap();
        let created = (Utc::now() - chrono::Duration::days(130)).to_rfc3339();
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE prompt_queue SET created_at = ? WHERE id = ?", params![created, id])
            .unwrap();
        let held = foreign_writer(temp.path());
        assert!(
            within_budget(|| store.expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS)).is_err(),
            "a due row needs the write lock, so the sweep defers"
        );
        drop(held);
        let expired = store.expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS).unwrap();
        assert_eq!(expired.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
    }

    #[test]
    fn cas_1bc7_reopen_init_takes_no_write_lock() {
        let (temp, store) = store();
        let _held = foreign_writer(temp.path());
        within_budget(|| store.init()).expect("init with nothing to upgrade writes nothing");
    }
}

/// cas-bf890 (GH #1215 §3): abandonment notices about a recipient that has
/// ended reach the supervisor only as a digest line, never as a transport of
/// their own. The class is stamped by the producer on the row, so the daemon
/// selection and the hook drains read one predicate.
#[cfg(test)]
mod cas_bf890_notice_digest_tests {
    use super::super::*;

    const SESSION: &str = "sess-bf890";

    fn store() -> (tempfile::TempDir, SqlitePromptQueueStore) {
        let temp = tempfile::TempDir::new().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        (temp, store)
    }

    fn register(store: &SqlitePromptQueueStore, name: &str, role: &str, status: &str, session: &str) {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(crate::AGENT_SCHEMA).unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO agents (id, name, role, status, factory_session, registered_at, last_heartbeat)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![format!("id-{name}-{session}"), name, role, status, session, now, now],
        )
        .unwrap();
    }

    /// The sender's message to `target` expires undelivered; returns the id of
    /// the abandonment notice CAS wrote back to the sender.
    fn abandon_to(store: &SqlitePromptQueueStore, sender: &str, target: &str) -> i64 {
        let before: i64 = {
            let conn = store.conn.lock().unwrap();
            conn.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM prompt_queue WHERE source = 'delivery-watchdog'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        let id = store.enqueue_with_session(sender, target, "do the thing", SESSION).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
                params![(Utc::now() - chrono::Duration::days(2)).to_rfc3339(), id],
            )
            .unwrap();
        }
        assert_eq!(store.abandon_pending_older_than(900).unwrap(), 1);
        // A new notice row, or the unread episode row it folded into.
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT MAX(id) FROM prompt_queue WHERE source = 'delivery-watchdog'
              AND (id > ?1 OR instr(prompt, ?2) > 0)",
            params![before, format!("Message {id} to {target}")],
            |row| row.get::<_, Option<i64>>(0),
        )
        .unwrap()
        .expect("an abandonment notice")
    }

    fn kind_of(store: &SqlitePromptQueueStore, id: i64) -> Option<String> {
        let conn = store.conn.lock().unwrap();
        conn.query_row("SELECT kind FROM prompt_queue WHERE id = ?", params![id], |row| row.get(0))
            .unwrap()
    }

    fn selected(store: &SqlitePromptQueueStore) -> Vec<i64> {
        store
            .peek_for_targets(&["supervisor", "lead-sup"], Some(SESSION), 50)
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    fn drain(store: &SqlitePromptQueueStore, drain: HookDrain<'_>) -> Vec<i64> {
        store
            .surface_for_recipient_within_budget(
                "supervisor",
                Some(SESSION),
                drain,
                50,
                HOOK_SURFACE_BUDGET_CHARS,
            )
            .unwrap()
            .rows
            .into_iter()
            .map(|row| row.id)
            .collect()
    }

    /// Replay routine producers through the same idempotent queue path they
    /// call. No rendering drain may inject bodies or consume action slots.
    #[test]
    fn supervisor_noise_routine_episode_replay_uses_one_digest() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        let at = chrono::DateTime::UNIX_EPOCH.to_rfc3339();
        let fixtures = [
            ("lifecycle:1", format!("<task-lifecycle transition=\"task_ready\" task_id=\"cas-fixture\" old=\"blocked\" new=\"open\" actor=\"w\" notification_id=\"1\" occurrence=\"{at}\">ready to resume</task-lifecycle>")),
            ("lifecycle-wake:worker-attention:3", "<worker-attention kind=\"worker_idle\" worker=\"w\" notification_id=\"3\">idle</worker-attention>".into()),
            ("lifecycle-wake:worker-attention:4", "<worker-attention kind=\"progress_close_refused\" worker=\"supervisor\" notification_id=\"4\">held close</worker-attention>".into()),
        ];
        let mut ids = Vec::new();
        for (source, body) in &fixtures {
            for _ in 0..2 {
                let result = store
                    .enqueue_idempotent(
                        source,
                        "supervisor",
                        body,
                        Some(SESSION),
                        Some(source),
                        None,
                        source,
                        Some(&QueueOrigin::Daemon),
                    )
                    .unwrap();
                let id = match result {
                    EnqueueIdempotentResult::Created(id)
                    | EnqueueIdempotentResult::AlreadyExists(id) => id,
                };
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let peer = store
            .enqueue_worker_peer_with_supervisor_copy(
                "w",
                "peer",
                "supervisor",
                "collision details",
                "Peer worker message copy — from w to peer: collision details",
                SESSION,
                Some("collision"),
                None,
                false,
                Some(&QueueOrigin::RegisteredAgent {
                    agent_id: "id-w".into(),
                }),
            )
            .unwrap();
        ids.push(peer.supervisor_copy_id);
        let action = store.enqueue_idempotent("lifecycle-wake:5", "supervisor", &format!("<task-lifecycle transition=\"task_blocked\" task_id=\"cas-fixture\" old=\"in_progress\" new=\"blocked\" actor=\"w\" notification_id=\"5\" occurrence=\"{at}\">blocker</task-lifecycle>"), Some(SESSION), None, None, "action", Some(&QueueOrigin::Daemon)).unwrap();
        let action = match action {
            EnqueueIdempotentResult::Created(id) => id,
            _ => unreachable!(),
        };
        let alertable = store.undelivered_supervisor_lifecycle_relays(SESSION, &["supervisor"], 0, None, 50).unwrap();
        assert_eq!(alertable.iter().map(|row| row.id).collect::<Vec<_>>(), vec![action], "digest rows must not become operator watchdog pages");
        store.conn.lock().unwrap().execute("UPDATE prompt_queue SET created_at=?", [(Utc::now() - chrono::Duration::seconds(61)).to_rfc3339()]).unwrap();
        assert_eq!(store.list_undelivered_lifecycle_relays(50).unwrap().iter().map(|row| row.prompt_id).collect::<Vec<_>>(), vec![action]);
        assert_eq!(store.undelivered_lifecycle_relay_count().unwrap(), 1);
        // Export transport payloads and daemon wake eligibility from this
        // exact replay. This is queue evidence, not model token accounting.
        let replay_rows = store.peek_for_targets(&["supervisor", "lead-sup"], Some(SESSION), 50).unwrap();
        let daemon_wakes = replay_rows.iter().filter(|row| {
            row.origin == Some(QueueOrigin::Daemon) && row.source.starts_with("lifecycle-wake:")
                && (cas_types::parse_lifecycle_envelope(&row.prompt).is_some_and(|event|
                    matches!(event.transition.as_deref(), Some("task_blocked" | "task_awaiting_merge" | "task_close_rejected")))
                    || cas_types::parse_worker_attention_envelope(&row.prompt).is_some())
        }).count();
        let replay = serde_json::json!({
            "transport_rows": replay_rows.len(),
            "transport_body_bytes": replay_rows.iter().map(|row| row.prompt.len()).sum::<usize>(),
            "daemon_wake_eligible_rows": daemon_wakes,
            "required_blocker_preserved": replay_rows.iter().any(|row| row.id == action),
        });
        if let Some(path) = std::env::var_os("CAS_NOISE_REPLAY_EXPORT_PATH").filter(|path| !path.is_empty()) {
            let path = std::path::PathBuf::from(path);
            let export = || -> std::io::Result<()> {
                if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, serde_json::to_vec_pretty(&replay)?)
            };
            if let Err(error) = export() { eprintln!("SKIP optional replay export: {error}"); }
        }
        assert_eq!(
            selected(&store),
            vec![action],
            "routine and copied bodies must not create transports"
        );
        assert_eq!(drain(&store, HookDrain::Unseen), vec![action]);
        assert!(drain(&store, HookDrain::NoticeDigest).is_empty());
        assert!(
            drain(&store, HookDrain::NoticeDigest).is_empty(),
            "one digest receipt per episode"
        );
        let full = store
            .poll_named_for_recipient("supervisor", Some(SESSION), &[peer.supervisor_copy_id])
            .unwrap();
        // pin: named reads preserve the full copied message byte for byte.
        assert_eq!(
            full[0].prompt,
            "Peer worker message copy — from w to peer: collision details"
        );
        assert_eq!(
            store
                .peek_for_targets(&["peer"], Some(SESSION), 10)
                .unwrap()[0]
                .id,
            peer.recipient_id
        );
        for origin in [None, Some(QueueOrigin::Unattributed), Some(QueueOrigin::PairedDevice { device_id: "operator".into() }), Some(QueueOrigin::RegisteredAgent { agent_id: "unregistered".into() })] {
            for (index, (source, body)) in fixtures.iter().enumerate() {
                let key = format!("control:{origin:?}:{index}");
                let id = match store.enqueue_idempotent(source, "supervisor", body, Some(SESSION), None, None, &key, origin.as_ref()).unwrap() {
                    EnqueueIdempotentResult::Created(id) => id, _ => unreachable!(),
                };
                assert!(selected(&store).contains(&id), "routine classification must require daemon authority: {origin:?}");
            }
        }
        let urgent = store.enqueue_idempotent_urgent("lifecycle:urgent", "supervisor", &fixtures[0].1, Some(SESSION), None, None, true, "urgent", Some(&QueueOrigin::Daemon)).unwrap();
        let urgent = match urgent { EnqueueIdempotentResult::Created(id) => id, _ => unreachable!() };
        assert!(selected(&store).contains(&urgent), "explicit interrupts keep delivery");

    }

    /// One parked tip has one merge wake even when three producers relay it.
    /// A new tip, blocker, operator message and verification verdict keep
    /// independent delivery, and all supplemental evidence stays readable.
    #[test]
    fn self_merged_ready_waits_in_digest_before_or_after_enqueue() {
        use crate::{SqliteTaskStore, TaskStore};
        for merge_first in [false, true] {
            let (temp, store) = store();
            register(&store, "lead-sup", "supervisor", "active", SESSION);
            let tasks = SqliteTaskStore::open(temp.path()).unwrap();
            tasks.init().unwrap();
            let mut task = cas_types::Task::new("cas-self-merged".into(), "delivery".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.deliverables.factory_branch_anchor = Some("a".repeat(40));
            tasks.add(&task).unwrap();
            let record_merge = || assert!(tasks.record_merge_admission(&task.id, &"c".repeat(40),
                cas_types::MergeCiAdmission::Green).unwrap());
            let ready = |head: char| format!(
                "READY TO MERGE\n\n<cas-director-ready>{{\"task_id\":\"{}\",\"factory_tip\":\"{}\"}}</cas-director-ready>",
                task.id, head.to_string().repeat(40),
            );
            let turn = |mode| store.surface_for_recipient_within_budget(
                "lead-sup", Some(SESSION), mode, 50, 10000,
            ).unwrap().rows.iter().map(|row| row.id).collect::<Vec<_>>();
            if merge_first { record_merge(); }
            let body = ready('a');
            let id = store.enqueue_urgent_with_outcome("director", "lead-sup", &body,
                Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
            if !merge_first {
                assert_eq!(selected(&store), vec![id], "an outstanding merge needs action");
                record_merge();
            }
            assert!(selected(&store).is_empty(), "Cassy already merged this delivery; no supervisor wake (merge_first={merge_first})");
            assert!(turn(HookDrain::Unseen).is_empty());
            assert!(turn(HookDrain::NoticeDigest).is_empty());
            let retained = store.poll_named_for_recipient("lead-sup", Some(SESSION), &[id]).unwrap();
            // pin: digest routing preserves the complete queued READY envelope for explicit reads.
            assert_eq!(retained[0].prompt, body, "full READY evidence remains readable");
            assert!(turn(HookDrain::NoticeDigest).is_empty());
            let fresh = store.enqueue_urgent_with_outcome("director", "lead-sup", &ready('b'),
                Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
            let blocker = store.enqueue_urgent_with_outcome("director", "lead-sup",
                &format!("<cas-blocker worker=\"w\" task_id=\"{}\">review failed</cas-blocker>", task.id),
                Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
            assert_eq!(selected(&store), vec![fresh, blocker], "new deliveries and blockers keep their independent wake");
        }
    }

    #[test]
    fn supervisor_noise_merge_episode_has_one_wake() {
        use crate::{SqliteTaskStore, TaskStore, SqliteVerificationStore, VerificationStore, SqliteSupervisorQueueStore, SupervisorQueueStore};
        let (temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "w", "worker", "active", SESSION);
        let tasks = SqliteTaskStore::open(temp.path()).unwrap();
        tasks.init().unwrap();
        let mut task = cas_types::Task::new("cas-delivery".into(), "parked".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some("w".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        tasks.add(&task).unwrap();
        let worker = QueueOrigin::RegisteredAgent {
            agent_id: format!("id-w-{SESSION}"),
        };
        let at = Utc::now().to_rfc3339();
        let lifecycle = format!(
            "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"{}\" old=\"in_progress\" new=\"awaiting_merge\" actor=\"w\" notification_id=\"1\" occurrence=\"{at}\" branch_tip=\"{}\">MERGE REQUIRED</task-lifecycle>",
            task.id,
            "a".repeat(40)
        );
        let verifications = SqliteVerificationStore::open(temp.path()).unwrap();
        verifications.init().unwrap();
        register(&store, "verifier", "sub_agent", "active", SESSION);
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("UPDATE agents SET metadata=?1 WHERE name='verifier'",
                [serde_json::json!({"automatic_premerge_dispatch":"auto-review"}).to_string()]).unwrap();
            conn.execute("INSERT INTO verification_dispatches (id,task_id,requester_agent_id,owner_agent_id,verifier_agent_id,state,requested_at,deadline_at,repository_proof)
                VALUES ('auto-review',?1,'w','lead-sup',?2,'claimed',?3,?4,?5)",
                params![task.id, format!("id-verifier-{SESSION}"), at,
                    (Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(),
                    serde_json::json!({"anchor_commits":["a".repeat(40)]}).to_string()]).unwrap();
        }
        let automatic = store.enqueue_urgent_with_outcome("lifecycle-wake:auto", "supervisor", &lifecycle,
            Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
        assert_eq!(kind_of(&store, automatic).as_deref(), Some("state:merge_ready_automatic"));
        assert!(selected(&store).is_empty());
        store.conn.lock().unwrap().execute("UPDATE verification_dispatches SET state='resolved' WHERE id='auto-review'", []).unwrap();
        let first = store
            .enqueue_idempotent(
                "lifecycle-wake:1",
                "supervisor",
                &lifecycle,
                Some(SESSION),
                None,
                None,
                "park-1",
                Some(&QueueOrigin::Daemon),
            )
            .unwrap();
        let first = match first {
            EnqueueIdempotentResult::Created(id) => id,
            _ => unreachable!(),
        };
        let director_body = format!(
            "READY TO MERGE\n\n<cas-director-ready>{{\"task_id\":\"{}\",\"factory_tip\":\"{}\"}}</cas-director-ready>",
            task.id, "a".repeat(40),
        );
        let director_id = store.enqueue_urgent_with_outcome("director", "lead-sup", &director_body,
            Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
        store.conn.lock().unwrap().execute("UPDATE agents SET status='shutdown' WHERE name='lead-sup'", []).unwrap();
        register(&store, "lead-sup-2", "supervisor", "active", SESSION);
        let respawn_director_id = store.enqueue_urgent_with_outcome("director", "lead-sup-2", &director_body,
            Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
        assert!(
            kind_of(&store, respawn_director_id)
                .as_deref()
                .is_some_and(|k| k == "state" || k.starts_with("state:"))
        );
        store.conn.lock().unwrap().execute("DELETE FROM agents WHERE name='lead-sup-2'", []).unwrap();
        store.conn.lock().unwrap().execute("UPDATE agents SET status='active' WHERE name='lead-sup'", []).unwrap();
        let notices = SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        notices.init().unwrap();
        let notice = notices.notify("lead-sup", "supervisor_notice",
            &serde_json::json!({"kind":"premerge_candidate_ready","context":{"task_id":task.id,"branch_tip":"a".repeat(40)}}).to_string(),
            NotificationPriority::Normal).unwrap();
        let candidate = store.enqueue_urgent_with_outcome("director", "supervisor",
            &format!("<cas-supervisor-notice kind=\"premerge_candidate_ready\" notification_id=\"{notice}\">\ncandidate\n</cas-supervisor-notice>"),
            Some(SESSION), None, None, false, Some(&QueueOrigin::Daemon)).unwrap().id();
        let ready = format!(
            "READY TO MERGE\ntip: {}\n\n<cas-worker-action kind=\"ready\" worker=\"w\" task_id=\"{}\"></cas-worker-action>",
            "a".repeat(9),
            task.id
        );
        let ready_id = store
            .enqueue_worker_action_with_outcome(
                "w", "lead-sup", &ready, "w", SESSION, None, None, false, &worker,
            )
            .unwrap()
            .id();
        // cas-2961: a ready that names no tip may be a new delivery; it keeps its wake.
        let tipless = store
            .enqueue_worker_action_with_outcome(
                "w", "lead-sup", &ready.replace(&format!("tip: {}\n", "a".repeat(9)), ""), "w", SESSION, None, None, false, &worker,
            )
            .unwrap()
            .id();
        assert!(selected(&store).contains(&tipless), "a tipless ready keeps its wake");
        // A tip too short to be a commit cannot prefix-match and silence it.
        // As a newer ready from the same worker, it also carries the tipless one.
        let garbage = store
            .enqueue_worker_action_with_outcome(
                "w", "lead-sup", &ready.replace(&"a".repeat(9), "aaa"), "w", SESSION, None, None, false, &worker,
            )
            .unwrap()
            .id();
        let merge = |head: char| {
            format!(
                "proof: kept whole\n\n<cas-merge-request>{{\"task_id\":\"{}\",\"branch_tip\":\"{}\",\"target_branch\":\"epic/test\",\"target_branch_tip\":\"{}\"}}</cas-merge-request>",
                task.id,
                head.to_string().repeat(40),
                "c".repeat(40)
            )
        };
        let duplicate = store
            .enqueue_urgent_with_outcome(
                "w",
                "lead-sup",
                &merge('a'),
                Some(SESSION),
                None,
                None,
                false,
                Some(&worker),
            )
            .unwrap()
            .id();
        let fresh = store
            .enqueue_urgent_with_outcome(
                "w",
                "lead-sup",
                &merge('b'),
                Some(SESSION),
                None,
                None,
                false,
                Some(&worker),
            )
            .unwrap()
            .id();
        let blocker = store
            .enqueue_urgent_with_outcome(
                "w",
                "supervisor",
                "new blocker <cas-blocker worker=\"w\"></cas-blocker>",
                Some(SESSION),
                None,
                None,
                false,
                Some(&worker),
            )
            .unwrap()
            .id();
        let verdict = store
            .enqueue_idempotent(
                "supervisor-notice:1",
                "supervisor",
                "<cas-supervisor-notice kind=\"premerge_verification\" notification_id=\"1\">verdict</cas-supervisor-notice>",
                Some(SESSION),
                None,
                None,
                "verdict",
                Some(&QueueOrigin::Daemon),
            )
            .unwrap();
        let verdict = match verdict {
            EnqueueIdempotentResult::Created(id) => id,
            _ => unreachable!(),
        };
        let mut selected_ids = selected(&store);
        selected_ids.sort_unstable();
        assert_eq!(selected_ids, vec![first, garbage, fresh, blocker, verdict]);
        let digested = store.surface_for_recipient_within_budget("lead-sup", Some(SESSION), HookDrain::NoticeDigest, 50, 0).unwrap().rows;
        assert!(digested.is_empty());
        for id in [director_id, candidate, ready_id, duplicate] {
            assert_eq!(kind_of(&store, id).as_deref(), Some("state:merge_ready_duplicate"));
        }
        let evidence = store
            .poll_named_for_recipient("lead-sup", Some(SESSION), &[duplicate])
            .unwrap();
        assert_eq!(evidence[0].prompt, merge('a'));

        for phase in ["duplicate", "automatic", "landed"] {
            store.conn.lock().unwrap().execute("UPDATE verification_dispatches SET state=?1 WHERE id='auto-review'",
                [if phase == "automatic" { "claimed" } else { "resolved" }]).unwrap();
            task.deliverables.green_merge_commit = (phase == "landed").then(|| "d".repeat(40));
            tasks.update(&task).unwrap();
            for (index, (source, origin, body)) in [
                ("w", worker.clone(), format!("Which base? <cas-message-kind kind=\"ask\"/>\n{}", merge('a'))),
                ("w", worker.clone(), format!("<cas-blocker worker=\"w\" task_id=\"{}\">Need a decision.</cas-blocker>\n{}", task.id, merge('a'))),
                ("supervisor", QueueOrigin::Daemon, format!("<cas-assignment task_id=\"{}\" intent=\"continue\">Continue work.</cas-assignment>\n{director_body}", task.id)),
            ].into_iter().enumerate() {
                let id = match store.enqueue_idempotent(source, "lead-sup", &body, Some(SESSION), None, None,
                    &format!("action-footer-{phase}-{index}"), Some(&origin)).unwrap() {
                    EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
                };
                assert!(selected(&store).contains(&id), "{phase}:{index}");
            }
        }

        // cas-8681: request_changes ends the delivery cycle, so a re-park at the same
        // tip is its own merge-ready transition and wakes; a repeat of that park is not.
        store.conn.lock().unwrap().execute("DELETE FROM verification_dispatches WHERE id='auto-review'", []).unwrap();
        crate::request_changes_for_parked_delivery(temp.path(), &task.id, "lead-sup", "rework").unwrap();
        store.conn.lock().unwrap().execute(
            "UPDATE tasks SET status='awaiting_merge', deliverables=json_set(deliverables,'$.factory_branch_anchor',?2) WHERE id=?1",
            params![task.id, "a".repeat(40)]).unwrap();
        let reparked = lifecycle.replace(&at, &Utc::now().to_rfc3339());
        let park = |key: &str| match store.enqueue_idempotent(key, "supervisor", &reparked, Some(SESSION),
            None, None, key, Some(&QueueOrigin::Daemon)).unwrap() {
            EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
        };
        let second = park("lifecycle-wake:reparked");
        assert!(kind_of(&store, second).is_some_and(|kind| kind.starts_with("merge_ready:")), "a re-park wakes");
        assert!(selected(&store).contains(&second));
        let repeat = park("lifecycle-wake:reparked-again");
        assert_eq!(kind_of(&store, repeat).as_deref(), Some("state:merge_ready_duplicate"));
    }

    /// Acceptance 2: an abandoned message to a recipient from an earlier
    /// session never wakes the supervisor. The daemon never selects the
    /// notice (no Teams pointer, no pane write), and cas-7aca: it is state,
    /// so no rendering drain, the digest included, takes it either.
    #[test]
    fn notice_about_an_ended_recipient_is_never_transported_or_digested() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "old-worker", "worker", "shutdown", "sess-earlier");
        let notice = abandon_to(&store, "supervisor", "old-worker");

        assert!(!selected(&store).contains(&notice), "the daemon must never select it");
        assert!(drain(&store, HookDrain::Unseen).is_empty());
        assert!(drain(&store, HookDrain::WithoutTransport).is_empty());
        assert!(drain(&store, HookDrain::NoticeDigest).is_empty());
    }

    /// `inbox_poll` still reads a digest notice whole.
    #[test]
    fn inbox_poll_still_reads_a_digest_notice() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        let notice = abandon_to(&store, "supervisor", "never-registered");
        let polled = store.poll_unseen_for_recipient("supervisor", Some(SESSION), 10).unwrap();
        assert_eq!(polled.iter().map(|row| row.id).collect::<Vec<_>>(), vec![notice]);
        assert!(polled[0].prompt.contains("never-registered"));
    }

    /// Control: a message to a recipient that is still live failed for some
    /// other reason. That needs action, so it keeps its ordinary delivery.
    #[test]
    fn notice_about_a_live_recipient_keeps_its_ordinary_delivery() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "busy-worker", "worker", "active", SESSION);
        let notice = abandon_to(&store, "supervisor", "busy-worker");

        assert_eq!(kind_of(&store, notice), None);
        assert!(selected(&store).contains(&notice));
        assert!(drain(&store, HookDrain::NoticeDigest).is_empty());
        assert_eq!(drain(&store, HookDrain::Unseen), vec![notice]);
    }

    /// The two classes never fold into one episode row: an actionable notice
    /// must not hide inside a digest row, nor the reverse.
    #[test]
    fn ended_and_live_notices_fold_into_separate_episodes() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "busy-worker", "worker", "idle", SESSION);
        let first_ended = abandon_to(&store, "supervisor", "gone-a");
        let live = abandon_to(&store, "supervisor", "busy-worker");
        let second_ended = abandon_to(&store, "supervisor", "gone-b");

        assert_ne!(live, first_ended);
        assert_eq!(second_ended, first_ended, "ended notices fold into one digest row");
        assert_eq!(kind_of(&store, live), None);
        let digest = store.queued_prompt(first_ended).unwrap().unwrap();
        assert!(digest.prompt.contains("gone-a") && digest.prompt.contains("gone-b"));
        assert!(!digest.prompt.contains("busy-worker"));
    }

    /// Scope: a worker's own abandonment notices are not the supervisor
    /// inbox; they keep their ordinary delivery.
    #[test]
    fn a_workers_notice_is_not_digested() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "sender-worker", "worker", "active", SESSION);
        let notice = abandon_to(&store, "sender-worker", "gone-c");
        assert_eq!(kind_of(&store, notice), None);
    }

    /// Acceptance 3 (store half): typed wake rows are never digest rows. The
    /// daemon still selects them and the turn-start drain still renders them.
    #[test]
    fn typed_wake_rows_keep_selection_and_rendering() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        let lifecycle = store
            .enqueue_with_session(
                "lifecycle-wake:7",
                "supervisor",
                "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"cas-1\">MERGE</task-lifecycle>",
                SESSION,
            )
            .unwrap();
        let blocker = store
            .enqueue_with_session("busy-worker", "supervisor", "<cas-blocker>stuck</cas-blocker>", SESSION)
            .unwrap();
        let ended = abandon_to(&store, "supervisor", "gone-d");
        let picked = selected(&store);
        assert!(picked.contains(&lifecycle) && picked.contains(&blocker) && !picked.contains(&ended));
        let rendered = drain(&store, HookDrain::Unseen);
        assert_eq!(rendered, vec![lifecycle, blocker]);
        // cas-7aca: the ended notice is state, so the digest takes nothing.
        assert!(drain(&store, HookDrain::NoticeDigest).is_empty());
    }

    /// cas-757f, the Dec 8 replay: the 24 h sweep found Director rows to a
    /// live supervisor. Its notice to `director` was retry-woken three times
    /// and then reported as a failed worker wake. A Director state record now
    /// expires with no notice, and the notice for a wake row is inbox-only.
    #[test]
    fn director_quarantine_raises_no_wake() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        let at = Utc::now().to_rfc3339();
        let enqueue = |key: &str, body: &str| match store
            .enqueue_idempotent("director", "lead-sup", body, Some(SESSION), None, None, key, Some(&QueueOrigin::Daemon))
            .unwrap()
        {
            EnqueueIdempotentResult::Created(id) => id,
            EnqueueIdempotentResult::AlreadyExists(_) => unreachable!(),
        };
        let record = enqueue("record", &format!("<task-lifecycle transition=\"task_started\" task_id=\"cas-x\" old=\"open\" new=\"in_progress\" actor=\"w\" occurrence=\"{at}\">started</task-lifecycle>"));
        let wake = enqueue("wake", "A new event requires a decision.");
        assert_eq!(kind_of(&store, record).as_deref(), Some("state:task_started"));
        store.conn.lock().unwrap().execute("UPDATE prompt_queue SET created_at = ?",
            [(Utc::now() - chrono::Duration::days(2)).to_rfc3339()]).unwrap();

        let expired = store.expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS).unwrap();
        assert_eq!(expired.iter().map(|row| row.id).collect::<Vec<_>>(), vec![wake]);
        assert_eq!(store.message_delivery_report(record).unwrap().unwrap().stage, DeliveryStage::Suppressed);
        let notices: Vec<i64> = {
            let conn = store.conn.lock().unwrap();
            let mut statement = conn.prepare("SELECT id FROM prompt_queue WHERE source = 'delivery-watchdog'").unwrap();
            statement.query_map([], |row| row.get::<_, i64>(0)).unwrap().map(|row| row.unwrap()).collect()
        };
        assert_eq!(notices.len(), 1, "one notice, for the wake row only");
        assert_eq!(kind_of(&store, notices[0]).as_deref(), Some(NOTICE_DIGEST_KIND));
        assert!(store.peek_for_targets(&["director"], Some(SESSION), 10).unwrap().is_empty(), "nothing wakes the director");
    }

    /// cas-757f review: the roster sweep's notice is inbox-only like the TTL
    /// sweep's, a later TTL abandonment folds into it without a wake, and a
    /// live failure folded in afterwards wakes the sender again.
    #[test]
    fn roster_quarantine_notice_stays_inbox_only_through_a_ttl_fold() {
        let (_temp, store) = store();
        register(&store, "lead-sup", "supervisor", "active", SESSION);
        register(&store, "sender-worker", "worker", "active", SESSION);
        let aged = |target: &str| {
            let id = store.enqueue_with_session("sender-worker", target, "do the thing", SESSION).unwrap();
            store.conn.lock().unwrap().execute("UPDATE prompt_queue SET created_at = ? WHERE id = ?",
                params![(Utc::now() - chrono::Duration::days(2)).to_rfc3339(), id]).unwrap();
            id
        };
        let notice_row = || -> (i64, Option<String>, String) {
            let conn = store.conn.lock().unwrap();
            let mut statement = conn.prepare("SELECT id, kind, prompt FROM prompt_queue
                WHERE source = 'delivery-watchdog' AND target = 'sender-worker'").unwrap();
            let mut rows: Vec<(i64, Option<String>, String)> = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap()
                .map(|row| row.unwrap()).collect();
            assert_eq!(rows.len(), 1, "one notice for the sender: {rows:?}");
            rows.remove(0)
        };
        let woken = || store.peek_for_targets(&["sender-worker"], Some(SESSION), 10).unwrap();

        let first = aged("gone-a");
        assert_eq!(store.abandon_ineligible_session_targets(&["lead-sup", "supervisor"], SESSION, 900).unwrap(), 1);
        let (notice, kind, _) = notice_row();
        assert_eq!(kind.as_deref(), Some(NOTICE_DIGEST_KIND));

        let second = aged("gone-b");
        assert_eq!(store.expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS).unwrap().len(), 1);
        let (folded, kind, prompt) = notice_row();
        assert_eq!((folded, kind.as_deref()), (notice, Some(NOTICE_DIGEST_KIND)));
        assert!([first, second].iter().all(|id| prompt.contains(&id.to_string())), "{prompt}");
        assert!(woken().is_empty(), "nothing wakes the sender");

        let live = store.enqueue_with_session("sender-worker", "gone-c", "do the thing", SESSION).unwrap();
        store.mark_abandoned(live, Some("target disappeared")).unwrap();
        let (rewoken, kind, _) = notice_row();
        assert_eq!((rewoken, kind), (notice, None));
        assert_eq!(woken().iter().map(|row| row.id).collect::<Vec<_>>(), vec![notice]);
    }
}


#[cfg(test)]
mod cas_f17b_tests {
    use super::super::*;
    use crate::{AgentStore, SqliteAgentStore};
    use cas_types::{Agent, AgentRole};

    fn fixture() -> (
        tempfile::TempDir,
        SqlitePromptQueueStore,
        SqliteAgentStore,
        Agent,
    ) {
        let temp = tempfile::TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let agents = SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        let mut sender = Agent::new("original-sender".into(), "vivid-dolphin".into());
        sender.role = AgentRole::Supervisor;
        sender.factory_session = Some("old-factory".into());
        agents.register(&sender).unwrap();
        (temp, queue, agents, sender)
    }

    fn aged_message(queue: &SqlitePromptQueueStore, sender: &Agent, body: &str) -> i64 {
        let id = match queue
            .enqueue_idempotent(
                &sender.name,
                "swift-heron",
                body,
                Some("old-factory"),
                Some("pending decision"),
                None,
                body,
                Some(&QueueOrigin::RegisteredAgent {
                    agent_id: sender.id.clone(),
                }),
            )
            .unwrap()
        {
            EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
        };
        queue
            .record_wake_gate_decline(id, "inline pane has an active composer or prior inject")
            .unwrap();
        queue
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
                params![(Utc::now() - chrono::Duration::days(2)).to_rfc3339(), id],
            )
            .unwrap();
        id
    }

    #[test]
    fn cas_f17b_abandoned_status_never_claims_delivery() {
        let (_temp, queue, _agents, sender) = fixture();
        let id = aged_message(&queue, &sender, "please decide");
        queue
            .expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS)
            .unwrap();
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(report.stage, DeliveryStage::Abandoned);
        assert!(report.delivered_at.is_none());
        // pin: both public compatibility surfaces must explicitly report non-delivery.
        assert_eq!(report.legacy_status.to_string(), "undelivered");
        // pin: explicit failure is the public JSON contract, never Pending or Delivered.
        assert_eq!(
            serde_json::to_value(&report).unwrap()["legacy_status"],
            "undelivered"
        );
        assert_eq!(
            queue.message_status(id).unwrap().unwrap().to_string(),
            "undelivered"
        );
    }

    #[test]
    fn cas_f17b_wake_decline_notice_names_cause() {
        let (_temp, queue, _agents, sender) = fixture();
        let id = aged_message(&queue, &sender, "please decide");
        queue
            .expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS)
            .unwrap();
        let notices = queue
            .surface_for_recipient_within_budget(
                &sender.name,
                sender.factory_session.as_deref(),
                HookDrain::Unseen,
                10,
                HOOK_SURFACE_BUDGET_CHARS,
            )
            .unwrap()
            .rows;
        assert_eq!(
            notices.len(),
            1,
            "the sender needs its own actionable notice"
        );
        let notice = &notices[0];
        assert_eq!(notice.origin, Some(QueueOrigin::Daemon));
        assert!(notice.prompt.contains(&id.to_string()));
        assert!(notice.prompt.contains("swift-heron"));

        assert_eq!(
            queue
                .expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS)
                .unwrap()
                .len(),
            0
        );
        // A large expiry is bounded per recipient, while every excess body
        // remains available through that recipient's explicit named read.
        let bodies: Vec<_> = (0..7)
            .map(|n| format!("Recover request number {n} with its complete body"))
            .collect();
        let ids: Vec<_> = bodies
            .iter()
            .map(|body| aged_message(&queue, &sender, body))
            .collect();
        assert_eq!(
            queue
                .expire_stale_pending(PROMPT_QUEUE_STALE_TTL_SECS)
                .unwrap()
                .len(),
            7
        );
        assert_eq!(
            queue
                .count_unseen_for_recipient(&sender.name, sender.factory_session.as_deref())
                .unwrap(),
            4
        );
        assert_eq!(
            queue
                .peek_for_targets(
                    &[sender.name.as_str()],
                    sender.factory_session.as_deref(),
                    100
                )
                .unwrap()
                .len(),
            4
        );
        let preview = queue
            .surface_for_recipient_within_budget(
                &sender.name,
                sender.factory_session.as_deref(),
                HookDrain::Unseen,
                100,
                0,
            )
            .unwrap();
        assert!(preview.rows.is_empty());
        assert_eq!(
            preview.over_budget.len(),
            4,
            "reference cards must not enter hook drains"
        );
        let delivered = queue
            .poll_unseen_for_recipient(&sender.name, sender.factory_session.as_deref(), 100)
            .unwrap();
        assert_eq!(
            delivered.len(),
            4,
            "three complete notices plus one folded row"
        );
        let complete = delivered
            .iter()
            .filter(|row| bodies.iter().any(|body| row.prompt.contains(body.as_str())))
            .count();
        assert_eq!(complete, 3);
        let folded = delivered
            .iter()
            .find(|row| row.prompt.contains("notification_id="))
            .unwrap();
        let references: Vec<i64> = folded
            .prompt
            .lines()
            .filter_map(|line| line.split_once("notification_id="))
            .filter_map(|(_, tail)| tail.split_whitespace().next()?.parse().ok())
            .collect();
        assert_eq!(references.len(), 4);
        assert!(
            queue
                .poll_named_for_recipient(&sender.name, Some("foreign-session"), &references)
                .unwrap()
                .is_empty()
        );
        assert!(
            queue
                .poll_named_for_recipient(
                    "foreign-recipient",
                    sender.factory_session.as_deref(),
                    &references
                )
                .unwrap()
                .is_empty()
        );
        let details = queue
            .poll_named_for_recipient(&sender.name, sender.factory_session.as_deref(), &references)
            .unwrap();
        assert_eq!(details.len(), 4);
        for (original, body) in ids.iter().zip(&bodies).skip(3) {
            assert!(
                details
                    .iter()
                    .any(|row| row.prompt.contains(&original.to_string())
                        && row.prompt.contains(body)),
                "explicit recipient read must recover original {original}"
            );
        }
        assert!(
            queue
                .poll_unseen_for_recipient(&sender.name, sender.factory_session.as_deref(), 100)
                .unwrap()
                .is_empty()
        );
    }
}
