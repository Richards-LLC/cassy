//! Local quarantine ledger for rows whose home project cannot be established.
//!
//! # Why a ledger and not a status change (GH #701)
//!
//! The `cas-ed15` pull leak left hundreds of rows in each project database that
//! belong to *some* project but carry no attribution and no local-activity
//! evidence anywhere on the host. They surface in `task ready` as this
//! project's outstanding work. They cannot be deleted — the peer databases are
//! not evidence about them — and they must not be closed in the cloud, because
//! closing a row whose owner is unknown is a decision made on somebody else's
//! data.
//!
//! So the remediation is local and reversible: a marker in this ledger hides
//! the row from the board and stops it from being pushed. The row itself is
//! untouched, which is what makes the two hard requirements fall out for free:
//!
//! - **Idempotent across pulls.** The ledger is separate local state that the
//!   pull never writes. A re-pulled row can rewrite the task row's content as
//!   often as it likes; the marker still hides it, so the quarantine does not
//!   have to be re-applied and the counts stay flat.
//! - **Reversible.** Releasing deletes one marker row and the task returns
//!   exactly as it was.
//!
//! Nothing here is ever synced: the table is local, and quarantining also drops
//! any already-queued push for the row so the decision cannot leak outward.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use rusqlite::params;

use crate::cloud::sync_queue::SyncQueue;
use crate::error::CasError;

pub use crate::migration::migrations::QUARANTINED_ROW_STATEMENTS;

/// Entity type stored for quarantined task rows.
pub const QUARANTINE_TASK: &str = "task";

/// Conflict-journal strategy for a pulled task row that was parked because
/// its id already names a live local task this project owns (cas-7a63).
///
/// Short task ids collide across projects, so a pulled row that cannot prove
/// it is the same task must never replace the local one. Such a row is kept
/// only in the conflict journal. It is deliberately **not** written to the
/// quarantine ledger, because that ledger is keyed by bare id and would hide
/// the local task and drop its queued pushes.
pub const PULL_ID_COLLISION: &str = "pull_id_collision";

/// Whether two copies of one id in one project are different tasks
/// (cas-b885): created more than a second apart **and** titled differently.
///
/// Never test `created_at` alone. Of 8,638 tasks compared with Cloud, 8,629
/// matched to the nanosecond and 9 differed by 26 days or more. Three of the 9
/// were clashes. The other 6 shared their title: an earlier pull had replaced
/// the local content and kept the local `created_at`, so they are now one task
/// and must keep updating. A changed title alone is an ordinary edit.
pub fn is_task_id_clash(a: (&str, DateTime<Utc>), b: (&str, DateTime<Utc>)) -> bool {
    a.0 != b.0 && (a.1 - b.1).abs() > chrono::Duration::seconds(1)
}

/// One quarantined row, for reporting and for release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedRow {
    pub entity_type: String,
    pub entity_id: String,
    pub reason: String,
    pub quarantined_at: String,
}

impl SyncQueue {
    /// Quarantine one row. Idempotent: re-quarantining an already-marked row
    /// keeps the original reason and timestamp and reports `false`, so a
    /// repeated `doctor --fix-cloud-rows` run is a no-op rather than a
    /// re-stamp that would make the audit trail lie about when the decision
    /// was taken.
    ///
    /// Also drops any pending push for the row: the quarantine decision is
    /// local, and a queued upsert would carry the row outward regardless.
    pub fn quarantine_row(
        &self,
        entity_type: &str,
        entity_id: &str,
        reason: &str,
    ) -> Result<bool, CasError> {
        let conn = self.conn.lock().unwrap();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO quarantined_rows
                 (entity_type, entity_id, reason, quarantined_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                entity_type,
                entity_id,
                reason,
                Utc::now().to_rfc3339()
            ],
        )?;
        conn.execute(
            "DELETE FROM sync_queue WHERE entity_type = ?1 AND entity_id = ?2",
            params![entity_type, entity_id],
        )?;
        Ok(inserted > 0)
    }

    /// Release one row from quarantine. Reports whether a marker was removed,
    /// so a release run can honestly say "0 rows released" instead of implying
    /// it undid something.
    pub fn release_quarantined_row(
        &self,
        entity_type: &str,
        entity_id: &str,
    ) -> Result<bool, CasError> {
        let conn = self.conn.lock().unwrap();
        let removed = conn.execute(
            "DELETE FROM quarantined_rows WHERE entity_type = ?1 AND entity_id = ?2",
            params![entity_type, entity_id],
        )?;
        Ok(removed > 0)
    }

    /// Ids quarantined for one entity type. Read on every board query, so it
    /// returns a set rather than a Vec.
    ///
    /// The ledger is keyed by bare id and short task ids collide across
    /// projects. A decision applies to the row that existed when it was taken,
    /// so an entry older than a local task stamped with this project's
    /// identity is stale (cas-3d8b, GH #1000): honoring it hid that task's peer
    /// updates from every pull and deleted its queued pushes. Such entries stay
    /// in the ledger but are not reported as quarantined.
    ///
    /// Nor is a row this client once failed to decode, when the task was
    /// accepted into this project and is stored here: the acceptance settles
    /// whose it is, and hiding it kept it from every board and staffing plan.
    pub fn quarantined_ids(&self, entity_type: &str) -> Result<BTreeSet<String>, CasError> {
        type Row = (String, Option<String>, Option<String>, String, String);
        let rows: Vec<Row> = {
            let conn = self.conn.lock().unwrap();
            let is_task = entity_type == QUARANTINE_TASK;
            let plain = "SELECT entity_id, NULL, NULL, quarantined_at, reason
                         FROM quarantined_rows WHERE entity_type = ?1";
            // The tasks table lives beside the queue; without it nothing is owned.
            let owned = "SELECT q.entity_id, t.origin_project, t.created_at, q.quarantined_at, q.reason
                         FROM quarantined_rows q LEFT JOIN tasks t ON t.id = q.entity_id
                         WHERE q.entity_type = ?1";
            let mut stmt = match conn.prepare(if is_task { owned } else { plain }) {
                Ok(stmt) => stmt,
                Err(_) if is_task => conn.prepare(plain)?,
                Err(error) => return Err(error.into()),
            };
            stmt.query_map(params![entity_type], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
            })?
            .collect::<Result<_, _>>()?
        };
        let local = rows
            .iter()
            .any(|(_, origin, ..)| origin.is_some())
            .then(|| crate::cloud::resolve_canonical_id(&self.cas_dir))
            .flatten();
        let undecoded = |reason: &str| reason.starts_with("task deserialize error");
        let accepted: BTreeSet<String> = match &local {
            Some(local) if rows.iter().any(|(.., reason)| undecoded(reason)) => {
                cas_store::accepted_proposal_targets(&self.cas_dir)?
                    .into_iter()
                    .filter(|(_, target)| crate::cloud::project_ids_match(target, local))
                    .map(|(id, _)| id)
                    .collect()
            }
            _ => BTreeSet::new(),
        };
        let at = |raw: &str| chrono::DateTime::parse_from_rfc3339(raw).ok();
        Ok(rows
            .into_iter()
            .filter(|(id, origin, created, quarantined, reason)| {
                if created.is_some() && undecoded(reason) && accepted.contains(id) {
                    return false;
                }
                let newer = created
                    .as_deref()
                    .and_then(at)
                    .zip(at(quarantined))
                    .is_some_and(|(created, quarantined)| created > quarantined);
                !(newer
                    && matches!((origin, &local), (Some(origin), Some(local))
                        if origin != "unknown" && crate::cloud::project_ids_match(origin, local)))
            })
            .map(|(id, ..)| id)
            .collect())
    }

    /// Every quarantined row of one entity type, for `doctor` reporting.
    pub fn quarantined_rows(&self, entity_type: &str) -> Result<Vec<QuarantinedRow>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT entity_type, entity_id, reason, quarantined_at
             FROM quarantined_rows WHERE entity_type = ?1 ORDER BY entity_id",
        )?;
        let rows = stmt
            .query_map(params![entity_type], |row| {
                Ok(QuarantinedRow {
                    entity_type: row.get(0)?,
                    entity_id: row.get(1)?,
                    reason: row.get(2)?,
                    quarantined_at: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Drop every queued push for one quarantined row, reporting how many rows
    /// were removed.
    ///
    /// Separate from [`SyncQueue::quarantine_row`] because the two run at
    /// different times: quarantining clears what is queued *now*, and the pull
    /// re-asserts the same invariant afterwards against anything a write path
    /// enqueued in between.
    pub fn drop_queued_pushes_for(
        &self,
        entity_type: &str,
        entity_id: &str,
    ) -> Result<usize, CasError> {
        super::queue_ops::drop_queued_rows(&self.conn.lock().unwrap(), entity_type, entity_id)
    }

    /// How many rows of one entity type are quarantined.
    pub fn quarantined_count(&self, entity_type: &str) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM quarantined_rows WHERE entity_type = ?1",
            params![entity_type],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }
}
