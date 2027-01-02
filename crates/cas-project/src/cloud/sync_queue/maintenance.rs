use std::collections::HashSet;
use std::path::Path;

use chrono::{Duration, Utc};
use rusqlite::params;

use cas_store::{SqliteRuleStore, SqliteSkillStore, SqliteStore, SqliteTaskStore, StoreError};
use rusqlite::Connection;
use serde::Serialize;

use crate::cloud::CloudConfig;
use crate::cloud::sync_queue::{EntityType, SyncQueue};
use crate::error::CasError;
use crate::store::foreign_project_guard::ForeignProjectGuard;
use crate::store::share_policy::{
    eligible_for_team_entry, eligible_for_team_rule, eligible_for_team_skill,
    origin_is_foreign_or_unknown,
};
use crate::store::{SyncingRuleStore, load_canonical_sync_payload};
use crate::types::{Scope, Skill};

const MAX_AUTOMATIC_NETWORK_REARMS: i32 = 1;

fn is_transient_network_error(error: &str) -> bool {
    let Some(message) = error.strip_prefix("Network error:") else {
        return false;
    };
    let message = message.trim_start();
    let message = if let Some(url_and_cause) = message
        .strip_prefix("http://")
        .or_else(|| message.strip_prefix("https://"))
    {
        let Some((_, cause)) = url_and_cause.split_once(": ") else {
            return false;
        };
        cause
    } else {
        message
    };
    let message = message.to_ascii_lowercase();

    [
        "dns",
        "resolve",
        "lookup",
        "connect",
        "connection",
        "timeout",
        "timed out",
    ]
    .iter()
    .any(|term| message.contains(term))
}

fn parse_numeric_version(value: &str) -> Option<(u64, u64, u64)> {
    let core = value.trim().strip_prefix('v').unwrap_or(value.trim());
    let core = core.split(['-', '+']).next()?;
    let mut components = core.split('.');
    let major = components.next()?.parse().ok()?;
    let minor = components.next()?.parse().ok()?;
    let patch = components.next()?.parse().ok()?;
    if components.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn minimum_version_from_gate_error(error: &str) -> Option<(u64, u64, u64)> {
    let after_client = error.strip_prefix("Client version ").or_else(|| {
        error
            .find("Client version ")
            .map(|index| &error[index..])
            .and_then(|value| value.strip_prefix("Client version "))
    })?;
    let (client, minimum) = after_client.split_once(" is below minimum ")?;
    parse_numeric_version(client)?;
    parse_numeric_version(minimum.split_whitespace().next()?)
}

/// The build that is recording a queue verdict right now.
pub fn recording_client_version() -> &'static str {
    cas_types::CAS_VERSION
}

/// One queued upsert as [`SyncQueue::rebuild_payloads`] found it. Safe to
/// print: it contains no queued payload.
#[derive(Debug, Serialize)]
pub struct QueueRebuildRow {
    pub id: i64,
    pub entity_type: EntityType,
    pub entity_id: String,
    pub status: QueueRebuildStatus,
    /// Why a row was skipped.
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueRebuildStatus {
    /// The queued text equals the local row.
    Current,
    /// The queued text differs from the local row; a dry run left it.
    Stale,
    /// The queued text was replaced with the local row.
    Refreshed,
    /// The row was left as it is; see its reason.
    Skipped,
}

/// What an ordinary save may upload from this project now.
struct UploadPolicy {
    active_team: Option<String>,
    local_project: Option<String>,
    rule_guard: ForeignProjectGuard,
    held_rules: HashSet<String>,
}

impl UploadPolicy {
    fn load(conn: &Connection, cas_dir: &Path) -> Result<Self, CasError> {
        let project_root = cas_dir.parent().unwrap_or(cas_dir);
        let rules = conn
            .prepare("SELECT DISTINCT entity_id FROM sync_queue WHERE entity_type = 'rule'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            active_team: CloudConfig::load_from_cas_dir(cas_dir)?.active_team_id(),
            local_project: crate::cloud::resolve_canonical_id(cas_dir),
            rule_guard: ForeignProjectGuard::for_project_root(project_root),
            held_rules: rules
                .into_iter()
                .filter(|id| SyncingRuleStore::is_held(project_root, id))
                .collect(),
        })
    }
}

/// The text an ordinary save would queue for this row now, or why there is none.
fn stored_payload(
    conn: &Connection,
    policy: &UploadPolicy,
    entity_type: EntityType,
    id: &str,
    scope: Scope,
    team: &str,
) -> Result<String, String> {
    if !team.is_empty() && policy.active_team.as_deref() != Some(team) {
        return Err("queued for a team this project no longer uploads to".to_string());
    }
    if entity_type == EntityType::Rule && policy.held_rules.contains(id) {
        return Err("rule is on hold".to_string());
    }
    let refused = |reason: &str| Err(StoreError::Other(reason.to_string()));
    let read = || -> Result<(String, bool), StoreError> {
        Ok(match entity_type {
            EntityType::Entry => {
                let (_, entry) = SqliteStore::stored_entry(conn, id)?
                    .ok_or_else(|| StoreError::EntryNotFound(id.to_string()))?;
                if entry.tags.iter().any(|tag| tag == "user-prompt") {
                    return refused("prompt captures stay local");
                }
                (serde_json::to_string(&entry)?, eligible_for_team_entry(&entry))
            }
            EntityType::Rule => {
                let rule = SqliteRuleStore::get_on(conn, id)?;
                if policy.rule_guard.check_rule(&rule.content, &rule.tags).is_some() {
                    return refused("rule names another project");
                }
                (serde_json::to_string(&rule)?, eligible_for_team_rule(&rule))
            }
            EntityType::Skill => {
                let skill = Skill { scope, ..SqliteSkillStore::get_on(conn, id)? };
                (serde_json::to_string(&skill)?, eligible_for_team_skill(&skill))
            }
            EntityType::Task => {
                let task = SqliteTaskStore::stored_task(conn, id)?;
                let wire =
                    load_canonical_sync_payload(task, scope == Scope::Global, Some(""), false)?;
                (wire.payload, wire.current_team_id.is_some())
            }
            other => return refused(&format!("{other} rows are not rebuilt")),
        })
    };
    match read() {
        Ok((_, false)) if !team.is_empty() => Err("no longer shared with the team".to_string()),
        Ok((payload, _)) => {
            let body: serde_json::Value =
                serde_json::from_str(&payload).map_err(|error| error.to_string())?;
            if body["scope"] != "global"
                && origin_is_foreign_or_unknown(
                    body["origin_project"].as_str(),
                    policy.local_project.as_deref(),
                )
            {
                return Err("owned by another project".to_string());
            }
            Ok(payload)
        }
        Err(
            StoreError::EntryNotFound(_)
            | StoreError::RuleNotFound(_)
            | StoreError::TaskNotFound(_)
            | StoreError::NotFound(_),
        ) => Err("missing in the local store".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

impl SyncQueue {
    /// Replace the text of queued task, memory, rule and skill upserts (all of
    /// them when `ids` is empty) with the local rows. Nothing else of a queue
    /// row changes, and `sync_revisions` is not touched: only a pull settles a
    /// refused revision. Rows an ordinary save would not upload now are skipped.
    pub fn rebuild_payloads(
        &self,
        ids: &[i64],
        dry_run: bool,
    ) -> Result<Vec<QueueRebuildRow>, CasError> {
        let mut conn = self.conn.lock().unwrap();
        if !Self::has_queue_table(&conn)? {
            return Ok(Vec::new());
        }
        let policy = UploadPolicy::load(&conn, &self.cas_dir)?;
        let tx = conn.transaction_with_behavior(if dry_run {
            rusqlite::TransactionBehavior::Deferred
        } else {
            rusqlite::TransactionBehavior::Immediate
        })?;
        let queued = {
            let mut stmt = tx.prepare(
                "SELECT id, entity_type, entity_id, payload, COALESCE(team_id, '')
                 FROM sync_queue
                 WHERE operation = 'upsert' AND entity_type IN ('task', 'entry', 'rule', 'skill')
                 ORDER BY id",
            )?;
            stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        let mut rows = Vec::new();
        for (id, kind, entity_id, queued_payload, team) in queued {
            let Some(entity_type) = EntityType::parse(&kind) else { continue };
            if !ids.is_empty() && !ids.contains(&id) {
                continue;
            }
            let json = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).ok();
            let queued_json = queued_payload.as_deref().and_then(json);
            let scope = match queued_json.as_ref().and_then(|body| body.get("scope")?.as_str()) {
                Some("global") => Scope::Global,
                _ => Scope::Project,
            };
            let (status, reason) =
                match stored_payload(&tx, &policy, entity_type, &entity_id, scope, &team) {
                    Err(reason) => (QueueRebuildStatus::Skipped, Some(reason)),
                    Ok(payload) if queued_json.is_some() && queued_json == json(&payload) => {
                        (QueueRebuildStatus::Current, None)
                    }
                    Ok(_) if dry_run => (QueueRebuildStatus::Stale, None),
                    Ok(payload) => {
                        tx.execute(
                            "UPDATE sync_queue SET payload = ?2 WHERE id = ?1",
                            params![id, payload],
                        )?;
                        (QueueRebuildStatus::Refreshed, None)
                    }
                };
            rows.push(QueueRebuildRow { id, entity_type, entity_id, status, reason });
        }
        tx.commit()?;
        Ok(rows)
    }

    /// Count policy rejections, not verified duplicate deliveries. Status,
    /// doctor and sync show this routing mismatch without authorizing cleanup.
    pub fn team_owned_personal_rejection_count(&self) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE team_id = ''
             AND last_outcome = 'rejected' AND last_reason = 'team_owned_project'",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Mark an item as successfully synced (removes from queue).
    pub fn mark_synced(&self, id: i64) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sync_queue WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Mark an item as failed (increments retry count, stores error).
    pub fn mark_failed(&self, id: i64, error: &str) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            UPDATE sync_queue
            SET retry_count = retry_count + 1,
                last_error = ?2,
                failed_client_version = ?3
            WHERE id = ?1
            "#,
            params![id, error, recording_client_version()],
        )?;
        Ok(())
    }

    /// Persist the cloud's own per-row verdict for a queue row.
    ///
    /// The verdict is kept separately from `last_error` so reporting can group
    /// terminal rows by the reason the cloud gave (`project_mismatch`,
    /// `revision_conflict`, …) instead of string-matching a human diagnostic.
    /// Acknowledged rows are deleted by [`Self::mark_synced`] and never reach
    /// this path.
    pub fn record_row_outcome(
        &self,
        id: i64,
        outcome: &str,
        reason: Option<&str>,
    ) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sync_queue SET last_outcome = ?2, last_reason = ?3 WHERE id = ?1",
            params![id, outcome, reason],
        )?;
        Ok(())
    }

    /// Park a row that the cloud has conclusively rejected.
    ///
    /// Permanent ownership rejections cannot be repaired by retrying the
    /// exact same request.  Set the retry count directly to the configured
    /// terminal threshold so the next sync excludes it, while retaining the
    /// row and its operator-facing diagnostic for `cas cloud queue --verbose`.
    pub fn park_failed(&self, id: i64, error: &str, max_retries: i32) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sync_queue
             SET retry_count = MAX(retry_count, ?2),
                 last_error = ?3,
                 failed_client_version = ?4
             WHERE id = ?1",
            params![id, max_retries, error, recording_client_version()],
        )?;
        Ok(())
    }

    /// Preserve a server-side refusal on a still-retryable queue row.
    ///
    /// Unlike [`Self::mark_failed`], this deliberately does not increment the
    /// retry counter. A structured cloud `skipped` response is evidence that
    /// the server accepted the request but declined one or more rows; callers
    /// must retain those rows until the server can explain or resolve the
    /// conflict. Recording the diagnostic makes `cas cloud queue --verbose`
    /// useful without incorrectly parking the row as a transport failure.
    pub fn record_diagnostic(&self, id: i64, diagnostic: &str) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sync_queue SET last_error = ?2 WHERE id = ?1",
            params![id, diagnostic],
        )?;
        Ok(())
    }

    /// Mark all still-pending rows for a team as blocked by project
    /// registration, without consuming a retry. Registration happens before
    /// the team push, so these rows were never attempted and must remain
    /// eligible immediately after the operator pins or aliases the project.
    pub fn park_team_rows_for_registration_conflict(
        &self,
        team_id: &str,
        diagnostic: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE sync_queue
             SET last_outcome = 'parked',
                 last_reason = 'project_registration_conflict',
                 last_error = ?2
             WHERE team_id = ?1
               AND retry_count < ?3",
            params![team_id, diagnostic, max_retries],
        )?;
        Ok(changed)
    }

    /// Get the number of items in the queue.
    pub fn queue_depth(&self) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM sync_queue", [], |row| row.get(0))?;
        Ok(count as usize)
    }

    /// Get the number of pending items (under max retries).
    pub fn pending_count(&self, max_retries: i32) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE retry_count < ?1",
            params![max_retries],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Get pending count for a specific team.
    pub fn pending_count_for_team(
        &self,
        team_id: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sync_queue WHERE retry_count < ?1 AND team_id = ?2",
            params![max_retries, team_id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Get the number of pending personal rows for one entity scope.
    pub fn pending_count_for_entity_type(
        &self,
        entity_type: Option<crate::cloud::EntityType>,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            r#"
            SELECT COUNT(*) FROM sync_queue
            WHERE retry_count < ?1 AND (team_id IS NULL OR team_id = '')
              AND entity_type != 'knowledge_page'
              AND (?2 IS NULL OR entity_type = ?2)
            "#,
            params![max_retries, entity_type.map(|kind| kind.as_str())],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Get the number of failed personal rows for one entity scope.
    pub fn failed_count_for_entity_type(
        &self,
        entity_type: Option<crate::cloud::EntityType>,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            &format!(r#"
            SELECT COUNT(*) FROM sync_queue
            WHERE retry_count >= ?1 AND NOT {intentional}
              AND (team_id IS NULL OR team_id = '')
              AND entity_type != 'knowledge_page'
              AND (?2 IS NULL OR entity_type = ?2)
            "#, intentional = super::dependency_repair::INTENTIONAL_PARK),
            params![max_retries, entity_type.map(|kind| kind.as_str())],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Group terminal personal rows by the reason the cloud rejected them.
    ///
    /// Rows without a per-row verdict (transport failures, payload errors, or
    /// rows parked by a client that predates the verdict columns) are absent:
    /// callers report those under the plain failure count so a rejection
    /// breakdown never overstates what the cloud actually said.
    pub fn rejected_reason_counts_for_entity_type(
        &self,
        entity_type: Option<crate::cloud::EntityType>,
        max_retries: i32,
    ) -> Result<std::collections::BTreeMap<String, usize>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"
            SELECT COALESCE(NULLIF(TRIM(last_reason), ''), 'unspecified') AS reason, COUNT(*)
            FROM sync_queue
            WHERE retry_count >= ?1 AND (team_id IS NULL OR team_id = '')
              AND entity_type != 'knowledge_page'
              AND (?2 IS NULL OR entity_type = ?2)
              AND last_outcome = 'rejected'
            GROUP BY reason
            "#,
        )?;
        let rows = stmt.query_map(
            params![max_retries, entity_type.map(|kind| kind.as_str())],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize)),
        )?;
        rows.collect::<Result<std::collections::BTreeMap<_, _>, _>>()
            .map_err(CasError::from)
    }

    /// Get the number of failed rows for one active team.
    pub fn failed_count_for_team(
        &self,
        team_id: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM sync_queue WHERE retry_count >= ?1 AND team_id = ?2 AND NOT {}", super::dependency_repair::INTENTIONAL_PARK),
            params![max_retries, team_id],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Clear failed items older than the specified number of days.
    pub fn prune_failed(&self, older_than_days: i64, max_retries: i32) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let cutoff = Utc::now() - Duration::days(older_than_days);

        let deleted = conn.execute(
            r#"
            DELETE FROM sync_queue
            WHERE retry_count >= ?1 AND created_at < ?2
            "#,
            params![max_retries, cutoff.to_rfc3339()],
        )?;

        Ok(deleted)
    }

    /// Requeue every terminally failed row without discarding its last server
    /// diagnostic. This is the recovery path after an operator resolves a
    /// remote-side rejection (for example a project identity collision).
    pub fn retry_failed(&self, max_retries: i32) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let reset = conn.execute(
            "UPDATE sync_queue SET retry_count = 0, auto_rearm_count = 0 WHERE retry_count >= ?1",
            params![max_retries],
        )?;
        Ok(reset)
    }

    /// Requeue terminal rows whose last diagnostic contains a repaired reason.
    /// Matching is case-insensitive and substring-based because push errors
    /// retain structured reason text inside a user-readable diagnostic.
    pub fn retry_failed_for_reason(
        &self,
        reason: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Ok(0);
        }

        let conn = self.conn.lock().unwrap();
        let reset = conn.execute(
            "UPDATE sync_queue
             SET retry_count = 0, auto_rearm_count = 0
             WHERE retry_count >= ?1
               AND last_error IS NOT NULL
               AND instr(lower(last_error), lower(?2)) > 0",
            params![max_retries, reason],
        )?;
        Ok(reset)
    }

    /// Retry exact terminal queue identities, optionally intersected with a
    /// reason. Preserve evidence and pending rows; duplicate IDs are harmless.
    pub fn retry_failed_items(
        &self,
        ids: &[i64],
        reason: Option<&str>,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let reason = reason.map(str::trim);
        if ids.is_empty() || reason == Some("") {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut reset = 0;
        for id in ids {
            reset += tx.execute(
                "UPDATE sync_queue SET retry_count=0, auto_rearm_count=0
                 WHERE id=?1 AND retry_count>=?2
                   AND (?3 IS NULL OR instr(lower(COALESCE(last_error,'')), lower(?3))>0)",
                params![id, max_retries, reason],
            )?;
        }
        tx.commit()?;
        Ok(reset)
    }

    /// Re-arm exhausted transient network failures for a team after a Cloud
    /// push succeeds. Each row gets one automatic retry budget; HTTP auth
    /// responses, rejections and intentional parks remain terminal until an
    /// explicit retry or a new local mutation.
    pub fn rearm_transient_network_failures_after_success(
        &self,
        team_id: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        if team_id.trim().is_empty() {
            return Ok(0);
        }
        self.rearm_transient_network_failures_for_scope(team_id, max_retries)
    }

    /// Re-arm personal exhausted transient network failures after a successful
    /// personal Cloud push. Each row shares the same one-time automatic retry
    /// budget and terminal-outcome exclusions as team rows.
    pub fn rearm_personal_transient_network_failures_after_success(
        &self,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        self.rearm_transient_network_failures_for_scope("", max_retries)
    }

    fn rearm_transient_network_failures_for_scope(
        &self,
        team_id: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        if max_retries <= 0 {
            return Ok(0);
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let candidates = {
            let mut stmt = tx.prepare(
                r#"
                SELECT id, last_error
                FROM sync_queue
                WHERE (team_id = ?1 OR (?1 = '' AND team_id IS NULL))
                  AND retry_count >= ?2
                  AND auto_rearm_count < ?3
                  AND last_error IS NOT NULL
                  AND COALESCE(last_outcome, '') NOT IN ('rejected', 'parked')
                "#,
            )?;
            stmt.query_map(
                params![team_id, max_retries, MAX_AUTOMATIC_NETWORK_REARMS],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?
        };

        let mut rearmed = 0;
        for (id, error) in candidates {
            if !is_transient_network_error(&error) {
                continue;
            }
            rearmed += tx.execute(
                r#"
                UPDATE sync_queue
                SET retry_count = 0, last_error = NULL, auto_rearm_count = auto_rearm_count + 1
                WHERE id = ?1
                  AND (team_id = ?2 OR (?2 = '' AND team_id IS NULL))
                  AND retry_count >= ?3
                  AND auto_rearm_count < ?4
                  AND last_error = ?5
                  AND COALESCE(last_outcome, '') NOT IN ('rejected', 'parked')
                "#,
                params![
                    id,
                    team_id,
                    max_retries,
                    MAX_AUTOMATIC_NETWORK_REARMS,
                    error
                ],
            )?;
        }
        tx.commit()?;
        Ok(rearmed)
    }

    /// Requeue terminal failures caused by a client version gate once this
    /// build meets the server's recorded minimum version. `last_error` is the
    /// latest failure even when an earlier cloud verdict remains in
    /// `last_outcome`. The diagnostic is cleared with the retry counter so a
    /// second push cannot repeat the reset.
    pub fn requeue_version_gated_failures(
        &self,
        current_version: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let Some(current) = parse_numeric_version(current_version) else {
            return Ok(0);
        };

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let candidates = {
            let mut stmt = tx.prepare(
                r#"
                SELECT id, last_error
                FROM sync_queue
                WHERE retry_count >= ?1
                  AND last_error LIKE '%Client version % is below minimum %'
                "#,
            )?;
            stmt.query_map(params![max_retries], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let mut requeued = 0;
        for (id, error) in candidates {
            let Some(minimum) = minimum_version_from_gate_error(&error) else {
                continue;
            };
            if current < minimum {
                continue;
            }
            requeued += tx.execute(
                "UPDATE sync_queue SET retry_count = 0, last_error = NULL, auto_rearm_count = 0 WHERE id = ?1 AND last_error = ?2",
                params![id, error],
            )?;
        }
        tx.commit()?;
        Ok(requeued)
    }

    /// Clear all items from the queue.
    pub fn clear(&self) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sync_queue", [])?;
        Ok(())
    }
}
