//! Pulled rows whose local write failed (cas-4b3a2). They are kept beside the
//! saved position and offered to the next pull, so the position can advance
//! without replaying the rows that did apply.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::scope::{pull_wire_id, row_origin_project};
use crate::error::CasError;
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
        if !self.failed_rows.iter().any(|f| f.entity == entity && same_record(entity, &f.row, row)) {
            self.failed_rows.push(FailedPullRow {
                entity: entity.to_string(),
                row: row.clone(),
                applied,
                reason,
                attempts: 0,
            });
        }
    }
}

pub(super) struct RetryRows {
    key: String,
    rows: Vec<FailedPullRow>,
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

    /// A response without the dependency field must stay absent: an empty list
    /// would read as "Cloud holds no edges". Its kept rows wait.
    pub(super) fn offer_dependencies(&mut self, incoming: &mut Option<Vec<Value>>) {
        if incoming.is_some() {
            self.offer("task_dependency", incoming);
        } else {
            self.rows.retain(|kept| kept.entity != "task_dependency");
        }
    }

    pub(super) fn already_applied(&self, task: &Value) -> bool {
        self.rows.iter().any(|kept| kept.applied && kept.entity == "task" && kept.row == *task)
    }
}

impl CloudSyncer {
    /// Load after reading the position: a concurrent pull saves its rows first,
    /// so a position that passed a failed row always comes with that row.
    pub(super) fn load_retry_rows(&self, position_key: &str) -> Result<RetryRows, CasError> {
        let key = format!("pull_retry_{position_key}");
        let rows = match self.queue.get_metadata(&key)? {
            Some(json) => serde_json::from_str(&json)?,
            None => Vec::new(),
        };
        Ok(RetryRows { key, rows })
    }

    /// Save the rows to try again. Call before saving the position; an error
    /// here means the position must not advance. Another pull may have changed
    /// the list since this one loaded it, so only the rows loaded here are
    /// replaced.
    pub(super) fn save_retry_rows(
        &self,
        retries: RetryRows,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let loaded = |row: &FailedPullRow| {
            retries.rows.iter().find(|kept| kept.entity == row.entity && kept.row == row.row)
        };
        let mut keep = Vec::new();
        for mut failed in std::mem::take(&mut result.failed_rows) {
            failed.attempts = 1 + loaded(&failed).map_or(0, |kept| kept.attempts);
            if failed.attempts < MAX_ATTEMPTS {
                keep.push(failed);
                continue;
            }
            let id = pull_wire_id(&failed.row);
            let body = serde_json::json!({ "row": failed.row, "reason": failed.reason }).to_string();
            self.queue.record_conflict(
                &failed.entity, id, &body, "parked", "pull_retry_exhausted",
                None, crate::wire_revision(&failed.row),
            )?;
            result.errors.push(format!(
                "{} {id}: parked after {MAX_ATTEMPTS} failed attempts; inspect cas cloud conflicts --json",
                failed.entity,
            ));
        }
        if keep.is_empty() && retries.rows.is_empty() {
            return Ok(());
        }
        self.queue.update_metadata(&retries.key, |current| {
            let mut rows: Vec<FailedPullRow> = match current {
                Some(json) => serde_json::from_str(&json)?,
                None => Vec::new(),
            };
            rows.retain(|row| loaded(row).is_none());
            for failed in &keep {
                let newer_kept = |row: &FailedPullRow| {
                    row.entity == failed.entity
                        && (row.row == failed.row
                            || loaded(failed).is_some() && same_record(&row.entity, &row.row, &failed.row))
                };
                if !rows.iter().any(newer_kept) {
                    rows.push(failed.clone());
                }
            }
            Ok(if rows.is_empty() { None } else { Some(serde_json::to_string(&rows)?) })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudConfig, CloudSyncerConfig, SyncQueue};
    use std::sync::Arc;

    #[test]
    fn an_overlapping_pull_keeps_the_other_pulls_failed_row() {
        let temp = tempfile::tempdir().unwrap();
        let pull = || {
            let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
            queue.init().unwrap();
            CloudSyncer::new_without_hooks(queue, CloudConfig::default(), CloudSyncerConfig::default())
        };
        let fail = |syncer: &CloudSyncer, id: &str| {
            let mut result = SyncResult::default();
            result.retry_row("task", &serde_json::json!({ "id": id }), false, "fault".into());
            let loaded = syncer.load_retry_rows("position").unwrap();
            syncer.save_retry_rows(loaded, &mut result).unwrap();
        };
        let (daemon, manual) = (pull(), pull());
        fail(&daemon, "cas-settled");

        let loaded = daemon.load_retry_rows("position").unwrap();
        fail(&manual, "cas-other");
        daemon.save_retry_rows(loaded, &mut SyncResult::default()).unwrap();

        let kept = manual.load_retry_rows("position").unwrap().rows;
        assert_eq!(kept.iter().map(|kept| pull_wire_id(&kept.row)).collect::<Vec<_>>(), ["cas-other"]);
    }
}
