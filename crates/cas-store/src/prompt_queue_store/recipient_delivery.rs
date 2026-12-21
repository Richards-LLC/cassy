//! Recipient intent is separate from body observations and transport claims.
use super::*;

/// Explicit-read cards and commands reserved for supervisor reconciliation
/// never consume automatic delivery slots.
pub(super) fn automatic_delivery_sql() -> String {
    format!("AND NOT (COALESCE(q.origin_kind, '') = 'daemon'
     AND q.source = 'delivery-watchdog' AND COALESCE(q.kind, '') = 'recovery_reference')
     AND seen.poll_settled IS NOT '{HANDOFF_REFERENCE}'")
}

/// A renderable copy. References contain no recoverable original body; callers
/// cannot accidentally expand a repeat by choosing a different renderer.
#[derive(Debug, Clone)]
pub enum RecipientDelivery {
    Full(QueuedPrompt),
    Reference(QueuedPrompt),
    /// Recipient intent is terminal; this is not a transport/body observation.
    Settled(QueuedPrompt),
}

impl RecipientDelivery {
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Full(_))
    }

    pub fn into_prompt(self) -> QueuedPrompt {
        match self {
            Self::Full(row) | Self::Reference(row) | Self::Settled(row) => row,
        }
    }
}

// These control envelopes can require action even when an older producer
// stamped Normal priority. Keep their unresolved recovery bodies intact.
fn needs_full_recovery(row: &QueuedPrompt) -> bool {
    row.urgent
        || row.priority == NotificationPriority::Critical
        || row.source.starts_with("verification-dispatch:")
        || row.source.starts_with("lifecycle-wake:ci-red-run:")
        || row.source.starts_with("lifecycle-wake:worker-attention:")
        || row.prompt.contains("<cas-blocker ")
        || row.prompt.contains("<cas-merge-request>")
        || cas_types::parse_lifecycle_envelope(&row.prompt).is_some_and(|event| {
            matches!(
                event.transition.as_deref(),
                Some("task_blocked" | "task_awaiting_merge" | "task_close_rejected")
            )
        })
}

impl SqlitePromptQueueStore {
    pub(super) fn recipient_delivery_on_conn(
        conn: &Connection,
        mut row: QueuedPrompt,
        recipient: &str,
        named_read: bool,
    ) -> Result<RecipientDelivery> {
        let terminal: Option<String> = conn
            .query_row(
                "SELECT disposition FROM prompt_queue_recipient_ack
             WHERE prompt_id = ?1 AND recipient = ?2",
                params![row.id, recipient],
                |r| r.get(0),
            )
            .optional()?;
        // Only legacy explicit recipient intent is terminal. Automatic hook
        // confirmation remains a body receipt with named recovery available.
        // Broadcast row ACKs never stand in for anyone's own confirmation.
        let legacy_ack: bool = conn
            .query_row(
                "SELECT acked_at IS NOT NULL AND acked_via = 'explicit_ack'
             FROM prompt_queue WHERE id = ?1",
                [row.id],
                |r| r.get::<_, Option<bool>>(0),
            )?
            .unwrap_or(false);
        let terminal = terminal.or_else(|| {
            (row.target != "all_workers" && legacy_ack).then(|| "acknowledged".to_string())
        });
        let settled = terminal.is_some();
        let status = if let Some(terminal) = terminal {
            terminal
        } else {
            let (body_seen, poll_settled) = conn.query_row(
                "SELECT COALESCE(source IN ('inbox_poll','hook_surfaced','observed_wake'), 0), poll_settled
                 FROM prompt_queue_recipient_seen WHERE prompt_id = ?1 AND recipient = ?2",
                params![row.id, recipient],
                |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)),
            ).optional()?.unwrap_or_default();
            let poll_rendered_body = matches!(poll_settled.as_deref(),
                Some(POLL_NAMED_BODY_RENDERED | POLL_REDELIVERY_BODY_RENDERED));
            // A first batch poll can race the next turn. References and
            // provisional handoffs still allow a full read by ID.
            if poll_settled.as_deref() == Some(HANDOFF_REFERENCE) {
                "check the supervisor handoff before acting. Do not replay".to_string()
            } else if needs_full_recovery(&row) || !body_seen || (named_read && !poll_rendered_body) {
                return Ok(RecipientDelivery::Full(row));
            } else {
                "already surfaced; not acknowledged".to_string()
            }
        };
        row.reference_only = true;
        row.prompt = format!("Message {}: {status}.", row.id);
        // A summary can itself contain the original message. Keep the reference
        // bounded even when callers print both summary and prompt.
        row.summary = Some(format!("Message {}: {status}", row.id));
        Ok(if settled {
            RecipientDelivery::Settled(row)
        } else {
            RecipientDelivery::Reference(row)
        })
    }

    pub(super) fn settle_recipient_message(
        &self,
        prompt_id: i64,
        recipients: &[String],
        reply_prompt_id: Option<i64>,
        reply_wake_suffix: Option<&str>,
    ) -> Result<()> {
        if recipients.is_empty() {
            return Err(StoreError::Other(
                "message acknowledgement requires a recipient".into(),
            ));
        }
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = ImmediateTx::new(&conn)?;
            let row = Self::queued_prompt_on_conn(&tx, prompt_id)?
                .ok_or_else(|| StoreError::Other("message does not exist".into()))?;
            if row.target != "all_workers" && !recipients.iter().any(|r| r == &row.target) {
                return Err(StoreError::Other(
                    "message is not addressed to this recipient".into(),
                ));
            }
            if let Some(reply_id) = reply_prompt_id {
                let reply = Self::queued_prompt_on_conn(&tx, reply_id)?
                    .ok_or_else(|| StoreError::Other("reply has not been durably queued".into()))?;
                if !recipients.contains(&reply.source) {
                    return Err(StoreError::Other(
                        "reply endpoints do not match message".into(),
                    ));
                }
            }
            if let (Some(reply_id), Some(suffix)) = (reply_prompt_id, reply_wake_suffix) {
                let mut first_reply = true;
                for recipient in recipients {
                    let answered: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM prompt_queue_recipient_ack
                         WHERE prompt_id=?1 AND recipient=?2 AND reply_prompt_id IS NOT NULL)",
                        params![prompt_id, recipient], |row| row.get(0),
                    )?;
                    first_reply &= !answered;
                }
                if first_reply {
                    let reply = Self::queued_prompt_on_conn(&tx, reply_id)?
                        .ok_or_else(|| StoreError::Other("reply has not been durably queued".into()))?;
                    let kind = supervisor_delivery_kind(&tx, &reply.source, &reply.target,
                        &format!("{}{suffix}", reply.prompt), reply.factory_session.as_deref(),
                        reply.urgent, reply.origin.as_ref())?;
                    tx.execute(
                        "UPDATE prompt_queue SET prompt=prompt || ?2, kind=?3, next_attempt_at=NULL WHERE id=?1",
                        params![reply_id, suffix, kind],
                    )?;
                    delivery_classification::record_default_wake(&tx, reply_id, &reply.source, kind.as_deref())?;
                }
            }
            let now = Utc::now().to_rfc3339();
            for recipient in recipients {
                tx.execute(
                    "INSERT INTO prompt_queue_recipient_ack
                     (prompt_id,recipient,settled_at,disposition,reply_prompt_id)
                     VALUES (?1,?2,?3,?4,?5)
                     ON CONFLICT(prompt_id,recipient) DO UPDATE SET
                       disposition = CASE WHEN prompt_queue_recipient_ack.reply_prompt_id IS NOT NULL
                           THEN 'answered' ELSE excluded.disposition END,
                       reply_prompt_id = COALESCE(excluded.reply_prompt_id, reply_prompt_id)",
                    params![prompt_id, recipient, now,
                        if reply_prompt_id.is_some() { "answered" } else { "acknowledged" }, reply_prompt_id],
                )?;
            }
            if row.target != "all_workers" {
                tx.execute(
                    "UPDATE prompt_queue SET acked_at = COALESCE(acked_at, ?1),
                    acked_via = 'explicit_ack' WHERE id = ?2",
                    params![now, prompt_id],
                )?;
                let _ = Self::atomic_stage_stamp_in_tx(
                    &tx,
                    prompt_id,
                    DeliveryStage::Confirmed,
                    AtomicStampOpts::clear_reason(),
                );
            }
            tx.commit()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_reply_wake_is_atomic_and_survives_restart_cas_6c32() {
        use std::sync::{Arc, Barrier};
        for already_answered in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let store = Arc::new(SqlitePromptQueueStore::open(temp.path()).unwrap());
            store.init().unwrap();
            let ask = store.enqueue("supervisor", "worker-a", "Evidence?").unwrap();
            if already_answered {
                let quiet = store.enqueue("worker-a", "supervisor", "Quiet answer").unwrap();
                store.acknowledge_for_recipients(ask, &["worker-a".into()], Some(quiet)).unwrap();
            }
            let replies: Vec<_> = (0..2).map(|n| {
                store.enqueue("worker-a", "supervisor", &format!("Answer {n}")).unwrap()
            }).collect();
            let barrier = Arc::new(Barrier::new(2));
            std::thread::scope(|scope| {
                for &reply in &replies {
                    let store = Arc::clone(&store);
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        store.acknowledge_reply_with_wake(
                            ask, &["worker-a".into()], reply, "\n<first-answer/>",
                        ).unwrap();
                    });
                }
            });
            let granted = replies.iter().filter(|&&id| {
                store.queued_prompt(id).unwrap().unwrap().prompt.ends_with("<first-answer/>")
            }).count();
            assert_eq!(granted, usize::from(!already_answered));
            drop(store);
            let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
            store.init().unwrap();
            let later = store.enqueue("worker-a", "supervisor", "Later answer").unwrap();
            store.acknowledge_reply_with_wake(
                ask, &["worker-a".into()], later, "\n<first-answer/>",
            ).unwrap();
            assert!(!store.queued_prompt(later).unwrap().unwrap().prompt.ends_with("<first-answer/>"));
        }
    }

    #[test]
    fn recipient_state_survives_restart_without_inventing_body_observations() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let legacy = store.enqueue("supervisor", "legacy-worker", "Legacy message").unwrap();
        store.conn.lock().unwrap().execute(
            "INSERT INTO prompt_queue_recipient_seen (prompt_id, recipient, seen_at) VALUES (?1, ?2, ?3)",
            params![legacy, "legacy-worker", Utc::now().to_rfc3339()],
        ).unwrap();
        assert!(store.recipient_delivery(legacy, "legacy-worker").unwrap().unwrap().is_full());

        let body = "Named details of the work.\n".repeat(100);
        let id = store.enqueue("supervisor", "worker-a", &body).unwrap();
        // A handoff alone never replaces the first body with a reference.
        store.mark_transport_delivered(id).unwrap();
        assert!(
            store
                .recipient_delivery(id, "worker-a")
                .unwrap()
                .unwrap()
                .is_full()
        );
        assert_eq!(
            store
                .poll_unseen_for_recipient("worker-a", None, 1)
                .unwrap()[0]
                .prompt,
            body
        );
        let report = store.message_delivery_report(id).unwrap().unwrap();
        let reference = store
            .surface_for_recipient_within_budget(
                "worker-a",
                None,
                HookDrain::PolledBefore(Utc::now() + chrono::Duration::seconds(1)),
                1,
                500,
            )
            .unwrap();
        assert_eq!(
            reference.rows.len(),
            1,
            "budget the notice, not the old body"
        );
        assert!(!reference.rows[0].prompt.contains(body.trim()));

        assert!(matches!(store.recipient_delivery(id, "worker-a").unwrap().unwrap(), RecipientDelivery::Reference(_)));
        assert_eq!(
            store.recipient_receipt(id, "worker-a").unwrap(),
            Some(SurfacingSource::InboxPoll)
        );
        let observations: i64 = store.conn.lock().unwrap().query_row(
            "SELECT body_count FROM communication_body_observations WHERE prompt_id=?1 AND recipient='worker-a'",
            [id], |r| r.get(0)).unwrap();
        assert_eq!(
            observations, 1,
            "references never count as body observations"
        );
        assert_eq!(
            store
                .message_delivery_report(id)
                .unwrap()
                .unwrap()
                .confirmation_source,
            report.confirmation_source
        );
        assert!(
            store
                .surface_for_recipient_within_budget(
                    "worker-a",
                    None,
                    HookDrain::PolledBefore(Utc::now() + chrono::Duration::seconds(2)),
                    1,
                    500
                )
                .unwrap()
                .rows
                .is_empty()
        );
        drop(store);
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        assert!(
            !store
                .recipient_delivery(id, "worker-a")
                .unwrap()
                .unwrap()
                .is_full()
        );
        store
            .acknowledge_for_recipients(id, &["worker-a".into()], None)
            .unwrap();
        let named = store
            .poll_named_for_recipient("worker-a", None, &[id])
            .unwrap();
        assert!(!named[0].prompt.contains(body.trim()));
        assert!(matches!(store.recipient_delivery(id, "worker-a").unwrap().unwrap(), RecipientDelivery::Settled(_)));
        assert!(
            store
                .poll_unseen_for_recipient("worker-a", None, 10)
                .unwrap()
                .is_empty()
        );
        drop(store);
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        assert!(
            matches!(store.recipient_delivery(id, "worker-a").unwrap().unwrap(), RecipientDelivery::Settled(_)));
        store
            .conn
            .lock()
            .unwrap()
            .execute("DELETE FROM prompt_queue WHERE id = ?1", [id])
            .unwrap();
        let retained: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM prompt_queue_recipient_ack WHERE prompt_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            retained, 0,
            "retention prunes recipient intent with its message"
        );
    }

    #[test]
    fn recipient_intent_precedes_criticality_and_isolated_broadcast_copies() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqlitePromptQueueStore::open(temp.path()).unwrap();
        store.init().unwrap();
        for (critical_body, urgent, priority) in [
            (
                "Unresolved critical instruction",
                true,
                NotificationPriority::Normal,
            ),
            (
                "Unresolved critical instruction",
                false,
                NotificationPriority::Critical,
            ),
            (
                "<cas-blocker worker=\"supervisor\">Need a decision</cas-blocker>",
                false,
                NotificationPriority::Normal,
            ),
            (
                "<cas-merge-request>{\"task_id\":\"cas-fixture\"}</cas-merge-request>",
                false,
                NotificationPriority::Normal,
            ),
        ] {
            let id = store
                .enqueue_urgent(
                    "supervisor",
                    "worker-a",
                    critical_body,
                    None,
                    None,
                    Some(priority),
                    urgent,
                )
                .unwrap();
            store
                .poll_unseen_for_recipient("worker-a", None, 10)
                .unwrap();
            assert!(
                store
                    .recipient_delivery(id, "worker-a")
                    .unwrap()
                    .unwrap()
                    .is_full()
            );
            let reply = store
                .enqueue("worker-a", "supervisor", "Actual answer")
                .unwrap();
            store
                .acknowledge_for_recipients(id, &["worker-a".into()], Some(reply))
                .unwrap();
            let delivery = store.recipient_delivery(id, "worker-a").unwrap().unwrap();
            assert!(!delivery.is_full());
            assert!(matches!(delivery, RecipientDelivery::Settled(_)));
            store
                .acknowledge_for_recipients(id, &["worker-a".into()], None)
                .unwrap();
            let intent: (String, Option<i64>) = store.conn.lock().unwrap().query_row(
                "SELECT disposition, reply_prompt_id FROM prompt_queue_recipient_ack WHERE prompt_id=?1 AND recipient='worker-a'",
                [id], |row| Ok((row.get(0)?, row.get(1)?))
            ).unwrap();
            assert_eq!(intent, ("answered".to_string(), Some(reply)));
            let named = store
                .poll_named_for_recipient("worker-a", None, &[id])
                .unwrap();
            assert!(!named[0].prompt.contains(critical_body));
        }
        let id = store
            .enqueue("supervisor", "all_workers", "Shared instruction")
            .unwrap();
        store
            .acknowledge_for_recipients(id, &["worker-a".into()], None)
            .unwrap();
        assert_eq!(
            store.recipient_receipt(id, "worker-a").unwrap(),
            None,
            "ACK before read invents no observation"
        );
        assert!(
            !store.claim_recipient_transport(id, "worker-a").unwrap(),
            "an acknowledged copy cannot acquire a new transport claim"
        );
        let claimed = store
            .enqueue_with_session("supervisor", "all_workers", "Pending pointer", "s")
            .unwrap();
        assert!(
            store
                .claim_recipient_transport(claimed, "worker-a")
                .unwrap()
        );
        store
            .acknowledge_for_recipients(claimed, &["worker-a".into()], None)
            .unwrap();
        assert!(
            !store
                .claim_teams_body_fallback(claimed, "worker-a")
                .unwrap()
        );
        assert!(
            store
                .teams_pointer_fallback_candidates(
                    "s",
                    &["worker-a".into()],
                    Utc::now() - chrono::Duration::hours(1),
                    Utc::now() + chrono::Duration::seconds(1),
                    10
                )
                .unwrap()
                .is_empty()
        );

        assert!(
            store
                .poll_unseen_for_recipient("worker-a", None, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .poll_unseen_for_recipient("worker-b", None, 10)
                .unwrap()[0]
                .prompt,
            "Shared instruction"
        );
        assert!(
            !store
                .recipient_delivery(id, "worker-a")
                .unwrap()
                .unwrap()
                .is_full()
        );
        assert!(
            store
                .acknowledge_for_recipients(id + 1000, &["worker-a".into()], None)
                .is_err()
        );
        let direct = store
            .enqueue("supervisor", "worker-b", "Private instruction")
            .unwrap();
        assert!(
            store
                .acknowledge_for_recipients(direct, &["worker-a".into()], None)
                .is_err()
        );
        assert!(
            store
                .acknowledge_for_recipients(direct, &["worker-b".into()], Some(id + 1000))
                .is_err()
        );
    }
}
