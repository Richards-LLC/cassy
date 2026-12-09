//! Per-row server revisions, the authority for sync conflict resolution.
//!
//! The cloud maintains a monotonic `revision` per row and increments it on
//! every accepted write. Comparing revisions answers "which side is newer"
//! without trusting any machine's clock, so a laptop an hour behind can no
//! longer silently win or lose a conflict.
//!
//! This is a ledger rather than a column on each entity table: revisions apply
//! to fourteen entity types across five stores, and the server strips the field
//! from the stored body precisely because it is transport metadata, not part of
//! the entity. Keeping it beside the sync queue also keeps it next to the push
//! machinery that has to send it back as the base revision.

use chrono::Utc;
use rusqlite::{OptionalExtension, params};

use crate::cloud::sync_queue::{EntityType, SyncQueue};
use crate::error::CasError;

/// The task rows a narrow push drains instead of the whole queue.
#[derive(Clone, Copy)]
pub(crate) enum TaskRows<'a> {
    /// Rows rebuilt on a pulled base (`push_reconciled_tasks`).
    Reconciled,
    /// One task's pending upserts (`publish_task`).
    One(&'a str),
}

/// DDL for the revision ledger. Shared by the queue schema (fresh databases)
/// and migration 250 (existing ones).
pub const SYNC_REVISION_STATEMENTS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS sync_revisions (
        entity_type TEXT NOT NULL,
        entity_id TEXT NOT NULL,
        revision INTEGER NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (entity_type, entity_id)
    )",
];

/// Read a revision off the wire.
///
/// The cloud sends `revision` as a DECIMAL STRING (`"10"`), and also accepts a
/// JSON number. Parsing is mandatory rather than cosmetic: a lexicographic
/// comparison ranks `"9"` above `"10"`, which would invert the winner of every
/// conflict from a row's tenth edit onward.
///
/// Anything else — a float, a negative value, a non-numeric string, `null` —
/// yields `None`, which callers treat as "this row has no revision" and fall
/// back to the timestamp path. Guessing a number here would be worse than
/// having none: the server drops a row whose revision it cannot parse.
pub fn parse_wire_revision(value: Option<&serde_json::Value>) -> Option<i64> {
    match value? {
        serde_json::Value::String(raw) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| trimmed.parse::<i64>().ok())
                .flatten()
        }
        serde_json::Value::Number(number) => number.as_i64().filter(|value| *value >= 0),
        _ => None,
    }
}

/// Pull the `revision` field out of a raw pulled row.
pub fn wire_revision(raw: &serde_json::Value) -> Option<i64> {
    parse_wire_revision(raw.get("revision"))
}

impl SyncQueue {
    /// Rejected task writes in this pull's scope, including exhausted rows.
    /// The bool requests one full inventory for a rejected park or manual retry;
    /// other task writes retain their ordinary incremental-pull contract.
    pub(crate) fn task_revision_conflicts(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        max_retries: i32,
    ) -> Result<Vec<(String, bool)>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity_id, project_id, payload,
                    COALESCE(last_outcome, '') != 'reconciliation_required' OR retry_count < ?2
             FROM sync_queue WHERE entity_type='task' AND operation='upsert'
               AND team_id=?1 AND last_reason='revision_conflict'",
        )?;
        let rows = stmt.query_map(params![team_id.unwrap_or(""), max_retries], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?, row.get::<_, bool>(3)?))
        })?;
        let mut conflicts = Vec::new();
        for row in rows {
            let (id, route, payload, replay) = row?;
            let body = payload.as_deref().and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            let origin = route.as_deref().or_else(|| body.as_ref()?.get("origin_project")?.as_str());
            if origin.is_none_or(|origin| crate::cloud::project_ids_match(origin, project_id)) {
                let parked = body.as_ref().is_some_and(|body|
                    body.get("status").and_then(serde_json::Value::as_str) == Some("awaiting_merge"));
                conflicts.push((id, replay && parked));
            }
        }
        Ok(conflicts)
    }

    pub(crate) fn task_has_revision_conflict(&self, id: &str) -> Result<bool, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE entity_type='task'
             AND entity_id=?1 AND operation='upsert' AND last_reason='revision_conflict')",
            [id], |row| row.get(0),
        )?)
    }

    /// Only a rebuilt payload, authorized by a pull, earns the bounded
    /// post-pull drain. Ordinary syncs retain their single push/pull shape.
    pub(crate) fn reconciled_tasks(&self, team_id: Option<&str>, max_retries: i32) -> Result<Vec<super::QueuedSync>, CasError> {
        self.task_rows(TaskRows::Reconciled, team_id, max_retries)
    }

    /// Pending task upserts selected by `rows`, in the team's queue when
    /// `team_id` is set, else the personal one.
    pub(crate) fn task_rows(&self, rows: TaskRows<'_>, team_id: Option<&str>, max_retries: i32) -> Result<Vec<super::QueuedSync>, CasError> {
        let pending = match team_id {
            Some(team) => self.pending_for_team(team, usize::MAX, max_retries)?,
            None => self.pending_for_entity_type(Some(EntityType::Task), usize::MAX, max_retries)?,
        };
        Ok(pending.into_iter().filter(|item| item.entity_type == EntityType::Task
            && item.operation == super::SyncOperation::Upsert
            && match rows {
                TaskRows::Reconciled => item.last_outcome.as_deref() == Some("reconciled"),
                TaskRows::One(id) => item.entity_id == id,
            }).collect())
    }

    /// Rebuild pending upserts and advance their base in one write transaction.
    /// The reader must only read the local store: the SQLite write lock keeps
    /// a concurrent mutation from enqueueing between that read and this update.
    pub(crate) fn reconcile_pulled_revision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        revision: i64,
        max_retries: i32,
        mut read_payload: impl FnMut(Option<&str>) -> Result<String, CasError>,
    ) -> Result<(), CasError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous: Option<i64> = tx.query_row(
            "SELECT revision FROM sync_revisions WHERE entity_type=?1 AND entity_id=?2",
            params![entity_type.as_str(), entity_id], |row| row.get(0),
        ).optional()?;
        // An older replay cannot authorize a payload built on a newer base.
        if previous.is_some_and(|previous| previous > revision) {
            return Ok(());
        }
        let pending = {
            let mut rows = tx.prepare(
                "SELECT id,payload FROM sync_queue WHERE entity_type=?1 AND entity_id=?2
                 AND operation='upsert' AND (retry_count<?3 OR last_reason='revision_conflict')",
            )?;
            let captured = rows.query_map(params![entity_type.as_str(), entity_id, max_retries],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            captured
        };
        for (id, previous_payload) in pending {
            let payload = read_payload(previous_payload.as_deref())?;
            tx.execute(
                "UPDATE sync_queue SET payload=?2,
                    retry_count=CASE WHEN last_reason='revision_conflict' THEN 0 ELSE retry_count END,
                    last_error=CASE WHEN last_reason='revision_conflict' THEN NULL ELSE last_error END,
                    last_outcome=CASE
                        WHEN last_reason='revision_conflict' AND entity_type='task'
                            AND json_extract(payload, '$.status')='awaiting_merge' THEN 'reconciled'
                        WHEN last_reason='revision_conflict' THEN NULL ELSE last_outcome END,
                    last_reason=CASE WHEN last_reason='revision_conflict' THEN NULL ELSE last_reason END
                 WHERE id=?1",
                params![id, payload],
            )?;
        }
        tx.execute(
            "INSERT INTO sync_revisions (entity_type,entity_id,revision,updated_at)
             VALUES (?1,?2,?3,?4) ON CONFLICT(entity_type,entity_id)
             DO UPDATE SET revision=excluded.revision, updated_at=excluded.updated_at",
            params![entity_type.as_str(), entity_id, revision, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn park_revision_conflicts(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        max_retries: i32,
    ) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute(
            "UPDATE sync_queue SET retry_count=?3, last_outcome='reconciliation_required',
                last_error='revision_reconciliation_required: inspect cas cloud conflicts --json and cas cloud queue --verbose; resolve the lifecycle or missing Cloud row before retrying'
             WHERE entity_type=?1 AND entity_id=?2 AND last_reason='revision_conflict'",
            params![entity_type.as_str(), entity_id, max_retries],
        )?)
    }

    /// Record the server revision observed for one row.
    ///
    /// Monotonic by construction: a replayed older envelope must not roll the
    /// ledger backwards, because the base revision we later send is what
    /// decides whether our push is accepted at all.
    pub fn record_revision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        revision: i64,
    ) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO sync_revisions (entity_type, entity_id, revision, updated_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                revision = MAX(sync_revisions.revision, excluded.revision),
                updated_at = excluded.updated_at
            "#,
            params![
                entity_type.as_str(),
                entity_id,
                revision,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// The last server revision this client observed for a row, if any.
    pub fn revision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
    ) -> Result<Option<i64>, CasError> {
        let conn = self.conn.lock().unwrap();
        let revision: Option<i64> = conn
            .query_row(
                "SELECT revision FROM sync_revisions WHERE entity_type = ?1 AND entity_id = ?2",
                params![entity_type.as_str(), entity_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(revision)
    }

    /// When this client last saw Cassy Cloud hold the row (an accepted push
    /// or a pull), if ever.
    pub fn revision_observed_at(
        &self,
        entity_type: EntityType,
        entity_id: &str,
    ) -> Result<Option<chrono::DateTime<Utc>>, CasError> {
        let conn = self.conn.lock().unwrap();
        let observed: Option<String> = conn
            .query_row(
                "SELECT updated_at FROM sync_revisions WHERE entity_type = ?1 AND entity_id = ?2",
                params![entity_type.as_str(), entity_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(observed
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
            .map(|at| at.with_timezone(&Utc)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_revisions_parse_as_numbers_not_strings() {
        // The regression this guards: "9" sorts above "10" lexicographically,
        // so a string compare would hand every conflict to the older row once
        // a row has been edited ten times.
        assert_eq!(parse_wire_revision(Some(&serde_json::json!("10"))), Some(10));
        assert_eq!(parse_wire_revision(Some(&serde_json::json!("9"))), Some(9));
        assert!(
            parse_wire_revision(Some(&serde_json::json!("10")))
                > parse_wire_revision(Some(&serde_json::json!("9")))
        );
        assert_eq!(parse_wire_revision(Some(&serde_json::json!(7))), Some(7));
        assert_eq!(parse_wire_revision(Some(&serde_json::json!("0"))), Some(0));
    }

    #[test]
    fn unparseable_revisions_are_absent_rather_than_guessed() {
        for value in [
            serde_json::json!(null),
            serde_json::json!(""),
            serde_json::json!("  "),
            serde_json::json!("-1"),
            serde_json::json!(-1),
            serde_json::json!("1.5"),
            serde_json::json!(1.5),
            serde_json::json!("abc"),
            serde_json::json!("12a"),
            serde_json::json!(true),
            serde_json::json!({"revision": "1"}),
        ] {
            assert_eq!(
                parse_wire_revision(Some(&value)),
                None,
                "must not invent a revision for {value}"
            );
        }
        assert_eq!(parse_wire_revision(None), None);
        assert_eq!(wire_revision(&serde_json::json!({"id": "cas-a"})), None);
        assert_eq!(
            wire_revision(&serde_json::json!({"id": "cas-a", "revision": "4"})),
            Some(4)
        );
    }
}
