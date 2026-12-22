//! Pulled rows whose own store write failed (cas-4b3a2). Their ids are kept
//! beside the saved position, and the next pull asks Cloud for the current
//! version of each, so the position can advance without losing them. No body is
//! kept: an old copy could overwrite something newer.

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::scope::pull_wire_id;
use crate::error::CasError;
use crate::syncer::{CloudSyncer, SyncResult, UpsertResult};

const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FailedRow {
    collection: String,
    id: String,
    attempts: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedRows {
    /// The oldest position a pull that failed one of these rows started from.
    /// Cloud's version of every row changed after it; `None` reads them all.
    since: Option<String>,
    rows: Vec<FailedRow>,
}

pub(super) struct RetryRows {
    key: String,
    /// The position this pull starts from.
    since: Option<String>,
    earlier: Option<SavedRows>,
    /// Failed in this pull, with the error.
    failed: Vec<(FailedRow, String)>,
    /// Failed earlier and could not be read from Cloud now.
    unread: Vec<FailedRow>,
}

impl RetryRows {
    /// Record how a row's write went: a failed write lists the row, and a later
    /// version of it that is settled in the same response takes it off again.
    pub(super) fn note(
        &mut self,
        collection: &str,
        id: Option<&str>,
        outcome: Result<UpsertResult, CasError>,
    ) -> Result<UpsertResult, CasError> {
        let Some(id) = id else { return outcome };
        let same = |row: &FailedRow| row.collection == collection && row.id == id;
        match &outcome {
            Ok(_) => self.failed.retain(|(row, _)| !same(row)),
            Err(error @ CasError::RowWrite(_)) if !self.failed.iter().any(|(row, _)| same(row)) => {
                let attempts = 1 + self.earlier.iter().flat_map(|saved| &saved.rows)
                    .find(|row| same(row)).map_or(0, |row| row.attempts);
                let row = FailedRow { collection: collection.into(), id: id.into(), attempts };
                self.failed.push((row, error.to_string()));
            }
            Err(_) => {}
        }
        outcome
    }
}

impl CloudSyncer {
    /// An unreadable list is reported and dropped; it must never stop a pull.
    pub(super) fn load_retry_rows(
        &self,
        position_key: &str,
        since: Option<&str>,
        result: &mut SyncResult,
    ) -> RetryRows {
        let key = format!("pull_retry_{position_key}");
        let earlier = self.queue.get_metadata(&key).and_then(|saved| {
            Ok(saved.map(|saved| serde_json::from_str(&saved)).transpose()?)
        }).unwrap_or_else(|error| {
            result.errors.push(format!("Could not read the list of pulled rows to try again: {error}"));
            Some(SavedRows::default())
        });
        RetryRows { key, since: since.map(str::to_owned), earlier, failed: Vec::new(), unread: Vec::new() }
    }

    /// Add Cloud's current version of the rows that failed earlier, unless the
    /// response already has one. A row Cloud no longer returns is dropped. A
    /// full response is complete by itself.
    pub(super) fn read_retry_rows(
        &self,
        retries: &mut RetryRows,
        team_id: Option<&str>,
        project_id: &str,
        response: [(&str, &mut Option<Vec<Value>>); 4],
        result: &mut SyncResult,
    ) {
        let Some(saved) = retries.earlier.as_ref().filter(|_| retries.since.is_some()) else { return };
        for (collection, rows) in response {
            let missing = saved.rows.iter()
                .filter(|failed| failed.collection == collection)
                .filter(|failed| !rows.iter().flatten().any(|row| pull_wire_id(row) == failed.id))
                .cloned().collect::<Vec<_>>();
            if missing.is_empty() {
                continue;
            }
            match self.fetch_collection_snapshot(team_id, project_id, collection, saved.since.as_deref()) {
                Ok(current) => rows.get_or_insert_default().extend(current.into_iter()
                    .filter(|row| missing.iter().any(|failed| pull_wire_id(row) == failed.id))),
                Err(error) => {
                    result.errors.push(format!(
                        "Could not ask Cloud again for {} {collection} that failed earlier: {error}", missing.len(),
                    ));
                    retries.unread.extend(missing);
                }
            }
        }
    }

    /// Save the ids to ask for again, journaling those out of attempts. Call
    /// before saving the position. A failure here is reported and the position
    /// still advances: holding it would replay every row that did apply.
    pub(super) fn save_retry_rows(&self, retries: RetryRows, result: &mut SyncResult) {
        let mut rows = retries.unread;
        for (failed, reason) in retries.failed {
            if failed.attempts >= MAX_ATTEMPTS {
                let entity = match failed.collection.as_str() {
                    "entries" => "entry",
                    "tasks" => "task",
                    "rules" => "rule",
                    _ => "skill",
                };
                let body = serde_json::json!({ "id": failed.id, "reason": reason }).to_string();
                match self.queue.record_conflict(
                    entity, &failed.id, &body, "parked", "pull_retry_exhausted", None, None,
                ) {
                    Ok(()) => {
                        result.errors.push(format!(
                            "{entity} {}: not written after {MAX_ATTEMPTS} pulls; inspect cas cloud conflicts --json",
                            failed.id,
                        ));
                        continue;
                    }
                    Err(error) => result.errors.push(format!(
                        "{entity} {}: could not be journaled, kept for the next pull: {error}", failed.id,
                    )),
                }
            }
            rows.push(failed);
        }
        let saved = if !rows.is_empty() {
            let since = match retries.earlier {
                Some(earlier) if !earlier.rows.is_empty() => std::cmp::min_by_key(
                    earlier.since, retries.since,
                    |since| since.as_deref().and_then(|at| DateTime::parse_from_rfc3339(at).ok()),
                ),
                _ => retries.since,
            };
            serde_json::to_string(&SavedRows { since, rows }).map_err(CasError::from)
                .and_then(|saved| self.queue.set_metadata(&retries.key, &saved))
        } else if retries.earlier.is_some() {
            self.queue.delete_metadata(&retries.key)
        } else {
            Ok(())
        };
        if let Err(error) = saved {
            result.errors.push(format!("Could not save the list of pulled rows to try again: {error}"));
        }
    }
}
