//! Pulled rows whose own store write failed (cas-4b3a2). They are kept beside
//! the saved position and offered to the next pull, so the position can
//! advance without replaying the rows that did apply.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::scope::{pull_wire_id, row_origin_project};
use crate::error::CasError;
use crate::syncer::{CloudSyncer, SyncResult};

const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KeptRow {
    entity: String,
    row: Value,
    reason: String,
    attempts: u32,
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

pub(super) struct RetryRows {
    key: String,
    stored: bool,
    /// Kept by an earlier pull.
    rows: Vec<KeptRow>,
    /// Failed in this pull.
    failed: Vec<KeptRow>,
}

impl RetryRows {
    /// Add this kind's kept rows to the response, unless the response carries
    /// a version of the same record.
    pub(super) fn offer(&self, entity: &str, incoming: &mut Option<Vec<Value>>) {
        let kept = self.rows.iter().filter(|kept| kept.entity == entity)
            .filter(|kept| !incoming.iter().flatten().any(|row| same_record(entity, row, &kept.row)))
            .map(|kept| kept.row.clone())
            .collect::<Vec<_>>();
        if !kept.is_empty() {
            incoming.get_or_insert_default().extend(kept);
        }
    }

    /// Keep a row whose own store write failed. Any other error may follow a
    /// write that landed, and replaying that row could undo a later local edit.
    pub(super) fn keep_unwritten(&mut self, entity: &str, row: &Value, error: &CasError) {
        if !matches!(error, CasError::RowWrite(_)) {
            return;
        }
        let attempts = 1 + self.rows.iter()
            .find(|kept| kept.entity == entity && kept.row == *row)
            .map_or(0, |kept| kept.attempts);
        self.failed.push(KeptRow {
            entity: entity.to_string(),
            row: row.clone(),
            reason: error.to_string(),
            attempts,
        });
    }
}

impl CloudSyncer {
    pub(super) fn load_retry_rows(&self, position_key: &str) -> Result<RetryRows, CasError> {
        let key = format!("pull_retry_{position_key}");
        let stored = self.queue.get_metadata(&key)?;
        let rows = stored.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        Ok(RetryRows { key, stored: stored.is_some(), rows, failed: Vec::new() })
    }

    /// Save the rows to try again, parking those out of attempts. Call before
    /// saving the position. A failure here is reported and the position still
    /// advances: holding it would replay every row that did apply.
    pub(super) fn save_retry_rows(&self, retries: &RetryRows, result: &mut SyncResult) {
        let mut keep = Vec::new();
        for failed in &retries.failed {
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
        let saved = if !keep.is_empty() {
            serde_json::to_string(&keep).map_err(CasError::from)
                .and_then(|rows| self.queue.set_metadata(&retries.key, &rows))
        } else if retries.stored {
            self.queue.delete_metadata(&retries.key)
        } else {
            Ok(())
        };
        if let Err(error) = saved {
            result.errors.push(format!("Could not save the pulled rows to try again: {error}"));
        }
    }
}
