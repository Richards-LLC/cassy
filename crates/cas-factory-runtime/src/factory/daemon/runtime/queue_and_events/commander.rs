use super::{COMMANDER_PANE_HOLD, COMPOSER_HOLD_DETAIL};
use crate::factory::daemon::{FactoryDaemon, hooks};
use std::sync::Arc;

/// An operator reply for Commander clients, read and stamped by
/// `QueueSelect` (cas-786a6).
#[derive(Debug, Clone)]
pub struct OperatorReplyRead {
    pub queued: cas_store::QueuedPrompt,
    pub device_id: String,
    pub payload: crate::factory::OperatorReplyPayload,
    pub notice: Option<crate::factory::OperatorNotice>,
}

/// Retry state for a pending Commander reply. Tokio's monotonic clock lets
/// the real forwarding path be exercised without wall-clock sleeps.
#[derive(Debug, Clone)]
pub struct OperatorReplyRetry {
    next_attempt: tokio::time::Instant,
    delay: std::time::Duration,
}

/// Read and stamp the operator replies Commander clients are owed.
pub(super) fn read_operator_replies(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    session: &str,
    adopt_notices: bool,
    deferred: &std::collections::HashSet<i64>,
) -> anyhow::Result<Vec<OperatorReplyRead>> {
    // cas-5c2c: adopt this session's owner notices before the replies are
    // read, unless the daemon is shutting down (another daemon adopts them).
    // cas-786a6: in the selecting job, not on the loop.
    if adopt_notices
        && let Err(error) = crate::supervisor_notices::adopt_operator_notices(cas_dir, session)
    {
        tracing::warn!(%error, "operator notice adoption failed; continuing queued replies");
    }
    let mut reads = Vec::new();
    // Deferred rows must not spend a selection write or hide fresh replies
    // behind the first ten pending rows.
    for queued in queue.peek_operator_replies(session, 10usize.saturating_add(deferred.len()))? {
        if deferred.contains(&queued.id) {
            continue;
        }
        // `*` is the deliberate v2 fallback when no verified Commander row
        // exists yet. The hub filters nothing for this marker and every
        // authenticated device holding the session lease receives the
        // unprompted turn.
        let device_id = queued.recipient_device_id.clone().unwrap_or_else(|| "*".to_string());
        let payload = match serde_json::from_str::<crate::factory::OperatorReplyPayload>(
            &queued.prompt,
        ) {
            Ok(payload)
                if payload.device_id == device_id
                    && (payload.schema_version == 1 || payload.schema_version == 2) =>
            {
                payload
            }
            Ok(_) => {
                let _ = queue.mark_dropped(
                    queued.id,
                    Some("operator reply payload/device receipt mismatch"),
                );
                continue;
            }
            Err(error) => {
                let _ = queue.mark_dropped(
                    queued.id,
                    Some("operator reply payload is not a valid schema-1 or schema-2 message"),
                );
                tracing::warn!(
                    prompt_id = queued.id,
                    %error,
                    "discarded malformed operator reply payload"
                );
                continue;
            }
        };
        // cas-948d7: an identical repeat of a secret request an earlier answer
        // settled never reaches the rail, however long the session has run.
        if payload.kind == crate::factory::OperatorTurnKind::Secret && queued.acked_at.is_none() {
            let released = hooks().released_requests(cas_dir, session);
            let open = queue.conversation_open_attention_released(session, "*", &released);
            if open.is_ok_and(|open| !open.iter().any(|row| row.id == queued.id)) {
                let _ = queue.mark_suppressed(queued.id, Some("repeat of a settled secret request"));
                continue;
            }
        }
        let _ = queue.record_selected(queued.id);
        let notice = operator_notices(queue, session, std::slice::from_ref(&queued)).remove(&queued.id);
        reads.push(OperatorReplyRead {
            queued,
            device_id,
            payload,
            notice,
        });
        if reads.len() == 10 {
            break;
        }
    }
    Ok(reads)
}

/// Project the same durable send shape for history pages and live broadcasts.
/// Whether an operator-lane row was raised by the daemon about the session's
/// own plumbing rather than written by its supervisor (cas-e829). Supervisor
/// replies and mirrored supervisor turns use the `supervisor` source.
fn is_operator_notice(row: &cas_store::QueuedPrompt) -> bool {
    row.target.eq_ignore_ascii_case("operator")
        && row.source != "supervisor"
        && matches!(row.origin, Some(cas_store::QueueOrigin::Daemon))
}

/// The notice fields for the daemon-raised rows among `rows` (cas-e829): its
/// source, and for a relay-watchdog alert the relay it is about and whether
/// that relay has since reached the supervisor.
pub(super) fn operator_notices(
    queue: &dyn cas_store::PromptQueueStore,
    factory_session: &str,
    rows: &[cas_store::QueuedPrompt],
) -> std::collections::HashMap<i64, crate::factory::OperatorNotice> {
    let notice_rows: Vec<&cas_store::QueuedPrompt> =
        rows.iter().filter(|row| is_operator_notice(row)).collect();
    if notice_rows.is_empty() {
        return std::collections::HashMap::new();
    }
    let ids: Vec<i64> = notice_rows.iter().map(|row| row.id).collect();
    let states: std::collections::HashMap<i64, cas_store::RelayAlertState> = queue
        .relay_alert_states(factory_session, &ids, ids.len())
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "cas-e829: failed to read relay alert states");
            Vec::new()
        })
        .into_iter()
        .map(|state| (state.alert_id, state))
        .collect();
    notice_rows
        .into_iter()
        .map(|row| {
            let state = states.get(&row.id);
            (
                row.id,
                crate::factory::OperatorNotice {
                    source: row.source.clone(),
                    subject: state.map(|state| state.subject_id),
                    resolved: state.is_some_and(|state| state.resolved),
                },
            )
        })
        .collect()
}

/// Project oldest-first Commander-lane rows onto the history wire shapes.
/// `fallback_session` names a row that carries no session of its own.
pub(super) fn commander_history_turns(
    queue: &dyn cas_store::PromptQueueStore,
    rows: Vec<cas_store::QueuedPrompt>,
    fallback_session: &str,
    notices: &std::collections::HashMap<i64, crate::factory::OperatorNotice>,
) -> cas_store::Result<(
    Vec<crate::factory::ConversationHistoryMessage>,
    Vec<crate::factory::ConversationHistoryReply>,
)> {
    let mut messages = Vec::new();
    let mut replies = Vec::new();
    for row in rows {
        if row.target.eq_ignore_ascii_case("operator") {
            let Ok(payload) =
                serde_json::from_str::<crate::factory::OperatorReplyPayload>(&row.prompt)
            else {
                tracing::warn!(
                    prompt_id = row.id,
                    "skipping malformed operator reply in Commander history"
                );
                continue;
            };
            if !matches!(payload.schema_version, 1 | 2) {
                continue;
            }
            replies.push(crate::factory::ConversationHistoryReply {
                answered_ids: payload.answered_ids,
                notification_id: row.id,
                reply_to: payload.reply_to,
                message: payload.message,
                summary: payload.summary,
                device_id: payload.device_id,
                operator_label: payload.operator_label,
                kind: payload.kind,
                attachments: payload.attachments,
                options: payload.options,
                session: row
                    .factory_session
                    .clone()
                    .unwrap_or_else(|| fallback_session.to_string()),
                at: row.created_at.to_rfc3339(),
                notice: notices.get(&row.id).cloned(),
                reply_to_session: payload.reply_to_session,
                task_id: payload.task_id,
            });
            continue;
        }
        if let Some(message) = commander_history_send(queue, row, fallback_session)? {
            messages.push(message);
        }
    }
    Ok((messages, replies))
}

pub(in super::super) fn commander_history_send(
    queue: &dyn cas_store::PromptQueueStore,
    row: cas_store::QueuedPrompt,
    fallback_session: &str,
) -> cas_store::Result<Option<crate::factory::ConversationHistoryMessage>> {
    let terminal = row.source == "terminal";
    let operator = row.operator.as_ref();
    if !terminal && !operator.is_some_and(|stamp| stamp.verified) {
        return Ok(None);
    }
    let (reply_to, text) = commander_history_message_text(&row.prompt);
    let delivery = if terminal { None } else { queue.message_delivery_report(row.id).ok().flatten() };
    let held_by_draft = delivery
        .as_ref()
        .is_some_and(|report| report.holding_detail.as_deref() == Some(COMPOSER_HOLD_DETAIL));
    let mut message = crate::factory::ConversationHistoryMessage {
        notification_id: row.id,
        client_ref: delivery.as_ref().and_then(|report| report.client_ref.clone()),
        target: row.target,
        text,
        // Cleanup or unrelated activity is not receipt evidence. An actual
        // body read or the recipient's own acknowledgement is stronger than
        // a transport handoff and must also retire the queue label.
        state: if queue.supervisor_answered(row.factory_session.as_deref().unwrap_or(fallback_session), row.id)? {
            "replied".to_string()
        } else if terminal || delivery.is_some_and(|report|
            report.delivered_at.is_some()
                || report.recipient_receipt.is_some_and(cas_store::SurfacingSource::is_surfaced)
                || report.confirmation_source.is_recipient_claim()) {
            "delivered".to_string()
        } else {
            "acknowledged".to_string()
        },
        pane_hold: None,
        stamped: !terminal,
        reply_to,
        device_id: operator.map_or_else(|| "terminal".to_string(), |stamp| stamp.device_id.clone()),
        operator_label: Some(operator.map_or_else(
            || "Terminal".to_string(),
            |stamp| {
                if stamp.operator.trim().is_empty() {
                    stamp.device_label.clone()
                } else {
                    stamp.operator.clone()
                }
            },
        )),
        session: row.factory_session.unwrap_or_else(|| fallback_session.to_string()),
        at: row.created_at.to_rfc3339(),
    };
    // cas-062b: queued behind the operator's own unsent pane draft.
    if message.state == "acknowledged" && held_by_draft {
        message.pane_hold = Some(COMMANDER_PANE_HOLD.to_string());
    }
    Ok(Some(message))
}

/// Remove the durable reply marker from the operator's visible message while
/// preserving the ask reference for ConversationHistory hydration.
fn commander_history_message_text(text: &str) -> (Option<i64>, String) {
    const PREFIX: &str = "[CAS reply: explicitly acknowledges notification_id=";
    let Some(rest) = text.strip_prefix(PREFIX) else {
        return (None, text.to_string());
    };
    let Some(end) = rest.find("]\n") else {
        return (None, text.to_string());
    };
    let reply_to = rest[..end].parse::<i64>().ok();
    (reply_to, rest[end + 2..].to_string())
}

impl FactoryDaemon {
    /// Forward pending supervisor replies to the authenticated Commander hub
    /// transport. The queue remains pending while no upstream hub socket is
    /// connected, which makes device offline/reconnect delivery durable.
    pub(in super::super) fn conversation_history_page(
        &mut self,
        request_id: String,
        device_id: &str,
        before: Option<i64>,
        requested_limit: u16,
    ) -> anyhow::Result<crate::factory::DaemonMessage> {
        // History is read-only: neither queue setup DDL nor the daemon's
        // pooled writer mutex belongs on this user request. WAL readers can
        // see committed turns even while a writer holds its transaction.
        let queue: Arc<dyn cas_store::PromptQueueStore> = Arc::new(
            cas_store::SqlitePromptQueueStore::open_read_only(self.app.cas_dir())?,
        );
        let limit = usize::from(
            requested_limit.clamp(1, crate::factory::protocol::COMMANDER_HISTORY_PAGE_SIZE),
        );
        let mut rows = queue.conversation_history(
            &self.session_name,
            device_id,
            before,
            limit.saturating_add(1),
        )?;
        let has_earlier = rows.len() > limit;
        if has_earlier {
            rows.truncate(limit);
        }
        // The store returns newest-first so the page can cheaply determine
        // whether an earlier cursor exists. The browser hydrates oldest-first
        // while retaining the durable id as its dedupe key.
        let next_before = rows.last().map(|row| row.id);
        rows.reverse();
        let notices = operator_notices(queue.as_ref(), &self.session_name, &rows);
        for (id, notice) in &notices {
            if let (false, Some(subject)) = (notice.resolved, notice.subject) {
                self.open_operator_notices.insert(*id, subject);
            }
        }
        let (messages, replies) = commander_history_turns(queue.as_ref(), rows, &self.session_name, &notices)?;
        for message in &messages {
            if message.state == "acknowledged" {
                self.queue_jobs.watch_operator_receipt(message.notification_id);
            }
        }
        let open_attention = if before.is_none() && !device_id.trim().is_empty() {
            let released = hooks().released_requests(self.app.cas_dir(), &self.session_name);
            let mut decisions = queue.conversation_open_attention_released(&self.session_name, device_id, &released)?;
            decisions.retain(|row| !is_operator_notice(row));
            Some(commander_history_turns(queue.as_ref(), decisions, &self.session_name, &std::collections::HashMap::new())?.1)
        } else {
            None
        };
        // cas-55a4: other sessions' Commander turns travel beside the page,
        // never in it, so Commander can show them only as a labelled, collapsed
        // earlier-session section. They come once, with the newest page.
        let (earlier_messages, earlier_replies) = if before.is_none() {
            let mut earlier = queue.earlier_session_history(
                &self.session_name,
                device_id,
                crate::factory::protocol::COMMANDER_EARLIER_SESSIONS_LIMIT,
            )?;
            earlier.reverse();
            // A row with no session recorded keeps an empty session: it is
            // not this session's turn.
            // Another session's plumbing notices are its own business: they
            // are never part of this session's history, earlier or not.
            earlier.retain(|row| !is_operator_notice(row));
            commander_history_turns(queue.as_ref(), earlier, "", &std::collections::HashMap::new())?
        } else {
            (Vec::new(), Vec::new())
        };
        if before.is_none() && !device_id.is_empty() {
            // Several paired devices share the hub's daemon socket. Each
            // device requests its first page on Welcome, including reconnects.
            self.queue_jobs.operator_reply_retries.clear();
        }
        Ok(crate::factory::DaemonMessage::ConversationHistory {
            request_id,
            messages,
            replies,
            open_attention,
            has_earlier,
            next_before,
            earlier_messages,
            earlier_replies,
        })
    }

    pub(in super::super) fn live_operator_message(
        &self,
        notification_id: i64,
    ) -> anyhow::Result<Option<crate::factory::ConversationHistoryMessage>> {
        let queue = crate::store::open_prompt_queue_store(self.app.cas_dir())?;
        let Some(row) = queue.queued_prompt(notification_id)? else { return Ok(None) };
        Ok(commander_history_send(queue.as_ref(), row, &self.session_name)?)
    }

    /// The selecting job's operator-reply step and its forwarding, in one
    /// call on `queue` (tests; the daemon runs the read in `QueueSelect`).
    #[cfg(any(test, feature = "test-support"))]
    pub(in super::super) fn process_operator_replies(
        &mut self,
        queue: &dyn cas_store::PromptQueueStore,
    ) -> anyhow::Result<()> {
        if self.ws_clients.is_empty() {
            return Ok(());
        }
        let adopt = !self.shutdown.load(std::sync::atomic::Ordering::SeqCst);
        let replies = read_operator_replies(
            self.app.cas_dir(),
            queue,
            &self.session_name,
            adopt,
            &self.deferred_operator_replies(),
        )?;
        self.forward_operator_replies(replies);
        Ok(())
    }

    pub(super) fn deferred_operator_replies(&self) -> std::collections::HashSet<i64> {
        let now = tokio::time::Instant::now();
        self.queue_jobs.operator_reply_retries
            .iter()
            .filter_map(|(&id, retry)| (now < retry.next_attempt).then_some(id))
            .collect()
    }

    /// Forward the operator replies `QueueSelect` read and stamped
    /// (cas-786a6: the reads and stamps run in that job, not here).
    pub(super) fn forward_operator_replies(&mut self, replies: Vec<OperatorReplyRead>) {
        if self.ws_clients.is_empty() {
            for reply in replies {
                self.queue_jobs.stamp(
                    self.app.cas_dir(), reply.queued.id, "operator",
                    super::super::prompt_queue_jobs::QueueStamp::OperatorReplyRetry {
                        retry_at: chrono::Utc::now() + chrono::Duration::seconds(1),
                        attempted: false,
                    },
                );
            }
            return;
        }
        for OperatorReplyRead {
            queued,
            device_id,
            payload,
            notice,
        } in replies
        {
            let now = tokio::time::Instant::now();
            let previous = self.queue_jobs.operator_reply_retries.get(&queued.id).cloned();
            if previous.as_ref().is_some_and(|retry| now < retry.next_attempt) {
                continue;
            }
            // A bound answer may have committed while this batch waited.
            // Revalidate just the ask by primary key before spending an attempt.
            if payload.kind == crate::factory::OperatorTurnKind::Ask {
                let current = self.queue_jobs.store(self.app.cas_dir())
                    .and_then(|queue| Ok(queue.queued_prompt(queued.id)?));
                match current {
                    Ok(Some(row)) if row.processed_at.is_none() && row.factory_session == queued.factory_session => {}
                    Ok(_) => {
                        self.queue_jobs.operator_reply_retries.remove(&queued.id);
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, prompt_id = queued.id, "deferring Commander ask until it can be rechecked");
                        continue;
                    }
                }
            }
            let delay = previous.map_or(std::time::Duration::from_secs(1), |retry| {
                (retry.delay * 2).min(std::time::Duration::from_secs(60))
            });
            self.queue_jobs.operator_reply_retries.insert(
                queued.id,
                OperatorReplyRetry {
                    next_attempt: now + delay,
                    delay,
                },
            );
            if let Some(subject) = notice
                .as_ref()
                .filter(|notice| !notice.resolved)
                .and_then(|notice| notice.subject)
            {
                self.open_operator_notices.insert(queued.id, subject);
            }
            let reply = crate::factory::DaemonMessage::OperatorReply {
                answered_ids: payload.answered_ids,
                notification_id: queued.id,
                reply_to: payload.reply_to,
                message: payload.message,
                summary: payload.summary,
                device_id: device_id.clone(),
                operator_label: payload.operator_label,
                kind: payload.kind,
                options: payload.options,
                attachments: payload.attachments,
                notice,
                reply_to_session: payload.reply_to_session,
                task_id: payload.task_id,
            };
            self.ws_broadcast(&reply);
            self.queue_jobs.stamp(
                self.app.cas_dir(), queued.id, "operator",
                super::super::prompt_queue_jobs::QueueStamp::OperatorReplyRetry {
                    retry_at: chrono::Utc::now() + chrono::Duration::seconds(delay.as_secs() as i64),
                    attempted: true,
                },
            );
            tracing::info!(
                target: "cas::coordination",
                stage = "operator_reply_forwarded",
                prompt_id = queued.id,
                reply_to = ?payload.reply_to,
                device_id,
                retry_in_secs = delay.as_secs(),
                "supervisor reply forwarded to the Commander hub; awaiting paired-device receipt"
            );
        }
    }

    /// Apply the hub's authenticated paired-device receipt to one operator
    /// reply. The device id is checked against the durable row before the
    /// transport stage is closed, so a stale or misrouted receipt cannot
    /// consume another device's reply.
    pub(in super::super) fn acknowledge_operator_reply(
        &mut self,
        notification_id: i64,
        device_id: &str,
    ) -> anyhow::Result<()> {
        let queue = crate::store::open_prompt_queue_store(self.app.cas_dir())?;
        let Some(row) = queue.queued_prompt(notification_id)? else {
            anyhow::bail!("operator reply {notification_id} no longer exists");
        };
        anyhow::ensure!(
            row.target.eq_ignore_ascii_case("operator")
                && (row.recipient_device_id.as_deref() == Some(device_id)
                    || (row.recipient_device_id.is_none() && device_id == "*")
                    // A "*" mirror is addressed to whichever device the hub
                    // reached, as the persistence receipt already allows.
                    || (row.recipient_device_id.as_deref() == Some("*") && device_id != "*")),
            "operator reply {notification_id} receipt does not match its paired device"
        );
        // GH #1829: a receipt after the delivery deadline still proves receipt.
        let expired = queue.message_delivery_report(notification_id)?.is_some_and(|report| {
            report.stage == cas_store::DeliveryStage::Abandoned
                && report.pending_reason == Some(cas_store::PendingReason::OperatorDeliveryExpired)
        });
        if row.processed_at.is_none() || expired {
            queue.mark_transport_delivered(notification_id)?;
        }
        self.queue_jobs.operator_reply_retries.clear();
        Ok(())
    }

    pub(in super::super) fn persist_operator_reply_receipt(
        &mut self,
        notification_id: i64,
        device_id: &str,
    ) -> anyhow::Result<()> {
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let device_id = device_id.to_owned();
        let persist = move || -> anyhow::Result<bool> {
            let queue = crate::store::open_prompt_queue_store(&cas_dir)?;
            Ok(queue.record_operator_reply_persisted(notification_id, &session, &device_id)?)
        };
        // cas-59da: only a receipt that closes the row proves its addressee
        // is reachable. A non-addressee's stored receipt leaves the row
        // pending; clearing the backoff then re-forwarded it every tick.
        match persist() {
            Ok(true) => self.queue_jobs.operator_reply_retries.clear(),
            Ok(false) => {},
            Err(error) => {
                let busy = matches!(error.downcast_ref::<cas_store::StoreError>(),
                    Some(cas_store::StoreError::Database(sqlite)) if cas_store::shared_db::is_busy_error(sqlite));
                if !busy { return Err(error); }
                // A real device already kept this reply. The loop's spent
                // SQLite budget must not discard its receipt.
                let deferred = super::super::store_worker::defer("operator reply receipt", &error.to_string(),
                    move || persist().map(drop));
                if deferred == super::super::store_worker::Persisted::Dropped { return Err(error); }
            }
        }
        Ok(())
    }

    pub(in super::super) fn persist_operator_notice_receipt(
        &mut self,
        notification_id: i64,
        device_id: &str,
    ) -> anyhow::Result<()> {
        let queue = crate::store::open_prompt_queue_store(self.app.cas_dir())?;
        if queue.record_operator_notice_persisted(notification_id, &self.session_name, device_id)? {
            self.queue_jobs.operator_reply_retries.clear();
        }
        Ok(())
    }

    pub(super) fn forward_operator_message_updates(&mut self) {
        for message in self.queue_jobs.take_operator_messages() {
            self.ws_broadcast(&crate::factory::DaemonMessage::OperatorMessage(message));
        }
    }
}
