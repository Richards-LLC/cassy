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

use std::collections::HashMap;

use chrono::Utc;
use cas_store::{CommitStep, StoreError};
use rusqlite::{Connection, OptionalExtension, params};

use crate::cloud::sync_queue::{EntityType, SyncQueue};
use crate::cloud::sync_queue::unauthored::PULLED_WITHOUT_ORIGIN;
use crate::error::CasError;

pub use crate::migration::migrations::SYNC_REVISION_STATEMENTS;

/// How a pulled Cloud revision relates to the base stored here, for
/// [`SyncQueue::reconcile_pulled_revision`]. The store keeps one base for both
/// scopes, so it can be above the pulled scope's own revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PulledBase {
    /// Only a revision that is not lower counts; a lower one is an old replay.
    Newer,
    /// The pulled scope refused an upload on the stored base, so its revision
    /// replaces the base, also when lower. The local copy stays.
    Refused,
    /// Cloud's copy was saved here: its revision is the base, also when lower,
    /// and no scope may upload the text it replaced.
    Replaced,
}

/// The task rows a narrow push drains instead of the whole queue.
#[derive(Clone, Copy)]
pub enum TaskRows<'a> {
    /// Rows rebuilt on a pulled base (`push_reconciled_tasks`), and in a team
    /// the dependencies that waited for them.
    Reconciled,
    /// One task's pending upserts (`publish_task`).
    One(&'a str),
}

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
    /// Rejected writes of one entity type in this pull's scope, including
    /// exhausted rows. The bool requests one full inventory: for a fresh
    /// rejection (of a task, only when it is parked or closed here; an active
    /// one first gets the ordinary incremental pull), for a manual retry, and
    /// for a held task that no full inventory answered in its local status.
    /// That status comes from the task row: the queued payload can be older.
    pub fn revision_conflicts(
        &self,
        entity_type: EntityType,
        team_id: Option<&str>,
        project_id: &str,
        max_retries: i32,
    ) -> Result<Vec<(String, bool)>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity_id, project_id, payload,
                    CASE WHEN COALESCE(last_outcome, '') != 'reconciliation_required'
                        THEN entity_type!='task' OR NOT EXISTS(SELECT 1 FROM tasks WHERE tasks.id=entity_id
                            AND tasks.status NOT IN ('awaiting_merge', 'closed', 'cancelled'))
                        ELSE retry_count < ?2
                            OR (entity_type='task' AND EXISTS(SELECT 1 FROM tasks WHERE tasks.id=entity_id
                                AND COALESCE(last_error, '') NOT LIKE '%; local status ' || tasks.status)) END
             FROM sync_queue WHERE entity_type=?3 AND operation='upsert'
               AND team_id=?1 AND last_reason='revision_conflict'",
        )?;
        let rows = stmt.query_map(params![team_id.unwrap_or(""), max_retries, entity_type.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?, row.get::<_, bool>(3)?))
        })?;
        let mut conflicts = Vec::new();
        for row in rows {
            let (id, route, payload, replay) = row?;
            let body = payload.as_deref().and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            let origin = route.as_deref().or_else(|| body.as_ref()?.get("origin_project")?.as_str());
            if origin.is_none_or(|origin| crate::cloud::project_ids_match(origin, project_id)) {
                conflicts.push((id, replay));
            }
        }
        Ok(conflicts)
    }

    /// Local status of each task whose upload the pulled scope refused, by ID.
    /// Read when a full inventory is requested, so that a status set while the
    /// answer is on its way is not taken for an answered one.
    pub fn refused_task_statuses(&self, team: Option<&str>) -> Result<HashMap<String, String>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut rows = conn.prepare(
            "SELECT tasks.id, tasks.status FROM sync_queue AS queued JOIN tasks ON tasks.id=queued.entity_id
             WHERE entity_type='task' AND operation='upsert' AND queued.team_id=?1 AND last_reason='revision_conflict'",
        )?;
        let statuses = rows.query_map(params![team.unwrap_or("")], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(statuses)
    }

    /// Whether the pulled scope (`team`, or personal) refused this task's upload.
    pub fn task_has_revision_conflict(&self, id: &str, team: Option<&str>) -> Result<bool, CasError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE entity_type='task'
             AND entity_id=?1 AND operation='upsert' AND team_id=?2 AND last_reason='revision_conflict')",
            params![id, team.unwrap_or("")], |row| row.get(0),
        )?)
    }

    /// Only a rebuilt payload, authorized by a pull, earns the bounded
    /// post-pull drain. Ordinary syncs retain their single push/pull shape.
    pub fn reconciled_tasks(&self, team_id: Option<&str>, max_retries: i32) -> Result<Vec<super::QueuedSync>, CasError> {
        self.task_rows(TaskRows::Reconciled, team_id, max_retries)
    }

    /// Pending task upserts selected by `rows`, in the team's queue when
    /// `team_id` is set, else the personal one.
    pub fn task_rows(&self, rows: TaskRows<'_>, team_id: Option<&str>, max_retries: i32) -> Result<Vec<super::QueuedSync>, CasError> {
        let pending = match team_id {
            Some(team) => self.pending_for_team(team, usize::MAX, max_retries)?,
            None => self.pending_for_entity_type(Some(EntityType::Task), usize::MAX, max_retries)?,
        };
        let (tasks, others): (Vec<_>, Vec<_>) = pending.into_iter()
            .filter(|item| item.operation == super::SyncOperation::Upsert)
            .partition(|item| item.entity_type == EntityType::Task);
        let mut selected: Vec<_> = tasks.into_iter().filter(|item| match rows {
            TaskRows::Reconciled => item.last_outcome.as_deref() == Some("reconciled"),
            TaskRows::One(id) => item.entity_id == id,
        }).collect();
        if matches!(rows, TaskRows::Reconciled) {
            let edges: Vec<_> = others.into_iter().filter(|item| {
                let edge = item.payload.as_deref()
                    .filter(|_| item.entity_type == EntityType::TaskDependency)
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
                edge.is_some_and(|edge| ["from_id", "to_id"].iter()
                    .any(|end| selected.iter().any(|task| edge[*end] == task.entity_id.as_str())))
            }).collect();
            selected.extend(edges);
        }
        Ok(selected)
    }

    /// Rebuild the pulled scope's queued upserts (`team`'s, or the personal
    /// ones) and advance their base in one write transaction. That includes
    /// uploads that were given up: a later retry must not send text that a pull
    /// replaced. For the same reason [`PulledBase::Replaced`] refreshes the
    /// text queued in the other scope too, and nothing else of it: this pull
    /// says nothing about that scope's refusals. Without a `revision` only the
    /// text changes. A refused task upload leaves with this pull when its rebuilt
    /// text is parked or closed, or when the caller settled a refused park
    /// (`replay_park`); the replaced text has no say. The reader must only read the local store: the SQLite
    /// write lock keeps a concurrent mutation from enqueueing between that read
    /// and this update.
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_pulled_revision(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team: Option<&str>,
        revision: Option<i64>,
        max_retries: i32,
        base: PulledBase,
        replay_park: bool,
        mut read_payload: impl FnMut(Option<&str>) -> Result<String, CasError>,
    ) -> Result<(), CasError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous: Option<i64> = tx.query_row(
            "SELECT revision FROM sync_revisions WHERE entity_type=?1 AND entity_id=?2",
            params![entity_type.as_str(), entity_id], |row| row.get(0),
        ).optional()?;
        // An older replay cannot authorize a payload built on a newer base.
        if base == PulledBase::Newer
            && previous.zip(revision).is_some_and(|(previous, revision)| previous > revision)
        {
            return Ok(());
        }
        let pending = {
            let mut rows = tx.prepare(
                "SELECT id, payload, team_id=?4 FROM sync_queue WHERE entity_type=?1 AND entity_id=?2
                 AND operation='upsert' AND (team_id=?4 OR ?5)
                   AND (retry_count<?3 OR last_reason='revision_conflict' OR payload IS NOT NULL)",
            )?;
            let captured = rows.query_map(
                params![entity_type.as_str(), entity_id, max_retries, team.unwrap_or(""),
                    base == PulledBase::Replaced],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, bool>(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            captured
        };
        for (id, previous_payload, pulled_scope) in pending {
            let payload = read_payload(previous_payload.as_deref())?;
            if revision.is_none() || !pulled_scope {
                tx.execute("UPDATE sync_queue SET payload=?2 WHERE id=?1", params![id, payload])?;
                continue;
            }
            tx.execute(
                "UPDATE sync_queue SET payload=?2,
                    retry_count=CASE WHEN last_reason='revision_conflict' THEN 0 ELSE retry_count END,
                    last_error=CASE WHEN last_reason='revision_conflict' THEN NULL ELSE last_error END,
                    last_outcome=CASE
                        WHEN last_reason='revision_conflict' AND entity_type='task'
                            AND (?3 OR json_extract(?2, '$.status') IN ('awaiting_merge', 'closed', 'cancelled'))
                            THEN 'reconciled'
                        WHEN last_reason='revision_conflict' THEN NULL ELSE last_outcome END,
                    last_reason=CASE WHEN last_reason='revision_conflict' THEN NULL ELSE last_reason END
                 WHERE id=?1",
                params![id, payload, replay_park],
            )?;
        }
        if let Some(revision) = revision {
            tx.execute(
                "INSERT INTO sync_revisions (entity_type,entity_id,revision,updated_at)
                 VALUES (?1,?2,?3,?4) ON CONFLICT(entity_type,entity_id)
                 DO UPDATE SET revision=excluded.revision, updated_at=excluded.updated_at",
                params![entity_type.as_str(), entity_id, revision, Utc::now().to_rfc3339()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Hold the pulled scope's refused uploads of one row until an operator or
    /// a later pull settles them. The other scope's stay as they are. 
    /// `asked_in` is a task's status when this pull asked for a full inventory
    /// ([`Self::refused_task_statuses`]). The error then ends with it, and
    /// [`Self::revision_conflicts`] waits for another status. `None`, as in an
    /// incremental pull, keeps what an earlier inventory recorded.
    pub fn park_revision_conflicts(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        team: Option<&str>,
        max_retries: i32,
        asked_in: Option<&str>,
    ) -> Result<usize, CasError> {
        // A pass that will be repeated parks nothing: a parked row is not asked for again.
        if cas_store::wait_budget::gave_up_busy() {
            return Ok(0);
        }
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute(
            "UPDATE sync_queue SET retry_count=?3, last_outcome='reconciliation_required',
                last_error=CASE WHEN ?5 IS NULL AND last_outcome='reconciliation_required'
                    AND last_error LIKE '%; local status %' THEN last_error
                    ELSE 'revision_reconciliation_required: inspect cas cloud conflicts --json and cas cloud queue --verbose; resolve the lifecycle or missing Cloud row before retrying'
                    || COALESCE('; local status ' || ?5, '') END
             WHERE entity_type=?1 AND entity_id=?2 AND team_id=?4 AND last_reason='revision_conflict'",
            params![entity_type.as_str(), entity_id, max_retries, team.unwrap_or(""), asked_in],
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
        Self::record_revision_on(&self.conn.lock().unwrap(), entity_type, entity_id, revision, false)
    }

    /// `replace` is for the revision of a Cloud copy that replaced the local
    /// one: it is the base then, also when the ledger held a higher one.
    fn record_revision_on(
        conn: &Connection,
        entity_type: EntityType,
        entity_id: &str,
        revision: i64,
        replace: bool,
    ) -> Result<(), CasError> {
        conn.execute(
            r#"
            INSERT INTO sync_revisions (entity_type, entity_id, revision, updated_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                revision = IIF(?5, excluded.revision, MAX(sync_revisions.revision, excluded.revision)),
                updated_at = excluded.updated_at
            "#,
            params![
                entity_type.as_str(),
                entity_id,
                revision,
                Utc::now().to_rfc3339(),
                replace
            ],
        )?;
        Ok(())
    }

    /// Settle a row that a pull just replaced: Cloud's `revision` becomes its
    /// base, and its queued uploads go if they were queued before the row was
    /// `read`. They hold text that lost, and nothing of this machine is unsent
    /// any more. An edit made meanwhile stays queued.
    pub fn settle_replaced_row(
        &self,
        entity_type: EntityType,
        entity_id: &str,
        revision: Option<i64>,
        read: chrono::DateTime<Utc>,
    ) -> Result<(), CasError> {
        Self::settle_replaced_row_on(&self.conn.lock().unwrap(), entity_type, entity_id, revision, read)
    }

    fn settle_replaced_row_on(
        conn: &Connection,
        entity_type: EntityType,
        entity_id: &str,
        revision: Option<i64>,
        read: chrono::DateTime<Utc>,
    ) -> Result<(), CasError> {
        conn.execute(
            "DELETE FROM sync_queue WHERE entity_type=?1 AND entity_id=?2
               AND operation='upsert' AND created_at<=?3",
            params![entity_type.as_str(), entity_id, read.to_rfc3339()],
        )?;
        match revision {
            Some(revision) => Self::record_revision_on(conn, entity_type, entity_id, revision, true),
            None => Ok(()),
        }
    }

    /// What saving a pulled entry, rule or skill also settles, in the same
    /// transaction (cas-0b93): its Cloud `revision`, and the marker of a row not
    /// authored here, which `ours` clears or sets; `None` leaves it. The
    /// uploads it replaced go too; see [`Self::settle_replaced_row`]. Settled
    /// after the save, a failure lost it: a repeated pull skips a saved row.
    pub fn pulled_row_step(
        entity_type: EntityType,
        revision: Option<i64>,
        ours: Option<bool>,
        read: chrono::DateTime<Utc>,
    ) -> CommitStep {
        std::sync::Arc::new(move |tx, id| {
            let settle = || {
                Self::settle_replaced_row_on(tx, entity_type, id, revision, read)?;
                match ours {
                    Some(true) => Self::forget_unauthored_pull_on(tx, entity_type.as_str(), id)?,
                    Some(false) => Self::record_unauthored_pull_on(
                        tx, entity_type.as_str(), id, PULLED_WITHOUT_ORIGIN,
                    )?,
                    None => false,
                };
                Ok(())
            };
            settle().map_err(|error: CasError| match error {
                CasError::Database(error) => StoreError::Database(error),
                error => StoreError::Other(error.to_string()),
            })
        })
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
