//! Authenticated application persistence is distinct from transport and read.
use super::*;

/// Application persistence only. A recipient receipt also covers broadcasts
/// where any authenticated viewer is an eligible recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommanderReceipt {
    Missing,
    OtherDeviceOnly,
    Recipient,
}

// Read alongside the queue stage in one snapshot. MAX is NULL for no copies,
// false for other viewers only and true once an eligible recipient persists.
pub(super) const RECEIPT_SQL: &str = "(
    SELECT MAX(q.recipient_device_id IS NULL OR q.recipient_device_id = '*'
               OR r.device_id = q.recipient_device_id)
    FROM operator_reply_device_receipts r
    WHERE r.prompt_id = q.id AND r.factory_session = q.factory_session
) AS recipient_persisted";

impl CommanderReceipt {
    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(match row.get("recipient_persisted")? {
            None => Self::Missing,
            Some(false) => Self::OtherDeviceOnly,
            Some(true) => Self::Recipient,
        })
    }

    pub(super) fn expiry_detail(self) -> &'static str {
        match self {
            Self::Missing => "No Commander device receipt was recorded before the deadline",
            Self::OtherDeviceOnly => "No receipt from the addressed Commander device by the deadline. Another device saved the reply",
            Self::Recipient => "Commander recorded a recipient receipt after expiry",
        }
    }
}

pub const OPERATOR_REPLY_RECEIPTS_SCHEMA_STATEMENTS: &[&str] = &[
    r#"
CREATE TABLE IF NOT EXISTS operator_reply_device_receipts (
    prompt_id INTEGER NOT NULL REFERENCES prompt_queue(id) ON DELETE CASCADE,
    factory_session TEXT NOT NULL,
    device_id TEXT NOT NULL CHECK(length(device_id) BETWEEN 1 AND 128),
    persisted_at TEXT NOT NULL,
    PRIMARY KEY (prompt_id, factory_session, device_id)
);
"#,
    r#"CREATE INDEX IF NOT EXISTS idx_operator_reply_receipt_device
    ON operator_reply_device_receipts(factory_session, device_id, prompt_id);
"#,
];

impl SqlitePromptQueueStore {
    pub(super) fn persist_operator_receipt(
        &self,
        prompt_id: i64,
        factory_session: &str,
        device_id: &str,
        notice: bool,
    ) -> Result<bool> {
        if device_id.is_empty() || device_id.len() > 128 || device_id == "*" {
            return Err(StoreError::Other(
                "application receipt needs one authenticated device".into(),
            ));
        }
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = ImmediateTx::new(&conn)?;
            // Match the daemon's authoritative notice classification, not
            // browser-supplied metadata. Neither receipt can consume the other
            // lane, even if the client supplies a valid queue ID.
            let row: Option<(Option<String>, Option<String>, bool)> = tx.query_row(
                "SELECT recipient_device_id, processed_at,
                        COALESCE(highest_stage = 'abandoned'
                                 AND last_pending_reason = 'operator_delivery_expired', 0)
                 FROM prompt_queue
                 WHERE id=? AND factory_session=? AND lower(target)='operator'
                   AND (source != 'supervisor' AND COALESCE(origin_kind, '') = 'daemon') = ?",
                params![prompt_id, factory_session, notice], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            let Some((recipient, processed_at, expired)) = row else {
                return Err(StoreError::Other(
                    "application receipt does not match this session's operator row class".into(),
                ));
            };
            tx.execute(
                "INSERT INTO operator_reply_device_receipts(prompt_id,factory_session,device_id,persisted_at) VALUES (?,?,?,?) ON CONFLICT DO NOTHING",
                params![prompt_id, factory_session, device_id, Utc::now().to_rfc3339()],
            )?;
            // Every authenticated viewer can store a reply. Only its addressee
            // (or one viewer of an unaddressed/"*" broadcast) closes the delivery lane.
            // Other devices replay durable history, with independent receipts.
            // A receipt that lands after the delivery deadline proves the reply
            // was received, so it supersedes the expiry instead of leaving the
            // row reported abandoned (GH #1829).
            let closes = (processed_at.is_none() || expired)
                && recipient.as_deref().is_none_or(|recipient| recipient == "*" || recipient == device_id);
            if closes {
                Self::atomic_stage_stamp_in_tx(
                    &tx,
                    prompt_id,
                    DeliveryStage::Delivered,
                    AtomicStampOpts {
                        reason: None,
                        detail: None,
                        set_processed: true,
                        broadcast_attempted: None,
                        broadcast_succeeded: None,
                        broadcast_failed: None,
                    },
                )?;
            }
            tx.commit()?;
            Ok(closes)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_receipts_are_per_device_and_do_not_mark_operator_read() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqlitePromptQueueStore::open(directory.path()).unwrap();
        store.init().unwrap();
        let id = store
            .enqueue_with_session("supervisor", "operator", "reply", "session-a")
            .unwrap();
        store.stamp_recipient_device(id, "phone").unwrap();
        let report = || store.message_delivery_report(id).unwrap().unwrap();
        store.record_selected(id).unwrap();
        let start = report().selected_at.unwrap();
        let retry = start + chrono::Duration::seconds(60);
        store.retry_operator_reply(id, retry, true).unwrap();
        assert_eq!(report().commander_receipt, Some(CommanderReceipt::Missing));

        assert!(!store.record_operator_reply_persisted(id, "session-a", "desktop").unwrap());
        let pending = report();
        assert_eq!(pending.commander_receipt, Some(CommanderReceipt::OtherDeviceOnly));
        assert_eq!(pending.stage, DeliveryStage::Selected);
        assert_eq!(pending.retry.next_attempt_at, Some(retry));
        assert!(pending.recipient_transport_at.is_none());
        assert!(!serde_json::to_string(&pending).unwrap().contains("desktop"));
        assert!(store.peek_operator_replies_at("session-a", 10, start).unwrap().is_empty());
        let due = store.peek_operator_replies_at("session-a", 10, retry).unwrap();
        assert_eq!(due.iter().map(|row| row.id).collect::<Vec<_>>(), [id]);
        assert!(
            store
                .record_operator_reply_persisted(id, "session-b", "phone")
                .is_err()
        );
        assert!(
            store
                .record_operator_reply_persisted(id, "session-a", "*")
                .is_err()
        );

        let after = start + chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
        store.expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, after).unwrap();
        let expired = report();
        assert_eq!(expired.stage, DeliveryStage::Abandoned);
        assert_eq!(expired.pending_reason, Some(PendingReason::OperatorDeliveryExpired));
        assert_eq!(expired.commander_receipt, Some(CommanderReceipt::OtherDeviceOnly));
        assert!(expired.retry.next_attempt_at.is_none());
        let notices = store.peek_for_targets(&["supervisor"], Some("session-a"), 10).unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].prompt.contains(expired.pending_detail.as_deref().unwrap()));

        assert!(store.record_operator_reply_persisted(id, "session-a", "phone").unwrap());
        assert!(!store.record_operator_reply_persisted(id, "session-a", "phone").unwrap());
        let delivered = report();
        assert_eq!(delivered.commander_receipt, Some(CommanderReceipt::Recipient));
        assert_eq!(delivered.stage, DeliveryStage::Delivered);
        assert_eq!(delivered.retry.delivery_attempts, 1);
        assert_eq!(delivered.confirmation_source, ConfirmationSource::Unconfirmed);
        assert!(delivered.confirmed_at.is_none());
        assert!(delivered.recipient_receipt.is_none());
        assert!(store.peek_operator_replies_at("session-a", 10, after).unwrap().is_empty());
        // A conversation ACK must never consume a daemon attention notice.
        let EnqueueIdempotentResult::Created(notice) = store.enqueue_idempotent(
            "relay-watchdog", "operator", "notice", Some("session-a"), None, None,
            "notice", Some(&QueueOrigin::Daemon),
        ).unwrap() else { panic!("expected a new notice"); };
        assert!(store.record_operator_reply_persisted(notice, "session-a", "phone").is_err());
        assert!(store.queued_prompt(notice).unwrap().unwrap().processed_at.is_none());
        store.stamp_recipient_device(notice, "phone").unwrap();
        for (session, device) in [("session-b", "phone"), ("session-a", "*")] {
            assert!(store.record_operator_notice_persisted(notice, session, device).is_err());
        }
        store.record_operator_notice_persisted(notice, "session-a", "desktop").unwrap();
        assert!(store.queued_prompt(notice).unwrap().unwrap().processed_at.is_none());
        store.record_operator_notice_persisted(notice, "session-a", "phone").unwrap();
        let saved = store.queued_prompt(notice).unwrap().unwrap();
        assert!(saved.processed_at.is_some());
        assert!(saved.acked_at.is_none());
        store.record_operator_notice_persisted(notice, "session-a", "phone").unwrap();
        assert_eq!(store.queued_prompt(notice).unwrap().unwrap().processed_at, saved.processed_at);
        assert!(SqlitePromptQueueStore::open(directory.path()).unwrap().peek_operator_replies("session-a", 10).unwrap().is_empty());
        let conn = crate::shared_db::lock_connection(&store.conn).unwrap();
        let receipts: i64 = conn
            .query_row(
                "SELECT count(*) FROM operator_reply_device_receipts",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(receipts, 4);
    }

    #[test]
    fn receipt_classes_follow_durable_provenance_in_both_directions() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqlitePromptQueueStore::open(directory.path()).unwrap();
        store.init().unwrap();
        for (source, origin, notice) in [
            ("supervisor", None, false),
            ("supervisor", Some(QueueOrigin::Daemon), false),
            ("relay-watchdog", None, false),
            ("relay-watchdog", Some(QueueOrigin::Daemon), true),
        ] {
            for target in ["operator", "supervisor"] {
                let id = store.enqueue_urgent_with_outcome(source, target, &format!("receipt classification {origin:?}"),
                    Some("session"), None, None, false, origin.as_ref()).unwrap().id();
                let wrong = if notice { store.record_operator_reply_persisted(id, "session", "phone") }
                    else { store.record_operator_notice_persisted(id, "session", "phone") };
                assert!(wrong.is_err(), "{source}/{origin:?}/{target} accepted the other receipt class");
                let right = if notice { store.record_operator_notice_persisted(id, "session", "phone") }
                    else { store.record_operator_reply_persisted(id, "session", "phone") };
                assert_eq!(right.is_ok(), target == "operator", "{source}/{origin:?}/{target}");
                let row = store.queued_prompt(id).unwrap().unwrap();
                assert_eq!(row.processed_at.is_some(), target == "operator");
                assert!(row.acked_at.is_none());
            }
        }
    }

    #[test]
    fn a_late_addressee_receipt_supersedes_operator_delivery_expiry_gh_1829() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqlitePromptQueueStore::open(directory.path()).unwrap();
        store.init().unwrap();
        let id = store.enqueue_with_session("supervisor", "operator", "reply", "session-a").unwrap();
        store.stamp_recipient_device(id, "phone").unwrap();
        store.record_selected(id).unwrap();
        let after = Utc::now() + chrono::Duration::seconds(PROMPT_RETRY_MAX_AGE_SECS + 1);
        store.expire_stale_pending_at(PROMPT_QUEUE_STALE_TTL_SECS, after).unwrap();
        let report = || store.message_delivery_report(id).unwrap().unwrap();
        let missing = report();
        assert_eq!(missing.stage, DeliveryStage::Abandoned);
        assert_eq!(missing.commander_receipt, Some(CommanderReceipt::Missing));
        // Another viewer's stored copy is not the addressee's receipt.
        assert!(!store.record_operator_reply_persisted(id, "session-a", "desktop").unwrap());
        let late = report();
        assert_eq!(late.stage, DeliveryStage::Abandoned);
        assert_eq!(late.commander_receipt, Some(CommanderReceipt::OtherDeviceOnly));
        assert_ne!(late.pending_detail, missing.pending_detail);
        assert!(store.record_operator_reply_persisted(id, "session-a", "phone").unwrap());
        assert_eq!(report().stage, DeliveryStage::Delivered);
        // A settled row is never selected for a replay.
        assert!(store.peek_operator_replies_at("session-a", 10, after).unwrap().is_empty());
    }
}
