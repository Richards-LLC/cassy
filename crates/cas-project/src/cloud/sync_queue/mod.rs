//! Persistent sync queue for cloud synchronization
//!
//! Queues local changes for eventual sync to cloud. Provides offline resilience
//! by persisting the queue to SQLite.
//!
//! # Integration Status
//! Queue infrastructure ready for cloud sync feature.

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;
use std::sync::Mutex;

use crate::error::CasError;

mod dependency_repair;
mod dependency_tombstones;
mod maintenance;
mod metadata;
mod quarantine;
mod queue_ops;
mod revisions;
mod schema;
mod stats;
mod task_intents;
mod team_delivery;
mod row_teams;
mod team_backfill;
#[cfg(test)]
mod tests;
mod types;
mod unauthored;
pub mod wire;

/// A consumed memory pull preserved in the conflict journal, not a pull error.
pub const MEMORY_FOLD_CONFLICT: &str = "fold_conflict";
/// Discarded-row copies the conflict journal keeps per entity (cas-3ade). The
/// newest row of each strategy is kept as well, for latest-state consumers.
pub const SYNC_CONFLICTS_KEPT_PER_ENTITY: usize = 10;

pub use dependency_repair::{DependencyEndpointState, dependency_repair_reason};
pub use task_intents::{
    TaskSyncFulfillMode, TaskSyncFulfillResult, TaskSyncIntent, TaskSyncPayload,
    TaskSyncRecoveryRecord,
};

pub use dependency_tombstones::{
    TASK_DEPENDENCY_TOMBSTONE_RETENTION_DAYS, TASK_DEPENDENCY_TOMBSTONE_STATEMENTS,
};
pub use quarantine::{
    PULL_ID_COLLISION, QUARANTINE_TASK, QUARANTINED_ROW_STATEMENTS, QuarantinedRow, is_task_id_clash,
};
pub use revisions::{SYNC_REVISION_STATEMENTS, parse_wire_revision, wire_revision};
pub use maintenance::{QueueRebuildRow, QueueRebuildStatus};
pub use revisions::{PulledBase, TaskRows};
pub use team_delivery::TeamOwnedCleanupRow;
pub use team_backfill::TeamBackfillRow;
pub use stats::WaitingEdit;
pub use types::{
    EntityType, PendingByType, QueueHealth, QueueStats, QueuedSync, SyncConflictRecord,
    SyncOperation,
};
pub(crate) use types::{QueuedWrite, TeamTarget};
pub use row_teams::TEAM_OWNERSHIP_HELD;
pub use unauthored::{PULLED_WITHOUT_ORIGIN, UNAUTHORED_PULL_STATEMENTS};

/// Persistent sync queue backed by SQLite
pub struct SyncQueue {
    conn: Mutex<Connection>,
    /// The `.cas` directory this queue lives in — the project root the push
    /// guard classifies when a syncer is built without an explicit root.
    cas_dir: std::path::PathBuf,
}

impl SyncQueue {
    /// Open or create a sync queue using the cas.db database
    pub fn open(cas_dir: &Path) -> Result<Self, CasError> {
        let db_path = cas_dir.join("cas.db");
        let conn = Connection::open(&db_path)?;
        // cas-0e57: without a busy handler every statement on this connection
        // fails the instant another connection holds the write lock. The task
        // store opens this queue on every logged-in open, so shutdown_workers'
        // safety check and spawn_workers failed with "database is locked"
        // while the database was accepting writes.
        // GH #1165: the pool's budget-aware handler, so a thread under a
        // store wait budget (the factory daemon loop) stops at its deadline.
        cas_store::shared_db::install_busy_handler(&conn)?;

        // Enable WAL mode for better concurrency
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        cas_store::shared_db::skip_forced_writes_in_tests(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            cas_dir: cas_dir.to_path_buf(),
        })
    }

    /// Open an existing queue without creating or mutating its SQLite file.
    ///
    /// Factory preflight uses this path: readiness checks must not turn a
    /// missing database into a newly-created one just by looking at it.
    pub fn open_read_only(cas_dir: &Path) -> Result<Self, CasError> {
        let db_path = cas_dir.join("cas.db");
        let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self {
            conn: Mutex::new(conn),
            cas_dir: cas_dir.to_path_buf(),
        })
    }

    /// Open the queue to read it only. A store that has never synced has no queue
    /// tables yet: it reads as an empty queue, held in memory, and stays as it is.
    pub fn open_for_preview(cas_dir: &Path) -> Result<Self, CasError> {
        let queue = Self::open_read_only(cas_dir)?;
        let synced: bool = queue.conn.lock().unwrap().query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_queue')",
            [],
            |row| row.get(0),
        )?;
        if synced {
            return Ok(queue);
        }
        let empty = Self {
            conn: Mutex::new(Connection::open_in_memory()?),
            cas_dir: cas_dir.to_path_buf(),
        };
        empty.init()?;
        // Queue queries look up the local status of a queued task.
        empty.conn.lock().unwrap().execute_batch("CREATE TABLE IF NOT EXISTS tasks (id TEXT, status TEXT)")?;
        Ok(empty)
    }

    /// Reach the queue's own connection, to make one of its statements fail.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_connection(&self, step: impl FnOnce(&Connection)) {
        step(&self.conn.lock().unwrap());
    }

    /// The `.cas` directory this queue was opened in.
    pub fn cas_dir(&self) -> &Path {
        &self.cas_dir
    }

    /// Recover an origin from the persisted row for a queue payload written
    /// before `origin_project` was part of entry/rule/task JSON. A present row
    /// with NULL origin is returned as `unknown` so a stale payload cannot
    /// override its missing provenance.
    pub fn stored_origin_project(
        &self,
        entity_type: EntityType,
        entity_id: &str,
    ) -> Result<Option<String>, CasError> {
        let table = match entity_type {
            EntityType::Entry => "entries",
            EntityType::Rule => "rules",
            EntityType::Task => "tasks",
            _ => return Ok(None),
        };
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                &format!("SELECT origin_project FROM {table} WHERE id = ?1"),
                params![entity_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .map(|origin| origin.unwrap_or_else(|| "unknown".to_string())))
    }

    fn has_queue_table(conn: &Connection) -> Result<bool, CasError> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_queue')",
            [],
            |row| row.get(0),
        )?)
    }

    /// Initialize the sync queue tables
    pub fn init(&self) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(schema::SCHEMA)?;
        for statement in TASK_DEPENDENCY_TOMBSTONE_STATEMENTS
            .iter()
            .chain(SYNC_REVISION_STATEMENTS.iter())
        {
            conn.execute_batch(statement)?;
        }
        for statement in QUARANTINED_ROW_STATEMENTS
            .iter()
            .chain(UNAUTHORED_PULL_STATEMENTS.iter())
        {
            conn.execute_batch(statement)?;
        }

        self.migrate_task_sync_intent_bindings(&conn)?;

        // Migration: add team_id column if missing (for existing databases)
        self.migrate_team_id(&conn)?;
        self.migrate_conflict_columns(&conn)?;

        // Migration: add the per-row cloud verdict columns. This runs after the
        // team_id migration because that path can rebuild sync_queue from an
        // explicit legacy column list.
        self.migrate_row_outcomes(&conn)?;
        self.migrate_auto_rearm_count(&conn)?;
        self.start_row_team_record(&conn)?;

        Ok(())
    }
}
