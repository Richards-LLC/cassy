//! Pulled rows whose local write failed (cas-4b3a2). They are kept beside the
//! saved position and offered to the next pull, so the position can advance
//! without replaying the rows that did apply.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dependencies::dependency_overtaken;
use super::scope::{pull_wire_id, row_origin_project};
use crate::SyncQueue;
use crate::error::CasError;
use crate::store::TaskStore;
use crate::syncer::{CloudSyncer, SyncResult};

const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedPullRow {
    pub entity: String,
    pub row: Value,
    /// The row itself was written; only its proofs, provenance or revision
    /// were not. Writing it again could overwrite a later local edit.
    pub applied: bool,
    pub reason: String,
    pub attempts: u32,
}

/// Whether two wire rows are versions of one record. Events have no id that is
/// unique across machines, so only an identical event is the same one.
fn same_record(entity: &str, left: &Value, right: &Value) -> bool {
    left == right
        || (entity != "event"
            && pull_wire_id(left) != "<missing-id>"
            && pull_wire_id(left) == pull_wire_id(right)
            && row_origin_project(left) == row_origin_project(right))
}

impl SyncResult {
    pub(super) fn retry_row(&mut self, entity: &str, row: &Value, applied: bool, reason: String) {
        self.errors.push(reason.clone());
        if !self.failed_rows.iter().any(|failed| {
            failed.entity == entity && failed.applied == applied && failed.row == *row
        }) {
            self.failed_rows.push(FailedPullRow {
                entity: entity.to_string(),
                row: row.clone(),
                applied,
                reason,
                attempts: 0,
            });
        }
    }

    /// Settle a failed attempt to park a row: a lock ends the pass so it can
    /// be retried whole, and anything else is that row's failed attempt.
    pub(super) fn keep_unparked(
        &mut self,
        parked: Result<(), CasError>,
        row: &Value,
    ) -> Result<(), CasError> {
        match parked {
            Err(error) if error.is_busy() => return Err(error),
            Err(error) => self.retry_row("task", row, false, format!("Task parking error: {error}")),
            Ok(()) => {}
        }
        Ok(())
    }
}

pub(super) struct RetryRows {
    key: String,
    stored: bool,
    rows: Vec<FailedPullRow>,
    untouched: Vec<FailedPullRow>,
}

impl RetryRows {
    /// Add this kind's kept rows to the response, unless the response carries
    /// a version of the same record. Applied rows never go back in.
    pub(super) fn offer(&self, entity: &str, incoming: &mut Option<Vec<Value>>) {
        let kept = self.rows.iter().filter(|kept| kept.entity == entity && !kept.applied)
            .filter(|kept| !incoming.iter().flatten().any(|row| same_record(entity, row, &kept.row)))
            .map(|kept| kept.row.clone())
            .collect::<Vec<_>>();
        if !kept.is_empty() {
            incoming.get_or_insert_default().extend(kept);
        }
    }

    /// A response without the dependency field must stay absent: an empty list
    /// would read as "Cloud holds no edges". Its kept rows wait. Edges that
    /// local state has since overtaken are dropped.
    pub(super) fn offer_dependencies(
        &mut self,
        incoming: &mut Option<Vec<Value>>,
        task_store: &dyn TaskStore,
        queue: &SyncQueue,
    ) {
        let waits = incoming.is_none();
        let (edges, rows) = std::mem::take(&mut self.rows).into_iter()
            .partition::<Vec<_>, _>(|kept| kept.entity == "task_dependency");
        self.rows = rows;
        for kept in edges {
            match dependency_overtaken(&kept.row, task_store, queue) {
                Ok(true) => {}
                Ok(false) if !waits => self.rows.push(kept),
                _ => self.untouched.push(kept),
            }
        }
        self.offer("task_dependency", incoming);
    }

    pub(super) fn applied_tasks(&self) -> impl Iterator<Item = &Value> {
        self.rows.iter().filter(|kept| kept.applied && kept.entity == "task").map(|kept| &kept.row)
    }

    fn attempts(&self, failed: &FailedPullRow) -> u32 {
        1 + self.rows.iter()
            .find(|kept| {
                kept.entity == failed.entity && kept.applied == failed.applied && kept.row == failed.row
            })
            .map_or(0, |kept| kept.attempts)
    }

    /// Whether a row that failed in this pull will be tried again.
    pub(super) fn will_retry(&self, result: &SyncResult, entity: &str, id: &str) -> bool {
        result.failed_rows.iter().any(|failed| {
            failed.entity == entity && pull_wire_id(&failed.row) == id && self.attempts(failed) < MAX_ATTEMPTS
        })
    }
}

impl CloudSyncer {
    pub(super) fn load_retry_rows(&self, position_key: &str) -> Result<RetryRows, CasError> {
        let key = format!("pull_retry_{position_key}");
        let stored = self.queue.get_metadata(&key)?;
        let rows = stored.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        Ok(RetryRows { key, stored: stored.is_some(), rows, untouched: Vec::new() })
    }

    /// Save the rows to try again. Call before saving the position; an error
    /// here means the position must not advance. The pull lease makes this a
    /// plain replacement.
    pub(super) fn save_retry_rows(
        &self,
        retries: &RetryRows,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let mut keep = retries.untouched.clone();
        for mut failed in result.failed_rows.clone() {
            failed.attempts = retries.attempts(&failed);
            if failed.attempts >= MAX_ATTEMPTS {
                let id = pull_wire_id(&failed.row);
                let body = serde_json::json!({ "row": failed.row, "reason": failed.reason }).to_string();
                match self.queue.record_conflict(
                    &failed.entity, id, &body, "parked", "pull_retry_exhausted",
                    None, crate::wire_revision(&failed.row),
                ) {
                    Ok(()) => {
                        result.errors.push(format!(
                            "{} {id}: parked after {MAX_ATTEMPTS} failed attempts; inspect cas cloud conflicts --json",
                            failed.entity,
                        ));
                        continue;
                    }
                    Err(error) => result.errors.push(format!(
                        "{} {id}: could not be parked, kept for the next pull: {error}", failed.entity,
                    )),
                }
            }
            keep.push(failed);
        }
        if !keep.is_empty() {
            self.queue.set_metadata(&retries.key, &serde_json::to_string(&keep)?)
        } else if retries.stored {
            self.queue.delete_metadata(&retries.key)
        } else {
            Ok(())
        }
    }
}
