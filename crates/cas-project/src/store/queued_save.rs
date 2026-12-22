//! Saves a row and queues its push together (cas-575b).
//!
//! Both are in `cas.db`, so the push is queued on the transaction that writes
//! the row: a push that cannot be queued rolls the row back. Queued after the
//! commit, a failed push left an edit that the next full pull replaced without
//! a trace. Rows kept outside `cas.db` (a project whose memories and rules are
//! still Markdown files) cannot share a transaction. They are queued after the
//! save, and a failure there is only a warning, because the row is written.

use cas_store::{CommitStep, StoreError};
use rusqlite::Connection;

use crate::cloud::sync_queue::QueuedWrite;
use crate::cloud::{EntityType, SyncQueue};
use crate::store::Result;

/// The step that queues what `decide` reads off the row being committed.
/// `decide` runs under the write lock, so it must not touch files or network.
pub(super) fn queue_step(
    queue: &SyncQueue,
    kind: EntityType,
    decide: impl Fn(&Connection, &str) -> Result<QueuedWrite> + Send + Sync + 'static,
) -> CommitStep {
    queue_all_step(queue, move |tx, id| {
        let write = decide(tx, id).map_err(|error| not_queued(kind, id, error))?;
        Ok(vec![(kind, id.to_string(), write)])
    })
}

/// [`queue_step`] for a write with several pushes: each names its own row.
pub(super) fn queue_all_step(
    queue: &SyncQueue,
    decide: impl Fn(&Connection, &str) -> Result<Vec<(EntityType, String, QueuedWrite)>> + Send + Sync + 'static,
) -> CommitStep {
    let local = crate::cloud::resolve_canonical_id(queue.cas_dir());
    std::sync::Arc::new(move |tx, id| {
        for (kind, id, write) in decide(tx, id)? {
            SyncQueue::queue_write_on(tx, local.as_deref(), kind, &id, &write)
                .map_err(|error| not_queued(kind, &id, error))?;
        }
        Ok(())
    })
}

fn not_queued(kind: EntityType, id: &str, reason: impl ToString) -> StoreError {
    StoreError::PushNotQueued {
        entity_type: kind.to_string(),
        entity_id: id.to_string(),
        reason: reason.to_string(),
    }
}

/// Queue a write whose row is already saved.
pub(super) fn queue_after(
    queue: &SyncQueue,
    kind: EntityType,
    id: &str,
    decide: impl FnOnce() -> Result<QueuedWrite>,
) {
    let queued = decide()
        .map_err(|error| error.to_string())
        .and_then(|write| queue.queue_write(kind, id, &write).map_err(|error| error.to_string()));
    if let Err(error) = queued {
        tracing::warn!(
            "{kind} {id} was saved here, but not added to the cloud push queue ({error}). Run \
             `cas cloud queue` to repair the queue, then save it again."
        );
    }
}
