//! The local logical-send ledger. Payload equality never implies send identity.
use super::message_format::{attach_send_ref, summary_parts};
use super::*;
use rusqlite::{Connection, OptionalExtension, params};

pub const OUTBOX_TTL_SECS: i64 = 15 * 60;
const SEND_LEASE_SECS: i64 = 120;
const BUILD_ROUTE_SEND_ATTEMPTS: u32 = 3;
const STALE_BUILD_ROUTE: &str = "build route unstaffed past its lifetime";
/// GH #1731 §4: an accepted send still undelivered this long alerts its sender.
const DELIVERY_ALERT_SECS: i64 = 120;
/// cas-89f0: an approved dispatch asks each crown holder to merge it once,
/// whichever live supervisor of its session sends the ask after a respawn.
pub const MERGE_READY_KEY_PREFIX: &str = "merge-ready:";

#[derive(Debug, thiserror::Error)]
pub enum PeerSendError {
    #[error("build route peer {0} is in its 90-second routing cooldown")]
    BuildRouteCooldown(String),
    #[error("peer supervisor {0} has no receiving factory daemon")]
    NoReceivingDaemon(String),
    #[error("{cause}{retry}")]
    Failed { cause: String, retry: String },
}

#[derive(Debug, thiserror::Error)]
#[error("build route peer {0} is in its routing cooldown")]
struct BuildRouteCooldown(String);

pub fn build_route_recent_peers(root: &Path, since: i64) -> Result<std::collections::HashSet<String>, String> {
    let read = || -> anyhow::Result<_> {
        let conn = connection(root)?;
        let mut query = conn.prepare("SELECT DISTINCT json_extract(payload,'$.recipient_agent_id') FROM peer_message_outbox WHERE created_at>?1 AND json_valid(payload) AND json_extract(payload,'$.dedupe_key') LIKE 'build-route:%'")?;
        Ok(query.query_map([since], |row| row.get::<_, String>(0))?.collect::<Result<std::collections::HashSet<_>, _>>()?)
    };
    read().map_err(|error| error.to_string())
}

/// Accepted asks and active transport leases withhold local dispatch. This is
/// task-keyed, independent of a replacement source supervisor or peer directory.
pub struct BuildRouteOwnership {
    pub row_id: i64,
    pub recipient: String,
    pub delivery: String,
    pub created_at: i64,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
}

pub fn build_route_ownership(root: &Path, key: &str) -> Result<Option<BuildRouteOwnership>, String> {
    let read = || -> anyhow::Result<_> {
        route_ownership(&connection(root)?, key)
    };
    read().map_err(|error| error.to_string())
}

fn route_ownership(conn: &Connection, key: &str) -> anyhow::Result<Option<BuildRouteOwnership>> {
    Ok(conn.query_row(
        "SELECT id,recipient,COALESCE(cloud_id,'peer-outbox:' || id),created_at,sender_agent_id,
         COALESCE(json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.recipient_agent_id'),'') FROM peer_message_outbox
         WHERE json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.dedupe_key')=?1
         AND state!='abandoned' AND (cloud_id IS NOT NULL OR state='sent' OR
              (state='retrying' AND last_error IS NULL AND next_attempt_at>?2)) LIMIT 1",
        params![key, chrono::Utc::now().timestamp()], |row| Ok(BuildRouteOwnership {
            row_id: row.get(0)?, recipient: row.get(1)?, delivery: row.get(2)?, created_at: row.get(3)?,
            sender_agent_id: row.get(4)?, recipient_agent_id: row.get(5)?,
        }),
    ).optional()?)
}

/// Retire a routed ask after authoritative peer discovery proves departure
/// or stale capacity. Keep the accepted Cloud ID as audit history. A live
/// transport lease cannot be recalled while the send is still in flight.
pub fn retire_build_route(root: &Path, key: &str, recipient: &str) -> Result<bool, String> {
    let retire = || -> anyhow::Result<bool> {
        let conn = connection(root)?;
        Ok(conn.execute("UPDATE peer_message_outbox SET state='abandoned',last_error='build route peer unavailable; local admission restored'
            WHERE json_valid(payload) AND json_extract(payload,'$.dedupe_key')=?1
            AND json_extract(payload,'$.recipient_agent_id')=?2
            AND state!='abandoned'
            AND NOT (state='retrying' AND last_error IS NULL AND next_attempt_at>?3)",
            params![key, recipient, chrono::Utc::now().timestamp()])? > 0)
    };
    retire().map_err(|error| error.to_string())
}

/// False means a transport lease or accepted ask won the race with cancellation.
pub fn cancel_build_route(root: &Path, sender: &str, key: &str, stale_row: Option<i64>) -> Result<bool, String> {
    let cancel = || -> anyhow::Result<bool> {
        let mut conn = connection(root)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(row_id) = stale_row {
            let retired = tx.execute("UPDATE peer_message_outbox SET state='abandoned',last_error=?3,notice_sent=1
                WHERE id=?1 AND state='sent' AND cloud_id IS NOT NULL
                AND json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.dedupe_key')=?2",
                params![row_id, key, STALE_BUILD_ROUTE])? > 0;
            tx.commit()?;
            return Ok(retired);
        }
        if route_ownership(&tx, key)?.is_some() { return Ok(false); }
        tx.execute("UPDATE peer_message_outbox SET state='abandoned',last_error='build route expired; local admission restored' WHERE sender_agent_id=?1 AND json_valid(payload) AND json_extract(payload,'$.dedupe_key')=?2 AND cloud_id IS NULL AND state IN ('pending','retrying')", params![sender,key])?;
        tx.commit()?;
        Ok(true)
    };
    cancel().map_err(|error| error.to_string())
}

impl From<PeerSendError> for String {
    fn from(error: PeerSendError) -> Self {
        error.to_string()
    }
}

fn failed(cause: impl ToString, id: Option<i64>) -> PeerSendError {
    PeerSendError::Failed {
        cause: cause.to_string(),
        retry: id
            .map(|id| format!("; queued for automatic retry as peer-outbox:{id}"))
            .unwrap_or_default(),
    }
}

fn connection(root: &Path) -> anyhow::Result<Connection> {
    let conn = Connection::open_with_flags(
        root.join("cas.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    cas_store::shared_db::install_busy_handler(&conn)?;
    Ok(conn)
}

pub(super) fn record_reply(root: &Path, reply: &ClaimedPeerMessage) -> Result<(), String> {
    let Some(parent) = reply.in_reply_to.as_deref() else { return Ok(()) };
    let (_, _, reference) = summary_parts(reply.summary.as_deref().unwrap_or_default());
    let scope = if reply.scope.is_project() { "project" } else { "user" };
    connection(root).and_then(|conn| {
        conn.execute("UPDATE peer_message_outbox SET state='sent',cloud_id=?1,last_error=NULL,notice_sent=1
            WHERE state IN ('pending','retrying') AND attempts>0 AND sender_agent_id=?2 AND json_valid(payload)
            AND json_extract(payload,'$.recipient_agent_id')=?3
            AND COALESCE(json_extract(payload,'$.scope'),'project')=?5
            AND (cloud_id=?1 OR (cloud_id IS NULL AND json_extract(payload,'$.dedupe_key') LIKE 'peer:%'
              AND substr(json_extract(payload,'$.dedupe_key'),-64)=?4))",
            params![parent, reply.recipient_agent_id, reply.sender_agent_id, reference, scope])?;
        Ok(())
    }).map_err(|error| error.to_string())
}

pub(super) fn enqueue_and_send(
    root: &Path,
    message: PeerSend,
    recipient: &str,
) -> Result<SendReceipt, PeerSendError> {
    enqueue(root, message, recipient, false, MailboxHooks::APPLICATION.message_committed)
}

/// Scheduler feedback uses the existing retry duty without network I/O on the
/// queue-selection lane. Persist even if credentials need to recover first.
pub fn enqueue_feedback(root: &Path, message: PeerSend, recipient: &str) -> Result<SendReceipt, PeerSendError> {
    enqueue(root, message, recipient, true, MailboxHooks::APPLICATION.message_committed)
}

pub fn enqueue_notice(root: &Path, message: PeerSend, recipient: &str) -> Result<i64, String> {
    let (sender, key) = (message.sender_agent_id.clone(), message.dedupe_key.clone());
    enqueue_feedback(root, message, recipient).map_err(|error| error.to_string())?;
    let conn = connection(root).map_err(|error| error.to_string())?;
    conn.query_row("SELECT id FROM peer_message_outbox WHERE sender_agent_id=?1 AND json_extract(payload,'$.dedupe_key')=?2",
        params![sender, key], |row| row.get(0)).map_err(|error| error.to_string())
}

fn enqueue(
    root: &Path, mut message: PeerSend, recipient: &str, defer_send: bool,
    message_committed: fn(&str),
) -> Result<SendReceipt, PeerSendError> {
    // Refuse before persisting: no login means no retry promise.
    if !defer_send {
        http_mailbox(root).ok_or_else(|| failed("not logged in to Cassy Cloud", None))?;
    }
    // Cloud refuses a longer body, so a row above the cap could only be
    // abandoned. Deferred sends are refused here too, before persisting.
    let chars = message.body.chars().count();
    if chars > super::CLOUD_BODY_MAX_CHARS {
        return Err(failed(
            format!("message body is {chars} characters; Cassy Cloud accepts at most {}. Nothing was queued", super::CLOUD_BODY_MAX_CHARS),
            None,
        ));
    }
    let sender = crate::store::open_agent_store(root)
        .and_then(|agents| {
            agents
                .get(&message.sender_agent_id)
                .map_err(crate::CasError::from)
        })
        .map_err(|e| failed(e, None))?;
    let result = (|| -> anyhow::Result<(i64, Option<String>)> {
        let mut conn = connection(root)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut replacement = false;
        let now = chrono::Utc::now().timestamp();
        if !message.dedupe_key.is_empty() {
            let existing: Option<(i64, Option<String>, bool)> = tx.query_row(
                "SELECT id,cloud_id,COALESCE(state='abandoned' AND last_error=?5,0)
                    OR COALESCE(?6 AND cloud_id IS NULL AND (state='abandoned' OR (state IN ('pending','retrying') AND created_at<=?7)),0)
                 FROM peer_message_outbox
                 WHERE (sender_agent_id=?1 OR ?4 OR ?6)
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.dedupe_key')=?2
                 AND (json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.recipient_agent_id')=?3 OR ?4) ORDER BY id DESC LIMIT 1",
                params![message.sender_agent_id, message.dedupe_key, message.recipient_agent_id, message.dedupe_key.starts_with("build-route:"), STALE_BUILD_ROUTE,
                    message.dedupe_key.starts_with(MERGE_READY_KEY_PREFIX), now - OUTBOX_TTL_SECS],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            if let Some((id, cloud_id, stale)) = existing {
                if !stale {
                    return Ok((id, cloud_id));
                }
                replacement = true;
            }
        }
        if message.dedupe_key.starts_with("build-route:") {
            // The same immediate transaction selects the slot and persists
            // the ask: concurrent spawns cannot consume one peer twice.
            let occupied: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM peer_message_outbox WHERE created_at>?1 AND json_valid(payload) AND json_extract(payload,'$.dedupe_key') LIKE 'build-route:%' AND json_extract(payload,'$.recipient_agent_id')=?2)", params![now - 90, message.recipient_agent_id], |row| row.get(0))?;
            if occupied { return Err(BuildRouteCooldown(recipient.into()).into()); }
        }
        tx.execute("INSERT INTO peer_message_outbox(sender_agent_id,sender_name,sender_session,recipient,payload,created_at,next_attempt_at) VALUES (?1,?2,?3,?4,'',?5,?5)",
            params![sender.id,sender.name,sender.factory_session,recipient,now])?;
        let id = tx.last_insert_rowid();
        // A project-local row id, plus both registry identities: stable across
        // retries and daemon restarts, distinct for intentional repeated text.
        use sha2::{Digest, Sha256};
        let identity =
            serde_json::to_vec(&(&message.sender_agent_id, &message.recipient_agent_id, id))?;
        if message.dedupe_key.is_empty() {
            let reference = format!("{:x}", Sha256::digest(identity));
            message.dedupe_key = format!(
                "peer:{}:{reference}",
                message.sender_agent_id.chars().take(64).collect::<String>(),
            );
            if sender.role == AgentRole::Supervisor {
                attach_send_ref(&mut message.summary, &reference);
            }
        }
        let mut payload = serde_json::to_value(&message)?;
        if replacement {
            payload["build_route_delivery_key"] = format!("build-route-retry:{}", uuid::Uuid::new_v4()).into();
        }
        tx.execute(
            "UPDATE peer_message_outbox SET payload=?1 WHERE id=?2",
            params![serde_json::to_string(&payload)?, id],
        )?;
        tx.commit()?;
        Ok((id, None))
    })();
    let (id, sent) = result.map_err(|error| {
        if let Some(cooldown) = error.downcast_ref::<BuildRouteCooldown>() {
            PeerSendError::BuildRouteCooldown(cooldown.0.clone())
        } else { failed(error, None) }
    })?;
    let receipt = if let Some(cloud_id) = sent {
        Ok(SendReceipt { id: cloud_id, status: "duplicate".into() })
    } else if defer_send {
        Ok(SendReceipt { id: format!("peer-outbox:{id}"), status: "queued".into() })
    } else {
        retry_peer_send(root, id)
    };
    // cas-cd0f: a row that is not abandoned is the send. The daemon retries it
    // even when this attempt failed, so a resend would duplicate it; only a
    // permanently refused row was never delivered. An unreadable state counts
    // as written.
    let abandoned = connection(root).and_then(|conn| Ok(conn.query_row(
        "SELECT state='abandoned' FROM peer_message_outbox WHERE id=?1", [id], |row| row.get::<_, bool>(0))?));
    if !abandoned.unwrap_or(false) {
        message_committed(&format!("peer-outbox:{id}"));
    }
    receipt
}

/// Retry one persisted logical send; every HTTP attempt uses its original key.
/// Normal callers rely on the daemon's automatic retry, rather than this API.
pub fn retry_peer_send(root: &Path, id: i64) -> Result<SendReceipt, PeerSendError> {
    match attempt(root, id, chrono::Utc::now().timestamp()).map_err(|e| failed(e, Some(id)))? {
        Some(result) => result,
        None => Err(failed(
            format!("peer-outbox:{id} is not due or is terminal; inspect message_status"),
            None,
        )),
    }
}

fn attempt(
    root: &Path,
    id: i64,
    now: i64,
) -> anyhow::Result<Option<Result<SendReceipt, PeerSendError>>> {
    let conn = connection(root)?;
    let pending: Option<String> = conn.query_row(
        "SELECT payload FROM peer_message_outbox WHERE id=?1 AND state IN ('pending','retrying')",
        [id], |row| row.get(0),
    ).optional()?;
    if let Some(payload) = pending {
        let message: PeerSend = serde_json::from_str(&payload)?;
        if reconcile_build_route(root, &message, false)? { return Ok(None); }
    }
    // Atomic lease prevents simultaneous MCP and daemon retries from owning a
    // row. The cloud key also protects against a crash after cloud acceptance.
    let claimed: Option<(String, u32, Option<String>)> = conn
        .query_row(
            "UPDATE peer_message_outbox SET state='retrying',attempts=attempts+1,next_attempt_at=?2,last_error=NULL
         WHERE id=?1 AND state IN ('pending','retrying') AND next_attempt_at<=?3 AND created_at>?4
         RETURNING payload,attempts,json_extract(payload,'$.build_route_delivery_key')",
            params![id, now + SEND_LEASE_SECS, now, now - OUTBOX_TTL_SECS],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((payload, attempts, delivery_key)) = claimed else {
        return Ok(None);
    };
    let message: PeerSend = serde_json::from_str(&payload)?;
    let delivery = delivery_key.map(|dedupe_key| PeerSend { dedupe_key, ..message.clone() });
    let result = http_mailbox(root)
        .ok_or_else(|| "not logged in to Cassy Cloud".to_string())
        .and_then(|m| m.send(delivery.as_ref().unwrap_or(&message)));
    match result {
        Ok(receipt) => {
            conn.execute("UPDATE peer_message_outbox SET state='sent',cloud_id=?2,last_error=NULL WHERE id=?1 AND state='retrying' AND attempts=?3", params![id,receipt.id,attempts])?;
            Ok(Some(Ok(receipt)))
        }
        Err(cause) => {
            let retryable = retryable(&cause)
                && !(message.dedupe_key.starts_with("build-route:") && attempts >= BUILD_ROUTE_SEND_ATTEMPTS);
            let state = if retryable { "retrying" } else { "abandoned" };
            let delay = (5_i64 * (1_i64 << attempts.saturating_sub(1).min(3))).min(30);
            conn.execute("UPDATE peer_message_outbox SET state=?2,last_error=?3,next_attempt_at=?4 WHERE id=?1 AND state='retrying' AND attempts=?5", params![id,state,cause,now+delay,attempts])?;
            if !retryable { reconcile_build_route(root, &message, true)?; }
            Ok(Some(Err(failed(cause, retryable.then_some(id)))))
        }
    }
}

fn reconcile_build_route(root: &Path, message: &PeerSend, send_failed: bool) -> anyhow::Result<bool> {
    if !message.dedupe_key.starts_with("build-route:") { return Ok(false); }
    crate::factory_build_routing::reconcile_retry(
        root, &message.sender_agent_id, &message.dedupe_key, send_failed,
    ).map_err(anyhow::Error::msg)
}

fn retryable(cause: &str) -> bool {
    if cause.contains("not logged in") {
        return false;
    }
    // All permanent HTTP refusals stop. Throttling and request timeouts retry.
    !(400..500).any(|code| code != 408 && code != 429 && cause.contains(&format!("({code})")))
}

/// Local state, including the cloud id after acceptance. Does no network I/O.
pub fn outbox_status_text(root: &Path, id: &str) -> Result<Option<String>, String> {
    let Some(local) = id.strip_prefix("peer-outbox:") else {
        return Ok(None);
    };
    let local: i64 = local
        .parse()
        .map_err(|_| "invalid peer outbox id".to_string())?;
    (|| -> anyhow::Result<String> {
        let conn = connection(root)?;
        let (state, attempts, cloud, cause): (String, u32, Option<String>, Option<String>) = conn
            .query_row(
            "SELECT state,attempts,cloud_id,last_error FROM peer_message_outbox WHERE id=?1",
            [local],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        Ok(format!(
            "Peer outbox {id}: {state} (attempts: {attempts}){}{}",
            cloud
                .map(|id| format!(
                    "; cloud message {id}; check message_status id={id} for delivery"
                ))
                .unwrap_or_default(),
            cause
                .map(|cause| format!("; cause: {cause}"))
                .unwrap_or_default()
        ))
    })()
    .map(Some)
    .map_err(|e| e.to_string())
}

pub(super) fn tick(root: &Path, session: &str) -> Result<(), String> {
    tick_at(root, session, chrono::Utc::now().timestamp()).map_err(|e| e.to_string())
}

fn tick_at(root: &Path, session: &str, now: i64) -> anyhow::Result<()> {
    let conn = connection(root)?;
    conn.execute("UPDATE peer_message_outbox SET state='abandoned',last_error=COALESCE(last_error,'mailbox unavailable') || '; retry TTL expired' WHERE state IN ('pending','retrying') AND created_at<=?1 AND next_attempt_at<=?2", params![now-OUTBOX_TTL_SECS,now])?;
    // Cancellation must not wait for next_attempt_at or another spawn. Also
    // recover an expiry interrupted between the terminal outbox write and note.
    let routes = {
        let mut stmt = conn.prepare("SELECT id,payload,state='abandoned' AND attempts>0 AND COALESCE(last_error,'')!='build route expired; local admission restored' FROM peer_message_outbox WHERE cloud_id IS NULL AND (state IN ('pending','retrying') OR (state='abandoned' AND notice_sent=0)) AND json_valid(payload) AND json_extract(payload,'$.dedupe_key') LIKE 'build-route:%'")?;
        stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut failed_routes = std::collections::HashSet::new();
    for (id, payload, send_failed) in routes {
        if let Err(error) = serde_json::from_str::<PeerSend>(&payload)
            .map_err(anyhow::Error::from)
            .and_then(|message| reconcile_build_route(root, &message, send_failed))
        {
            tracing::warn!(outbox_id = id, %error, "build-route revalidation failed; leaving ask pending");
            failed_routes.insert(id);
        }
    }
    // An accepted ask still unstaffed at its lifetime is retired and
    // re-routed or staffed locally, with no supervisor or re-spawn needed.
    let lifetimes = {
        let mut stmt = conn.prepare("SELECT id,json_extract(payload,'$.dedupe_key') FROM peer_message_outbox WHERE state='sent' AND cloud_id IS NOT NULL AND created_at<=?1 AND json_valid(payload) AND json_extract(payload,'$.dedupe_key') LIKE 'build-route:%' AND json_extract(payload,'$.lifetime_checked') IS NULL")?;
        stmt.query_map([now - crate::factory_build_routing::ROUTE_LIFETIME_SECS], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, key) in lifetimes {
        match crate::factory_build_routing::reclaim(root, session, &key, None) {
            Ok(true) => {
                conn.execute("UPDATE peer_message_outbox SET payload=json_set(payload,'$.lifetime_checked',1) WHERE id=?1", [id])?;
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(outbox_id = id, %error, "build-route lifetime re-check failed; retrying next tick"),
        }
    }
    let notices = {
        let mut stmt = conn.prepare("SELECT id,sender_agent_id,sender_name,sender_session,recipient,last_error FROM peer_message_outbox WHERE state='abandoned' AND notice_sent=0")?;
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !notices.is_empty() {
        let queue = crate::store::open_prompt_queue_store(root)?;
        for (id, sender, name, session, recipient, cause) in notices {
            notify_abandoned(
                queue.as_ref(),
                &sender,
                &name,
                session.as_deref(),
                id,
                &recipient,
                &cause,
            )?;
            conn.execute(
                "UPDATE peer_message_outbox SET notice_sent=1 WHERE id=?1",
                [id],
            )?;
        }
    }
    let due = {
        let mut stmt = conn.prepare("SELECT id FROM peer_message_outbox WHERE state IN ('pending','retrying') AND next_attempt_at<=?1 ORDER BY id")?;
        stmt.query_map(params![now], |r| r.get::<_, i64>(0))?
            .filter(|row| match row { Ok(id) => !failed_routes.contains(id), Err(_) => true })
            .take(2)
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in due {
        let _ = attempt(root, id, now)?;
    }
    alert_undelivered(root, &conn, now)
}

/// GH #1731 §4: Cloud's "queued" receipt reads as sent, so a peer that has
/// not claimed the message leaves its sender waiting unawares. Each accepted
/// ordinary send gets one Cloud status read once it is due; any outcome but
/// delivery alerts the sender. `notice_sent` records that the read settled.
fn alert_undelivered(root: &Path, conn: &Connection, now: i64) -> anyhow::Result<()> {
    let held = {
        let mut stmt = conn.prepare("SELECT id,cloud_id,sender_agent_id,sender_name,sender_session,recipient,created_at FROM peer_message_outbox WHERE state='sent' AND notice_sent=0 AND cloud_id IS NOT NULL AND created_at<=?1 AND created_at>?2 AND json_valid(payload) AND json_extract(payload,'$.dedupe_key') LIKE 'peer:%' ORDER BY id LIMIT 2")?;
        stmt.query_map(params![now - DELIVERY_ALERT_SECS, now - OUTBOX_TTL_SECS], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let Some(mailbox) = held.first().and_then(|_| http_mailbox(root)) else { return Ok(()) };
    for (id, cloud_id, sender, name, session, recipient, created_at) in held {
        let status = match mailbox.status(&cloud_id) {
            Ok(status) => status.status,
            Err(error) => {
                tracing::warn!(outbox_id = id, %error, "peer delivery status unavailable; rechecking next tick");
                continue;
            }
        };
        if status != "delivered" {
            let (target, session) = match crate::store::open_agent_store(root)?.get(&sender) {
                Ok(agent) if matches!(agent.status, AgentStatus::Active | AgentStatus::Idle) => (agent.name, agent.factory_session),
                _ => (name, session),
            };
            let body = format!(
                "Peer message {cloud_id} to {recipient} is still {status} in Cassy Cloud {}s after it was sent; the peer has not received it. Check message_status id={cloud_id}, or reach the peer another way if it is urgent.",
                now - created_at,
            );
            crate::store::open_prompt_queue_store(root)?.enqueue_idempotent(
                "delivery-watchdog", &target, &body, session.as_deref(),
                Some(&format!("Peer message {cloud_id} still {status}")), None,
                &format!("peer-delivery-delayed:{cloud_id}"), Some(&QueueOrigin::Daemon),
            )?;
        }
        conn.execute("UPDATE peer_message_outbox SET notice_sent=1 WHERE id=?1", [id])?;
    }
    Ok(())
}

fn notify_abandoned(
    queue: &dyn PromptQueueStore,
    sender: &str,
    name: &str,
    session: Option<&str>,
    id: i64,
    recipient: &str,
    cause: &str,
) -> anyhow::Result<()> {
    queue.notify_peer_send_abandoned(sender, name, session, id, recipient, cause)?;
    Ok(())
}

/// One ask this supervisor sent a peer that no peer reply answers yet
/// (cas-bddf9).
#[derive(Debug, Clone)]
pub struct OpenPeerAsk {
    /// Cloud peer message id; absent while the ask is still queued.
    pub cloud_id: Option<String>,
    pub recipient: String,
    pub body: String,
    /// An arrived answer that could not safely be associated with this ask.
    pub unlinked_answer: Option<String>,
}

struct PendingAsk {
    ask: OpenPeerAsk,
    sender_name: String,
    peer_id: Option<String>,
    created_at: i64,
    answered: bool,
}

impl PendingAsk {
    fn from_peer(&self, reply: &PeerEnvelope) -> bool {
        match self.peer_id.as_deref() {
            Some(id) => id == reply.sender_agent_id,
            None => self.ask.recipient.eq_ignore_ascii_case(
                &format!("{}@{}", reply.sender_name, reply.machine),
            ),
        }
    }
}

fn names_ask(body: &str, id: &str) -> bool {
    body.match_indices(id).any(|(at, _)| {
        let part = |c: char| c.is_ascii_alphanumeric() || c == '-';
        !body[..at].chars().next_back().is_some_and(part)
            && !body[at + id.len()..].chars().next().is_some_and(part)
    })
}

/// Cassy task ids (`cas-<hex>`) named in `body`.
fn task_ids(body: &str) -> impl Iterator<Item = &str> {
    static TASK_ID: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bcas-[0-9a-f]{4,16}\b").expect("task id pattern"));
    TASK_ID.find_iter(body).map(|found| found.as_str())
}

/// Open asks from `sender_agent_id` within `window_secs` (explicit `kind=ask`).
/// Reply IDs survive succession. Unlinked typed answers need an open ask ID or
/// exactly one open ask per peer. Replay by arrival; exclude abandoned sends.
pub fn open_asks(root: &Path, sender_agent_id: &str, window_secs: i64) -> Vec<OpenPeerAsk> {
    let Ok(conn) = connection(root) else {
        return Vec::new();
    };
    let since = chrono::Utc::now().timestamp() - window_secs;
    let Ok(mut statement) = conn.prepare(
        "SELECT o.cloud_id, o.recipient, json_extract(o.payload, '$.body'),
                o.sender_name, json_extract(o.payload, '$.recipient_agent_id'), o.created_at
         FROM peer_message_outbox o
         WHERE o.sender_agent_id = ?1 AND o.created_at >= ?2 AND o.state != 'abandoned'
           AND json_extract(o.payload, '$.body') LIKE '<cas-peer-intent kind=\"ask\"/>%'
         ORDER BY o.id",
    ) else {
        return Vec::new();
    };
    let mut asks: Vec<_> = statement
        .query_map(params![sender_agent_id, since], |row| {
            Ok(PendingAsk {
                ask: OpenPeerAsk {
                    cloud_id: row.get(0)?,
                    recipient: row.get(1)?,
                    body: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    unlinked_answer: None,
                },
                sender_name: row.get(3)?,
                peer_id: row.get(4)?,
                created_at: row.get(5)?,
                answered: false,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    if asks.is_empty() {
        return Vec::new();
    }
    let replies = (|| -> rusqlite::Result<Vec<(String, String, String, i64)>> {
        let mut statement = conn.prepare(
            "SELECT source, target, prompt, CAST(strftime('%s', created_at) AS INTEGER) AS epoch
             FROM prompt_queue WHERE source LIKE 'peer:%' AND epoch >= ?1 ORDER BY epoch, id",
        )?;
        Ok(statement.query_map([since], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?.filter_map(Result::ok).collect())
    })().unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    for (source, target, prompt, arrived_at) in replies {
        let Some(reply) = parse_envelope(&prompt) else { continue; };
        if source != format!("peer:{}@{}", reply.sender_name, reply.machine)
            || !seen.insert(reply.id.clone())
        {
            continue;
        }
        // Preserve the existing Cloud reply-link contract, including a live
        // successor answering mail routed from its retired predecessor.
        if let Some(id) = reply.in_reply_to.as_deref()
            && let Some(linked) = asks.iter().position(|ask| ask.ask.cloud_id.as_deref() == Some(id))
        {
            asks[linked].answered = true;
            // cas-6b42: one answer often covers several asks. It also clears
            // earlier open asks to the same peer whose tasks it or its linked
            // ask names.
            if reply.kind == Some(PeerMessageKind::Answer) {
                let body = prompt.split_once('\n').map(|(_, body)| body).unwrap_or("");
                let covered: std::collections::HashSet<String> = task_ids(&asks[linked].ask.body)
                    .chain(task_ids(body)).map(str::to_owned).collect();
                for ask in &mut asks {
                    let mut tasks = task_ids(&ask.ask.body).peekable();
                    if !ask.answered && ask.ask.cloud_id.is_some() && ask.created_at <= arrived_at
                        && ask.from_peer(&reply)
                        && (target == ask.sender_name || target == sender_agent_id)
                        && tasks.peek().is_some()
                        && tasks.all(|task| covered.contains(task))
                    {
                        ask.answered = true;
                    }
                }
            }
            continue;
        }
        // Wake intent must not discard an explicit Cloud answer link. These
        // kinds still cannot answer an ask through implicit correlation.
        if matches!(reply.kind, Some(PeerMessageKind::Receipt | PeerMessageKind::Quiet | PeerMessageKind::Status)) {
            continue;
        }
        let candidates: Vec<_> = asks.iter().enumerate().filter_map(|(i, ask)| {
            (!ask.answered && ask.created_at <= arrived_at && ask.from_peer(&reply)
                && (target == ask.sender_name || target == sender_agent_id)).then_some(i)
        }).collect();
        let answer = if reply.in_reply_to.is_none() && reply.kind == Some(PeerMessageKind::Answer) {
            let body = prompt.split_once('\n').map(|(_, body)| body).unwrap_or("");
            let named: Vec<_> = asks.iter().enumerate().filter_map(|(i, ask)| {
                ask.ask.cloud_id.as_deref().is_some_and(|id| names_ask(body, id)).then_some(i)
            }).collect();
            match named.as_slice() {
                [i] if candidates.contains(i) => Some(*i),
                [] if candidates.len() == 1 => Some(candidates[0]),
                _ => None,
            }
        } else {
            None
        };
        if let Some(i) = answer.filter(|&i| asks[i].ask.cloud_id.is_some()) {
            asks[i].answered = true;
        } else if reply.kind == Some(PeerMessageKind::Answer) {
            for i in candidates {
                asks[i].ask.unlinked_answer.get_or_insert_with(|| reply.id.clone());
            }
        }
    }
    asks.into_iter().filter(|ask| !ask.answered).map(|ask| ask.ask).collect()
}
