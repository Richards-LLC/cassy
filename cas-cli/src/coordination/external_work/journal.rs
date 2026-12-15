use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    CLAIM_RENEW_EVERY, DueRenewal, EXTERNAL_WORK_SCHEMA_STATEMENTS, JournalError, JournalOperation,
    RECONCILE_BATCH_LIMIT, SqliteRequestJournal, with_reply_ready,
};

const CLAIM_REPLAY_WINDOW_SECS: i64 = 600;

const EXTERNAL_WORK_TRIGGER_SCHEMA: &str = r#"
CREATE TRIGGER IF NOT EXISTS external_work_request_immutable
BEFORE UPDATE OF request_id, kind, input_digest, input_json ON external_work_operations
BEGIN SELECT RAISE(ABORT, 'external work request identity is immutable'); END;
CREATE TRIGGER IF NOT EXISTS external_work_wire_immutable
BEFORE UPDATE OF wire_json ON external_work_operations
WHEN OLD.wire_json IS NOT NULL AND NEW.wire_json IS NOT OLD.wire_json
BEGIN SELECT RAISE(ABORT, 'external work wire request is immutable'); END;
"#;

impl SqliteRequestJournal {
    pub fn open(cas_dir: &Path) -> Result<Self, JournalError> {
        let connection = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db"))
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        let journal = Self { conn: connection };
        journal.init()?;
        Ok(journal)
    }

    pub fn open_connection(connection: Connection) -> Result<Self, JournalError> {
        let journal = Self {
            conn: Arc::new(Mutex::new(connection)),
        };
        journal.init()?;
        Ok(journal)
    }

    pub fn init(&self) -> Result<(), JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let schema = EXTERNAL_WORK_SCHEMA_STATEMENTS.join(";\n");
        conn.execute_batch(&schema)
            .and_then(|()| conn.execute_batch(EXTERNAL_WORK_TRIGGER_SCHEMA))
            .map_err(|error| JournalError::Storage(error.to_string()))
    }

    /// Persist the immutable request before any provider call. Reusing a
    /// request ID with changed input is rejected locally.
    pub fn prepare(
        &self,
        request_id: &str,
        kind: &str,
        input: &Value,
    ) -> Result<(JournalOperation, bool), JournalError> {
        let input_json = canonical_json(input)?;
        let digest = digest(&input_json);
        let now = Utc::now().to_rfc3339();
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let transaction = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        let existing = load_operation(&transaction, request_id)?;
        let created = if let Some(existing) = existing {
            if existing.kind != kind || existing.input_digest != digest {
                return Err(JournalError::IdempotencyConflict {
                    request_id: request_id.to_string(),
                });
            }
            false
        } else {
            transaction
                .execute(
                    "INSERT INTO external_work_operations
                     (request_id, kind, input_digest, input_json, stage, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 'prepared', ?5, ?5)",
                    params![request_id, kind, digest, input_json, now],
                )
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            true
        };
        let operation = load_operation(&transaction, request_id)?.ok_or_else(|| {
            JournalError::Storage("prepared operation disappeared in transaction".into())
        })?;
        transaction
            .commit()
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        Ok((operation, created))
    }

    /// Freeze the actual provider body before dispatch. It can be set once;
    /// later retries always use the original body and request ID.
    pub fn set_wire_request(&self, request_id: &str, wire: &Value) -> Result<(), JournalError> {
        let wire_json = canonical_json(wire)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let changed = conn
            .execute(
                "UPDATE external_work_operations SET wire_json = ?2, stage = 'ready', updated_at = ?3
                 WHERE request_id = ?1 AND (wire_json IS NULL OR wire_json = ?2)",
                params![request_id, wire_json, Utc::now().to_rfc3339()],
            )
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        if changed == 0 {
            let row = load_operation(&*conn, request_id)?;
            return match row {
                Some(_) => Err(JournalError::Storage(
                    "attempted to change frozen provider request".into(),
                )),
                None => Err(JournalError::Missing(request_id.to_string())),
            };
        }
        Ok(())
    }

    pub fn begin_attempt(&self, request_id: &str) -> Result<bool, JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let changed = conn
            .execute(
                "UPDATE external_work_operations SET stage='dispatching', attempts=attempts+1,
                 updated_at=?2 WHERE request_id=?1 AND wire_json IS NOT NULL
                 AND (kind != 'claim_recovery' OR stage = 'awaiting_readback')",
                params![request_id, Utc::now().to_rfc3339()],
            )
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        if changed == 0 && load_operation(&conn, request_id)?.is_none() {
            return Err(JournalError::Missing(request_id.to_string()));
        }
        Ok(changed == 1)
    }

    /// Reserve one recovery claim under the original caller's immutable request.
    /// The child cannot dispatch until Violet has settled the named reply.
    pub(super) fn reserve_reply_recovery(
        &self,
        request_id: &str,
        held: &Value,
    ) -> Result<JournalOperation, JournalError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        let parent = load_operation(&tx, request_id)?
            .ok_or_else(|| JournalError::Missing(request_id.into()))?;
        let saved: Value = parent
            .response_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| JournalError::Storage(e.to_string()))?
            .unwrap_or(Value::Null);
        let child_id = if let Some(id) = saved
            .pointer("/_reply_recovery/request_id")
            .and_then(Value::as_str)
        {
            id.to_string()
        } else {
            let id = Uuid::new_v4().to_string();
            let mut wire: Value =
                serde_json::from_str(parent.wire_json.as_deref().ok_or_else(|| {
                    JournalError::Storage("recovery requires a frozen claim".into())
                })?)
                .map_err(|e| JournalError::Storage(e.to_string()))?;
            wire["request_id"] = json!(id);
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO external_work_operations
                (request_id,kind,input_digest,input_json,wire_json,stage,created_at,updated_at)
                VALUES (?1,'claim_recovery',?2,?3,?4,'awaiting_readback',?5,?5)",
                params![
                    id,
                    parent.input_digest,
                    parent.input_json,
                    canonical_json(&wire)?,
                    now
                ],
            )
            .map_err(|e| JournalError::Storage(e.to_string()))?;
            let mut response = held.clone();
            response["_reply_recovery"] = json!({"request_id":id,"held":held});
            tx.execute(
                "UPDATE external_work_operations SET response_json=?2,stage='retry_wait',
                next_retry_ms=NULL,updated_at=?3 WHERE request_id=?1",
                params![request_id, canonical_json(&response)?, now],
            )
            .map_err(|e| JournalError::Storage(e.to_string()))?;
            id
        };
        let child =
            load_operation(&tx, &child_id)?.ok_or_else(|| JournalError::Missing(child_id))?;
        tx.commit()
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        Ok(child)
    }

    /// Keep the recovery pointer private and durable even when the child returns
    /// an uncertain result. Held readbacks are retryable without reposting.
    pub(super) fn record_reply_recovery(
        &self,
        request_id: &str,
        response: &Value,
        retry: Option<Duration>,
    ) -> Result<(), JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let next_retry = retry.map(|delay| {
            Utc::now()
                .timestamp_millis()
                .saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX))
        });
        conn.execute("UPDATE external_work_operations SET response_json=json_set(?2,'$._reply_recovery',
                json_extract(response_json,'$._reply_recovery')),stage=?3,next_retry_ms=?4,
                lease_token=NULL,lease_until_ms=NULL,updated_at=?5 WHERE request_id=?1 AND stage != 'terminal'",
            params![request_id, canonical_json(response)?, if retry.is_some() { "retry_wait" } else { "terminal" },
                next_retry, Utc::now().to_rfc3339()])
            .map_err(|e| JournalError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn record_result(
        &self,
        request_id: &str,
        response: &Value,
        retry_after: Option<Duration>,
    ) -> Result<(), JournalError> {
        let response_json = canonical_json(response)?;
        let code = response
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let retry = matches!(
            code,
            "pending" | "outcome_unknown" | "authority_unavailable"
        );
        let stage = if retry { "retry_wait" } else { "terminal" };
        let retry_at = retry.then(|| {
            Utc::now().timestamp_millis()
                + retry_after.unwrap_or(Duration::from_secs(2)).as_millis() as i64
        });
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let changed = conn
            .execute(
                "UPDATE external_work_operations SET stage=?2, response_json=?3,
                 next_retry_ms=?4, lease_token=NULL, lease_until_ms=NULL, updated_at=?5
                 WHERE request_id=?1
                   AND json_extract(COALESCE(response_json, '{}'), '$._reply_recovery') IS NULL",
                params![
                    request_id,
                    stage,
                    response_json,
                    retry_at,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        if changed == 0 && load_operation(&conn, request_id)?.is_none() {
            return Err(JournalError::Missing(request_id.to_string()));
        }
        Ok(())
    }

    pub fn get(&self, request_id: &str) -> Result<Option<JournalOperation>, JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        load_operation(&*conn, request_id)
    }

    /// Local evidence for degraded stakeholder warnings, never shared authority.
    pub fn read_stakeholder_contact_evidence(cas_dir: &Path) -> Result<Vec<Value>, JournalError> {
        let path = cas_dir.join("cas.db");
        if !path.exists() { return Ok(Vec::new()); }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='external_work_operations')", [], |row| row.get(0)
        ).map_err(|error| JournalError::Storage(error.to_string()))?;
        if !exists { return Ok(Vec::new()); }
        Self { conn: Arc::new(Mutex::new(conn)) }.stakeholder_contact_evidence()
    }

    /// Existing journal rows only; does not create a second evidence store.
    pub fn stakeholder_contact_evidence(&self) -> Result<Vec<Value>, JournalError> {
        let conn = self.conn.lock().map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let mut query = conn.prepare(
            "SELECT response_json FROM external_work_operations WHERE kind='stakeholder_contact' AND response_json IS NOT NULL ORDER BY updated_at DESC, rowid DESC"
        ).map_err(|error| JournalError::Storage(error.to_string()))?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        rows.map(|row| {
            let row = row.map_err(|error| JournalError::Storage(error.to_string()))?;
            serde_json::from_str(&row).map_err(|error| JournalError::Storage(error.to_string()))
        }).collect()
    }

    /// Advisory task preflight over the existing request journal. The service
    /// refreshes authority through Violet/Cloud; this cache never grants a post
    /// or a claim. Follow later renew/release/transfer receipts for the resource.
    pub(crate) fn task_source_receipt(&self, source: &str, project: &str) -> Result<Option<Value>, JournalError> {
        Ok(self.source_receipts(source, project)?.into_iter().next().filter(|receipt| {
            receipt["resource"]["state"] == "claimed"
                && receipt["visible_owner"]["registration_id"].is_string()
                && receipt["expires_at"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| at > Utc::now())
        }))
    }

    /// Status-only authority survives expiry/release of the reply claim.
    /// Accepted claim receipts already durably capture the owner. Follow every
    /// later observed owner, including a peer's takeover, but never grant a
    /// reply intent or a message post from this historical evidence.
    pub(crate) fn source_status_owner(&self, source: &str, project: &str) -> Result<Option<String>, JournalError> {
        let mut receipts = self.source_receipts(source, project)?;
        // A delayed response from an older claim must never undo an observed
        // takeover. Stable sorting retains observation order within one CAS
        // generation, including released receipts without a visible owner.
        receipts.sort_by_key(|receipt| std::cmp::Reverse(receipt["generation"].as_u64().unwrap_or(0)));
        Ok(receipts.iter().find_map(|receipt| {
            receipt["visible_owner"]["registration_id"].as_str()
                .filter(|owner| !owner.is_empty()).map(str::to_string)
        }))
    }

    fn source_receipts(&self, source: &str, project: &str) -> Result<Vec<Value>, JournalError> {
        fn alias(source: &str) -> Option<String> {
            let url = url::Url::parse(source).ok()?;
            let parts = url.path_segments()?.collect::<Vec<_>>();
            if url.scheme() != "https" || !url.host_str()?.ends_with(".slack.com")
                || parts.len() != 3 || parts[0] != "archives" { return None; }
            let root = url.query_pairs().find(|(key, _)| key == "thread_ts")
                .map(|(_, value)| value.replace('.', ""))
                .or_else(|| parts[2].strip_prefix('p').map(str::to_owned))?;
            if root.is_empty() || !root.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
            Some(format!("{}/{}/{root}", url.host_str()?, parts[1]))
        }
        let Some(source) = alias(source) else { return Ok(Vec::new()); };
        let rows: Vec<(String, String)> = {
            let conn = self.conn.lock().map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
            let mut query = conn.prepare("SELECT input_json, response_json FROM external_work_operations WHERE response_json IS NOT NULL ORDER BY updated_at DESC, rowid DESC")
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|error| JournalError::Storage(error.to_string()))?
                .collect::<Result<_, _>>().map_err(|error| JournalError::Storage(error.to_string()))?
        };
        let rows = rows.into_iter().filter_map(|(input, response)| Some((
            serde_json::from_str::<Value>(&input).ok()?, serde_json::from_str::<Value>(&response).ok()?
        ))).filter(|(input, _)| input["project_id"].as_str() == Some(project)).collect::<Vec<_>>();
        let resource = rows.iter().find_map(|(input, response)| {
            (input["external_ref"].as_str().and_then(alias).as_deref() == Some(source.as_str()))
                .then(|| response["receipt"]["resource"]["id"].as_str().map(str::to_owned)).flatten()
        });
        let Some(resource) = resource else { return Ok(Vec::new()); };
        Ok(rows.into_iter().filter_map(|(_, response)| {
            let receipt = &response["receipt"];
            (receipt["resource"]["id"].as_str() == Some(resource.as_str())).then(|| receipt.clone())
        }).collect())
    }

    pub fn has_due(&self, now_ms: i64) -> Result<bool, JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM external_work_operations
                WHERE kind NOT IN ('stakeholder_contact','stakeholder_reservation','claim_recovery')
                  AND stage IN ('prepared','retry_wait','dispatching')
                  AND (next_retry_ms IS NULL OR next_retry_ms <= ?1)
                  AND (lease_until_ms IS NULL OR lease_until_ms <= ?1)
             )",
            [now_ms],
            |row| row.get(0),
        )
        .map_err(|error| JournalError::Storage(error.to_string()))
    }

    /// Held thread claims due to renew at `now`, most urgent first. A claim
    /// qualifies only while the newest operation on its newest generation is a
    /// settled claim, renew or accept that left `registration_id` (any for
    /// `None`) its unexpired owner at least [`CLAIM_RENEW_EVERY`] ago; a
    /// release, handoff offer, newer owner, refusal or in-flight operation
    /// ends renewal.
    pub fn claims_due_for_renewal(
        &self,
        registration_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Vec<DueRenewal>, JournalError> {
        let rows: Vec<(String, String, String, Option<String>)> = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
            let mut query = conn
                .prepare(
                    "SELECT kind, stage, input_json, response_json FROM external_work_operations
                     WHERE kind IN ('claim','renew_claim','release_claim','transfer_claim','accept_claim')
                       AND updated_at >= ?2
                       AND (?1 IS NULL OR json_extract(input_json, '$.actor.registration_id') = ?1)
                     ORDER BY rowid",
                )
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            let since = (Utc::now() - chrono::Duration::seconds(CLAIM_REPLAY_WINDOW_SECS)).to_rfc3339();
            query
                .query_map(params![registration_id, since], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .map_err(|error| JournalError::Storage(error.to_string()))?
                .collect::<Result<_, _>>()
                .map_err(|error| JournalError::Storage(error.to_string()))?
        };
        let date = |value: &Value| {
            value
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc))
        };
        type Newest = ((u64, usize), Option<(DateTime<Utc>, DateTime<Utc>)>);
        let mut newest: std::collections::HashMap<String, Newest> =
            std::collections::HashMap::new();
        for (order, (kind, stage, input, response)) in rows.into_iter().enumerate() {
            let Ok(input) = serde_json::from_str::<Value>(&input) else { continue };
            let response = response
                .and_then(|saved| serde_json::from_str::<Value>(&saved).ok())
                .unwrap_or(Value::Null);
            let receipt = &response["receipt"];
            let settled = stage == "terminal";
            let never_happened = settled
                && response["code"] == "not_found"
                && response["reason"] == "unknown_request";
            let Some(resource) = receipt["resource"]["id"]
                .as_str()
                .or(input["resource_id"].as_str().filter(|_| !never_happened))
            else {
                continue;
            };
            let generation = receipt["generation"]
                .as_u64()
                .or(input["expected_generation"].as_u64())
                .unwrap_or(0);
            let owner = receipt["visible_owner"]["registration_id"].as_str();
            let live = (settled
                && matches!(kind.as_str(), "claim" | "renew_claim" | "accept_claim")
                && matches!(response["code"].as_str(), Some("acquired" | "completed"))
                && receipt["resource"]["state"] == "claimed"
                && owner.is_some()
                && owner == input["actor"]["registration_id"].as_str())
            .then(|| date(&receipt["observed_at"]).zip(date(&receipt["expires_at"])))
            .flatten();
            let rank = (generation, order);
            if newest.get(resource).is_none_or(|(held, _)| rank > *held) {
                newest.insert(resource.to_string(), (rank, live));
            }
        }
        let mut due: Vec<(DateTime<Utc>, DueRenewal)> = newest
            .into_iter()
            .filter_map(|(resource_id, ((generation, _), live))| {
                let (observed, expires) = live?;
                let aged = (now - observed)
                    .to_std()
                    .is_ok_and(|age| age >= CLAIM_RENEW_EVERY);
                (aged && now < expires && generation > 0 && Uuid::parse_str(&resource_id).is_ok())
                    .then_some((expires, DueRenewal { resource_id, generation }))
            })
            .collect();
        due.sort_by(|a, b| (a.0, &a.1.resource_id).cmp(&(b.0, &b.1.resource_id)));
        Ok(due.into_iter().map(|(_, claim)| claim).collect())
    }

    /// Atomically lease a bounded batch of due reconciliation operations.
    pub fn lease_due(
        &self,
        limit: usize,
        now_ms: i64,
        lease_for: Duration,
    ) -> Result<Vec<JournalOperation>, JournalError> {
        self.lease_due_for_claimant(limit, now_ms, lease_for, None)
    }

    pub(super) fn lease_due_for_claimant(
        &self,
        limit: usize,
        now_ms: i64,
        lease_for: Duration,
        registration_id: Option<&str>,
    ) -> Result<Vec<JournalOperation>, JournalError> {
        let limit = limit.clamp(1, RECONCILE_BATCH_LIMIT);
        let token = Uuid::new_v4().to_string();
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        let transaction = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        let request_ids = {
            let mut statement = transaction
                .prepare(
                    "SELECT request_id FROM external_work_operations
                 WHERE kind NOT IN ('stakeholder_contact','stakeholder_reservation','claim_recovery')
                   AND stage IN ('prepared','retry_wait','dispatching')
                       AND (?3 IS NULL OR kind != 'claim'
                            OR json_extract(input_json, '$.actor.registration_id') = ?3)
                       AND (next_retry_ms IS NULL OR next_retry_ms <= ?1)
                       AND (lease_until_ms IS NULL OR lease_until_ms <= ?1)
                     ORDER BY COALESCE(next_retry_ms, 0), created_at LIMIT ?2",
                )
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            statement
                .query_map(params![now_ms, limit as i64, registration_id], |row| row.get::<_, String>(0))
                .map_err(|error| JournalError::Storage(error.to_string()))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| JournalError::Storage(error.to_string()))?
        };
        let until = now_ms + lease_for.as_millis() as i64;
        let mut rows = Vec::with_capacity(request_ids.len());
        for request_id in request_ids {
            transaction
                .execute(
                    "UPDATE external_work_operations SET lease_token=?2, lease_until_ms=?3
                     WHERE request_id=?1",
                    params![request_id, token, until],
                )
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            if let Some(row) = load_operation(&transaction, &request_id)? {
                rows.push(row);
            }
        }
        transaction
            .commit()
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        Ok(rows)
    }

    pub fn clear_lease(&self, request_id: &str) -> Result<(), JournalError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
        conn.execute(
            "UPDATE external_work_operations SET lease_token=NULL, lease_until_ms=NULL
             WHERE request_id=?1",
            [request_id],
        )
        .map_err(|error| JournalError::Storage(error.to_string()))?;
        Ok(())
    }
}

impl SqliteRequestJournal {
    /// cas-8239 (GH #1300): the `violet_post` fields of `registration_id`'s
    /// current reply intent for the thread rooted at `reply_to`, so a reply
    /// can be posted without copying claim fields by hand. Only completed
    /// operations count, in the order they were made. A reply intent stays
    /// current until a later release, transfer, or a claim or accept at
    /// another generation retires it; a renewal extends its claim's expiry.
    /// A known managed thread without a live caller intent is refused; only
    /// an unknown thread yields `None` for ordinary Violet posting.
    pub fn current_reply_post(
        &self,
        registration_id: &str,
        reply_to: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Value>, JournalError> {
        let operations: Vec<(String, String, String)> = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| JournalError::Storage("connection lock poisoned".into()))?;
            let mut statement = conn
                .prepare(
                    "SELECT kind, input_json, response_json FROM external_work_operations
                     WHERE stage = 'terminal' AND response_json IS NOT NULL
                     ORDER BY created_at, rowid",
                )
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(|error| JournalError::Storage(error.to_string()))?;
            rows.collect::<Result<_, _>>().map_err(|error| JournalError::Storage(error.to_string()))?
        };
        // resource id -> (violet_post block, claim generation, claim expiry)
        let mut current: std::collections::HashMap<String, (Value, u64, Option<DateTime<Utc>>)> =
            std::collections::HashMap::new();
        let mut managed_thread = false;
        let expiry = |receipt: &Value| {
            receipt["expires_at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc))
        };
        for (kind, input, response) in operations {
            let (Ok(input), Ok(response)) =
                (serde_json::from_str::<Value>(&input), serde_json::from_str::<Value>(&response))
            else {
                continue;
            };
            let receipt = &response["receipt"];
            managed_thread |= receipt["resource"]["kind"] == "slack_thread"
                && receipt["resource"]["external_ref"]["root_ts"] == reply_to;
            let Some(resource) = input["resource_id"].as_str().or(receipt["resource"]["id"].as_str()) else {
                continue;
            };
            let resource = resource.to_string();
            let generation = receipt["generation"].as_u64();
            // A newer claim or a peer's release can supersede our cached
            // intent. Its receipt remains authoritative even when this actor
            // did not perform the mutation or the result is `acquired`.
            if current.get(&resource).is_some_and(|entry| {
                generation.is_some_and(|generation| generation != entry.1)
                    || receipt["resource"]["state"].as_str().is_some_and(|state| state != "claimed")
                    || receipt["visible_owner"]["registration_id"].as_str().is_some_and(|owner| owner != registration_id)
            }) {
                current.remove(&resource);
            }
            if input["actor"]["registration_id"] != registration_id || response["code"] != "completed" {
                continue;
            }
            match kind.as_str() {
                "reply_intent" => {
                    let Some(expected) = input["expected_generation"].as_u64() else { continue };
                    // Expiry is judged below, after any later renewal.
                    let ready = with_reply_ready(response.clone(), &resource, expected, DateTime::<Utc>::MIN_UTC);
                    match ready.get("violet_post") {
                        Some(block) => {
                            current.insert(resource, (block.clone(), expected, expiry(receipt)));
                        }
                        None => {
                            current.remove(&resource);
                        }
                    }
                }
                "renew_claim" => {
                    if let Some(entry) = current.get_mut(&resource)
                        && generation == Some(entry.1)
                    {
                        entry.2 = expiry(receipt).or(entry.2);
                    }
                }
                "release_claim" | "transfer_claim" => {
                    current.remove(&resource);
                }
                _ => {
                    if current.get(&resource).is_some_and(|entry| generation != Some(entry.1)) {
                        current.remove(&resource);
                    }
                }
            }
        }
        let intent = current
            .into_values()
            .filter(|(block, _, expires)| block["reply_to"] == reply_to && expires.is_some_and(|at| at > now))
            .map(|(block, _, _)| block)
            .next();
        if managed_thread && intent.is_none() {
            return Err(JournalError::ReplyAuthorityRequired);
        }
        Ok(intent)
    }
}

fn load_operation(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<JournalOperation>, JournalError> {
    conn.query_row(
        "SELECT request_id, kind, input_digest, input_json, wire_json, stage,
                response_json, attempts, next_retry_ms
         FROM external_work_operations WHERE request_id=?1",
        [request_id],
        |row| {
            Ok(JournalOperation {
                request_id: row.get(0)?,
                kind: row.get(1)?,
                input_digest: row.get(2)?,
                input_json: row.get(3)?,
                wire_json: row.get(4)?,
                stage: row.get(5)?,
                response_json: row.get(6)?,
                attempts: row.get(7)?,
                next_retry_ms: row.get(8)?,
            })
        },
    )
    .optional()
    .map_err(|error| JournalError::Storage(error.to_string()))
}

fn canonical_json(value: &Value) -> Result<String, JournalError> {
    serde_json::to_string(value).map_err(|error| JournalError::Storage(error.to_string()))
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
