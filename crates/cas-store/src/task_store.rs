//! SQLite-based task storage

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::delivery_reasons::{DeliveryReason, record_delivery_reason_with_conn};
use crate::error::StoreError;
use crate::event_store::record_event_with_conn;
use crate::{DependencyRemoval, Result, TaskStore};
use cas_types::{
    Dependency, DependencyType, Event, EventEntityType, EventType, Priority, Scope, Task, TaskDeliverables, TaskRisk, TaskStatus, TaskTerminalOutcome, TaskType,
};

/// SQLite DDL for the `tasks` and `dependencies` tables.
///
/// Re-exported via `cas_store::TASK_SCHEMA` so the migration runner in
/// `cas-cli` can bootstrap the base tables before applying ALTER migrations.
/// See cas-bdb9 / EPIC cas-9fdb.
///
/// NOTE: `task_leases` lives exclusively in `AGENT_SCHEMA` (the agent
/// lifecycle owns lease semantics — FK to `agents(id)` with cascade delete,
/// `renewed_at NOT NULL`). A redundant slim `task_leases` definition used
/// to live here too; it was removed in cas-bdb9 fix-round-1 because the
/// `IF NOT EXISTS` no-op silently dropped the NOT-NULL + FK on
/// fresh-bootstrap DBs where `Subsystem::Tasks` ran before
/// `Subsystem::Agents`.
/// The revision backfill inside [`TASK_SCHEMA`]. Bootstrap callers run it
/// with the schema; [`SqliteTaskStore::init`] runs it only when needed.
const TASK_REVISION_BACKFILL: &str = "INSERT OR IGNORE INTO task_mutation_revisions (entity_id, revision, present)
    SELECT id, 1, 1 FROM tasks;
";

/// [`TASK_SCHEMA`] without its revision backfill: read-only on a store whose
/// objects already exist.
static TASK_SCHEMA_DDL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    assert!(
        TASK_SCHEMA.contains(TASK_REVISION_BACKFILL),
        "TASK_SCHEMA must carry the revision backfill verbatim"
    );
    TASK_SCHEMA.replacen(TASK_REVISION_BACKFILL, "", 1)
});

/// Label `cas fixy sync` puts on a task it blocked because its item is a
/// Fixy Draft. A task carrying it is never ready.
pub const FIXY_DRAFT_HOLD: &str = "fixy-draft";

pub const TASK_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    design TEXT NOT NULL DEFAULT '',
    acceptance_criteria TEXT NOT NULL DEFAULT '',
    notes TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'open',
    priority INTEGER NOT NULL DEFAULT 2,
    task_type TEXT NOT NULL DEFAULT 'task',
    assignee TEXT,
    labels TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    closed_at TEXT,
    close_reason TEXT,
    external_ref TEXT,
    content_hash TEXT,
    branch TEXT,
    worktree_id TEXT,
    pending_verification INTEGER NOT NULL DEFAULT 0,
    pending_worktree_merge INTEGER NOT NULL DEFAULT 0,
    epic_verification_owner TEXT,
    team_id TEXT,
    deliverables TEXT NOT NULL DEFAULT '{}',
    demo_statement TEXT NOT NULL DEFAULT '',
    execution_note TEXT,
    -- cas-0955: `owner_id` / `visibility` / `collaborators` used to be declared
    -- here. Their migrations (m125-m127) were never registered, so no migrated
    -- database ever grew those columns and no Rust code has ever read or
    -- written them — sharing shipped as `share` (ShareScope, m198) instead.
    -- Declaring them here only made freshly-created DBs diverge from every
    -- existing one, so they are gone. Old DBs that happen to carry them are
    -- unaffected: nothing selects them and they all have defaults.
    share TEXT,
    depth TEXT,
    terminal_outcome TEXT,
    origin_project TEXT,
    delivery_mode TEXT,
    risk TEXT,
    proof_targets TEXT,
    door TEXT CHECK (door IS NULL OR door IN ('one-way', 'two-way')),
    review_dispatch_id TEXT
);

-- cas-4adb: sparse, bounded machine resume state. Keeping this separate from
-- task JSON preserves legacy task serialization and cloud sync payloads.
CREATE TABLE IF NOT EXISTS task_execution_states (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    state TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_priority ON tasks(priority);
CREATE INDEX IF NOT EXISTS idx_tasks_created ON tasks(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_tasks_origin_project ON tasks(origin_project);
-- Assignee lookups match COLLATE NOCASE; the plain assignee index cannot serve them.
CREATE INDEX IF NOT EXISTS idx_tasks_assignee_nocase ON tasks(assignee COLLATE NOCASE);

-- Store-owned generations and receipts let callers couple external durable
-- intent to a task mutation without teaching this layer about an outbox.
-- The revision row deliberately survives task deletion so reusing an id can
-- never reuse an earlier generation.
CREATE TABLE IF NOT EXISTS task_mutation_revisions (
    entity_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    present INTEGER NOT NULL CHECK (present IN (0, 1))
);
INSERT OR IGNORE INTO task_mutation_revisions (entity_id, revision, present)
    SELECT id, 1, 1 FROM tasks;

CREATE TABLE IF NOT EXISTS task_mutation_receipts (
    receipt_id TEXT PRIMARY KEY,
    entity_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TRIGGER IF NOT EXISTS task_mutation_revision_after_insert
AFTER INSERT ON tasks
BEGIN
    INSERT INTO task_mutation_revisions (entity_id, revision, present)
    VALUES (NEW.id, 1, 1)
    ON CONFLICT(entity_id) DO UPDATE SET
        revision = task_mutation_revisions.revision + 1,
        present = 1;
END;

CREATE TRIGGER IF NOT EXISTS task_mutation_revision_after_update
AFTER UPDATE ON tasks
BEGIN
    INSERT INTO task_mutation_revisions (entity_id, revision, present)
    VALUES (NEW.id, 1, 1)
    ON CONFLICT(entity_id) DO UPDATE SET
        revision = task_mutation_revisions.revision + 1,
        present = 1;
END;

CREATE TRIGGER IF NOT EXISTS task_mutation_revision_after_delete
AFTER DELETE ON tasks
BEGIN
    INSERT INTO task_mutation_revisions (entity_id, revision, present)
    VALUES (OLD.id, 1, 0)
    ON CONFLICT(entity_id) DO UPDATE SET
        revision = task_mutation_revisions.revision + 1,
        present = 0;
END;

CREATE TABLE IF NOT EXISTS dependencies (
    from_id TEXT NOT NULL,
    to_id TEXT NOT NULL,
    dep_type TEXT NOT NULL DEFAULT 'blocks',
    created_at TEXT NOT NULL,
    created_by TEXT,
    PRIMARY KEY (from_id, to_id)
);

CREATE INDEX IF NOT EXISTS idx_deps_from ON dependencies(from_id);
CREATE INDEX IF NOT EXISTS idx_deps_to ON dependencies(to_id);
CREATE INDEX IF NOT EXISTS idx_deps_type ON dependencies(dep_type);
CREATE INDEX IF NOT EXISTS idx_deps_to_type_from ON dependencies(to_id, dep_type, from_id);

CREATE TABLE IF NOT EXISTS external_task_dependencies (
    origin_task_id TEXT NOT NULL,
    proposal_id TEXT NOT NULL,
    target_project_canonical_id TEXT NOT NULL DEFAULT '',
    target_task_id TEXT NOT NULL,
    proposal_state TEXT NOT NULL,
    target_task_status TEXT,
    resolution_state TEXT NOT NULL,
    resolved_at TEXT,
    suppressed_at TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (origin_task_id, proposal_id)
);
CREATE INDEX IF NOT EXISTS idx_external_task_dependencies_origin_state
    ON external_task_dependencies(origin_task_id, resolution_state);
CREATE TABLE IF NOT EXISTS external_task_dependency_sync_state (
    origin_project_canonical_id TEXT PRIMARY KEY,
    cursor TEXT,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS task_proposal_request_keys (
    request_fingerprint TEXT PRIMARY KEY,
    client_request_id TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

/// Directory under a project's `.cas` holding the durable CI merge retries,
/// one `<task>.json` per parked delivery.
pub const MERGE_CI_RETRY_DIR: &str = "merge-ci-retries";

/// A merge retry authorizes one parked delivery. Whatever ends that park
/// (a close, a cancel, a reopen) retires it here, where every one of them
/// persists, so no caller has to remember to. Absent is the normal case.
pub fn retire_merge_ci_retry(root: &Path, task_id: &str) {
    if task_id.is_empty() || !task_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return;
    }
    let path = root.join(MERGE_CI_RETRY_DIR).join(format!("{task_id}.json"));
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "cannot retire CI merge retry");
    }
}

/// SQLite-based task store
pub struct SqliteTaskStore {
    conn: Arc<Mutex<Connection>>,
    origin_project: Option<String>,
    commit_step: Option<crate::CommitStep>,
    /// The task headers [`Self::list_heads_with_parent_deps_and_start_gates`]
    /// read last, keyed by id with the mutation revision each was read at.
    heads_cache: Mutex<HashMap<String, (i64, Task)>>,
    /// Task rows the last heads read took from the `tasks` table.
    heads_rows_read: AtomicUsize,
}

const TASK_LIST_COLUMNS: &str = "id, title, description, design, acceptance_criteria, notes,
    status, priority, task_type, assignee, labels, created_at, updated_at,
    closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
    pending_verification, pending_worktree_merge, epic_verification_owner, team_id, deliverables,
    demo_statement, execution_note, share, depth, terminal_outcome, origin_project,
    delivery_mode, risk, proof_targets, door";

/// The header columns of a task, in `task_from_row` order, for the director's
/// refresh read (see [`SqliteTaskStore::list_heads_with_parent_deps_and_start_gates`]).
const TASK_HEADS_SELECT: &str = "SELECT id, title, '', '', '', '',
     status, priority, task_type, assignee, labels, created_at, updated_at,
     closed_at, NULL, external_ref, content_hash, branch, worktree_id,
     pending_verification, pending_worktree_merge, epic_verification_owner, team_id,
     CASE WHEN status IN ('closed', 'cancelled') AND task_type <> 'epic'
          AND instr(deliverables, '\"evidence_only\"') = 0 AND instr(deliverables, '\"negative_result\"') = 0
          THEN '{}' ELSE deliverables END,
     '', execution_note, share, depth, terminal_outcome, origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id
     FROM tasks";

impl SqliteTaskStore {
    /// A task store on an existing connection, e.g. a
    /// [`crate::shared_db::dedicated_connection`] (cas-ee9ab). Never runs DDL
    /// and stamps no origin project.
    pub fn with_connection(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            conn,
            origin_project: None,
            commit_step: None,
            heads_cache: Mutex::new(HashMap::new()),
            heads_rows_read: AtomicUsize::new(0),
        }
    }

    /// Open or create a SQLite task store
    pub fn open(cas_dir: &Path) -> Result<Self> {
        Self::open_with_origin_project(cas_dir, None)
    }

    /// Open a task store with the canonical project identity used to stamp
    /// newly-created local rows. Existing rows are never rewritten here;
    /// migration/backfill owns that transition.
    pub fn open_with_origin_project(cas_dir: &Path, origin_project: Option<&str>) -> Result<Self> {
        let db_path = cas_dir.join("cas.db");
        let conn = crate::shared_db::shared_connection(&db_path)?;

        let origin_project = origin_project
            .map(str::trim)
            .filter(|project| !project.is_empty())
            .map(ToOwned::to_owned);
        Ok(Self {
            conn,
            origin_project,
            commit_step: None,
            heads_cache: Mutex::new(HashMap::new()),
            heads_rows_read: AtomicUsize::new(0),
        })
    }

    pub fn list_for_retention(&self) -> Result<Vec<Task>> {
        self.read_task_list(None, true)
    }

    fn read_task_list(
        &self,
        status: Option<TaskStatus>,
        allow_pre_dispatch_schema: bool,
    ) -> Result<Vec<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let has_dispatch_column = !allow_pre_dispatch_schema
            || conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'review_dispatch_id')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
        let dispatch = if has_dispatch_column {
            "review_dispatch_id"
        } else {
            "NULL"
        };
        let filter = if status.is_some() { " WHERE status = ?" } else { "" };
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {TASK_LIST_COLUMNS}, {dispatch} FROM tasks{filter} ORDER BY priority, created_at DESC"
        ))?;
        let params = rusqlite::params_from_iter(status.map(|status| status.to_string()));
        let tasks = stmt
            .query_map(params, Self::task_from_row)?
            .collect::<std::result::Result<_, _>>()?;
        Ok(tasks)
    }

    // gate-audit[from_sync]: selector Preserves the incoming clock and adds replica lifecycle checks to the guarded write.
    fn update_checked(
        &self,
        task: &Task,
        receipt_id: &str,
        expected: Option<&Task>,
        from_sync: bool,
        guard: Option<&crate::WriteGuard<'_>>,
    ) -> Result<Option<DateTime<Utc>>> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;

            if let Some(expected) = expected {
                if expected.id != task.id {
                    return Err(StoreError::Parse(
                        "task expectation names a different task".into(),
                    ));
                }
                let current: Option<(String, String)> = tx
                    .query_row(
                        "SELECT updated_at, status FROM tasks WHERE id = ?",
                        params![task.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((clock, status)) = current else {
                    return Err(StoreError::TaskNotFound(task.id.clone()));
                };
                if Self::parse_datetime(&clock) != Some(expected.updated_at)
                    || status != expected.status.to_string()
                {
                    return Ok(None);
                }
                if from_sync && !task.lifecycle_matches(expected) {
                    let restores_same_park = expected.status == TaskStatus::Open
                        && task.status == TaskStatus::AwaitingMerge
                        && task.same_parked_source(expected)
                        && task.origin_project == expected.origin_project
                        && task.deliverables.work_target.as_ref()
                            .zip(expected.deliverables.work_target.as_ref())
                            .is_some_and(|(new, old)| new.repo_selector == old.repo_selector)
                        && !task.pending_verification
                        && task.deliverables.premerge_approval.is_none()
                        && task.deliverables.merge_ci_admission.is_none()
                        && task.deliverables.green_merge_commit.is_none();
                    if crate::delivery_store::delivery_owns_sync_transition(
                        &tx, &task.id, restores_same_park,
                    )? {
                        return Ok(None);
                    }
                }
                // A replica can upload a stale Open/assignee with a newer
                // whole-row clock. That clock does not authorize undoing a
                // a live owner's assigned execution. A supervisor may restore status
                // after a blocked yield without reclaiming the lease. Protect
                // that intent in this transaction independently of the lease.
                // Stale/shutdown or absent owners remain recoverable by peers.
                // Terminal owner updates and ordinary local resets remain
                // permitted.
                if from_sync && expected.status == TaskStatus::InProgress
                    && expected.assignee.as_deref().is_some_and(|name| !name.trim().is_empty())
                    && !task.is_terminal()
                    && (task.status == TaskStatus::Open || task.assignee != expected.assignee)
                {
                    let owner_alive: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM agents
                         WHERE (id = ?1 OR name = ?1) AND status IN ('active', 'idle'))",
                        params![expected.assignee.as_deref()],
                        |row| row.get(0),
                    )?;
                    if owner_alive {
                        return Ok(None);
                    }
                }
            }
            // The row is the expected one and this transaction holds the write
            // lock: whatever the guard reads cannot change before the commit.
            if let Some(guard) = guard {
                guard(&*tx).map_err(StoreError::WriteGuardRefused)?;
            }

            // Local writes own their clock (cas-ec74). A sync apply is not a
            // new edit: minting an apply-time clock lets a stale lifecycle echo
            // outrank a later park on its origin (cas-3122). Keep the incoming
            // clock without moving the local clock backwards, and return the
            // exact stamp persisted by either path.
            let now = match (from_sync, expected) {
                (true, Some(expected)) => task.updated_at.max(expected.updated_at),
                _ => Utc::now(),
            };

            // Combine the status read with the UPDATE: only SELECT the old status
            // when the new status differs from what's in the DB, avoiding the
            // pre-read on the common case where status hasn't changed.
            let new_status_str = task.status.to_string();
            let prev_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM tasks WHERE id = ? AND status != ?",
                    params![task.id, new_status_str],
                    |row| row.get(0),
                )
                .optional()?;
            let retires_merge_retry = prev_status.as_deref().is_some_and(|previous| {
                task.is_terminal() || matches!(previous, "awaiting_merge" | "closed" | "cancelled")
            });
            let mut persisted_deliverables = task.deliverables.clone();
            let mut stored_anchor = None;
            let mut stored_closed_at = None;
            // cas-faa9: every retarget keeps the target it left, whichever
            // writer moved it. A stale in-memory copy cannot drop entries.
            if let Some((stored, closed_at)) = tx
                .query_row(
                    "SELECT deliverables, closed_at FROM tasks WHERE id = ?1",
                    params![task.id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?
            {
                stored_closed_at = closed_at.as_deref().and_then(Self::parse_datetime);
                let stored = Self::parse_deliverables(&stored);
                for previous in stored.prior_work_targets.iter()
                    .chain(stored.work_target.as_ref())
                {
                    persisted_deliverables.record_prior_work_target(Some(previous));
                }
                stored_anchor = stored.factory_branch_anchor;
            }
            let mut persisted_terminal_outcome = task.terminal_outcome.clone();
            let reopening_terminal = matches!(prev_status.as_deref(), Some("closed" | "cancelled"))
                && !task.is_terminal();
            let persisted_closed_at = match task.closed_at {
                None if !from_sync && task.is_terminal() => match prev_status.as_deref() {
                    None | Some("closed" | "cancelled") => stored_closed_at,
                    Some(_) => Some(now),
                },
                closed_at => closed_at,
            };
            let resuming_merge_conflict = prev_status.as_deref() == Some("awaiting_merge")
                && task.status == TaskStatus::InProgress;
            // A park synced from a machine that went on past this close
            // carries its own cycle's anchor; only an anchor this row already
            // held belongs to the completed cycle.
            let fresh_synced_park = from_sync
                && task.status == TaskStatus::AwaitingMerge
                && task.deliverables.factory_branch_anchor.is_some()
                && task.deliverables.factory_branch_anchor != stored_anchor;
            if reopening_terminal || resuming_merge_conflict {
                // cas-ed9a: a close-cycle anchor is evidence for that completed
                // cycle only. Enforce invalidation at the persistence choke point
                // so every Closed -> non-Closed path (MCP update, reopen, UI,
                // recovery, and future callers) gets the same protection.
                // cas-5054 extends that invariant to conflict rework: the parked
                // anchor must not satisfy or false-reject the eventual re-close.
                if !fresh_synced_park {
                    persisted_deliverables.retain_factory_branch_anchor_as_history();
                }
                if reopening_terminal {
                    persisted_deliverables.negative_result = None;
                    persisted_deliverables.evidence_only = None;
                    persisted_terminal_outcome = None;
                }
            }
            if resuming_merge_conflict {
                // The decision note written by the lifecycle layer preserves the
                // diagnostic branch identity. These fields describe the prior
                // park cycle and must be rebuilt from the resolved branch on close.
                persisted_deliverables.parked_branch = None;
                persisted_deliverables.merge_conflicted = false;
            }
            // cas-46ea: a hold on a merged delivery (awaiting_merge ->
            // blocked) keeps its merge fact for the verdict close; leaving
            // the cycle from the park or from that hold clears it.
            let leaving_park = matches!(prev_status.as_deref(), Some("awaiting_merge" | "blocked"))
                && !matches!(
                    task.status,
                    TaskStatus::Closed | TaskStatus::Blocked | TaskStatus::AwaitingMerge
                );
            if (reopening_terminal && !fresh_synced_park) || leaving_park {
                // cas-eda0: both describe one park/merge cycle; a new cycle
                // must re-park and re-merge before Cassy may close for it.
                persisted_deliverables.parked_close_reason = None;
                persisted_deliverables.green_merge_commit = None;
                persisted_deliverables.merge_ci_admission = None;
            }

            // cas-50b2: a local reopen ends the delivery cycle. A synced row
            // already carries the advanced cycle from the machine that reopened.
            if reopening_terminal && !from_sync {
                persisted_deliverables.delivery_cycle = crate::delivery_cycle::end_delivery_cycle_with_conn(
                    &tx, &task.id, persisted_deliverables.delivery_cycle, now,
                )?;
            }

            // Updates preserve the row's provenance. Only creation supplies a
            // default; an unattributed imported task must not become local on
            // its next edit.
            let persisted_origin_project = task.origin_project.as_ref();

            let prior: Option<(String, String, Option<String>)> = tx.query_row(
                "SELECT notes, updated_at, origin_project FROM tasks WHERE id = ?1",
                params![task.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            let prior_notes = prior.as_ref().map(|(notes, ..)| notes.as_str());
            let mut safe_notes = crate::task_note_markers::neutralize_new_markers(&task.notes, prior_notes);
            // cas-3045: a start/spawn writer can hold a Task while another
            // writer successfully appends notes. Preserve that timeline inside
            // this write transaction. Callers sometimes refresh updated_at, so
            // any differing clock requires reconciliation, not just an older one.
            // Fresh edits and guarded/sync writes retain replacement semantics.
            if !from_sync && expected.is_none()
                && let Some((notes, clock, ..)) = prior.as_ref()
                && Self::parse_datetime(clock) != Some(task.updated_at)
                && !crate::task_note_markers::contains_complete_lines(&safe_notes, notes)
            {
                let mut merged = notes.clone();
                for block in crate::task_note_markers::note_blocks(&safe_notes) {
                    if !crate::task_note_markers::contains_complete_lines(&merged, block) {
                        if !merged.is_empty() {
                            merged.push_str("\n\n");
                        }
                        merged.push_str(block);
                    }
                }
                safe_notes = std::borrow::Cow::Owned(merged);
            }
            let safe_notes = crate::task_note_markers::compact_gate_notes(&safe_notes);
            let rows = tx.execute(
            "UPDATE tasks SET title = ?1, description = ?2, design = ?3,
             acceptance_criteria = ?4, notes = ?5, status = ?6, priority = ?7,
             task_type = ?8, assignee = ?9, labels = ?10, updated_at = ?11,
             closed_at = ?12, close_reason = ?13, external_ref = ?14, content_hash = ?15,
             branch = ?16, worktree_id = ?17,
             pending_verification = ?18, pending_worktree_merge = ?19, epic_verification_owner = ?20, team_id = ?21,
             deliverables = ?22, demo_statement = ?23, execution_note = ?24, share = ?25, depth = ?26,
             terminal_outcome = ?27, origin_project = COALESCE(?28, origin_project), delivery_mode = ?29,
             risk = ?30, proof_targets = ?31, door = ?32, review_dispatch_id = ?33
             WHERE id = ?34",
            params![
                task.title,
                task.description,
                task.design,
                task.acceptance_criteria,
                safe_notes.as_ref(),
                new_status_str,
                task.priority.0,
                task.task_type.to_string(),
                task.assignee,
                Self::labels_to_string(&task.labels),
                now.to_rfc3339(),
                persisted_closed_at.map(|t| t.to_rfc3339()),
                task.close_reason,
                task.external_ref,
                task.content_hash,
                task.branch,
                task.worktree_id,
                if task.pending_verification { 1 } else { 0 },
                if task.pending_worktree_merge { 1 } else { 0 },
                task.epic_verification_owner,
                task.team_id,
                Self::deliverables_to_string(&persisted_deliverables),
                task.demo_statement,
                task.execution_note,
                task.share.as_ref().map(|s| s.to_string()),
                task.depth.to_string(),
                Self::terminal_outcome_to_string(&persisted_terminal_outcome),
                persisted_origin_project,
                task.delivery_mode.to_string(),
                Self::risks_to_string(&task.risk),
                Self::proof_targets_to_string(&task.proof_targets),
                task.door.map(|door| door.to_string()),
                task.review_dispatch_id,
                task.id,
            ],
        )?;
            if rows == 0 {
                return Err(StoreError::TaskNotFound(task.id.clone()));
            }
            // cas-50b2: every anchor write, local or synced, mints or appends
            // its delivery cycle in this transaction.
            let project = task.origin_project.as_deref()
                .or(prior.as_ref().and_then(|(_, _, project)| project.as_deref()))
                .or(self.origin_project.as_deref())
                .unwrap_or_default();
            Self::mint_cycle_with_conn(&tx, task, &persisted_deliverables, project, from_sync, now)?;

            if !from_sync && let Some(previous) = prev_status.as_deref() {
                let reason = match task.status {
                    TaskStatus::AwaitingMerge
                        if persisted_deliverables.parked_branch.is_some()
                            && persisted_deliverables.green_merge_commit.is_none() =>
                    {
                        persisted_deliverables.factory_branch_anchor.as_deref()
                            .map(|tip| (DeliveryReason::Parked, tip))
                    }
                    TaskStatus::Closed
                        if matches!(previous, "awaiting_merge" | "blocked")
                            && persisted_terminal_outcome == Some(TaskTerminalOutcome::Delivered) =>
                    {
                        persisted_deliverables.green_merge_commit.as_deref()
                            .or(persisted_deliverables.delivery_pr_merge_commit.as_deref())
                            .or(persisted_deliverables.factory_branch_anchor.as_deref())
                            .map(|tip| (DeliveryReason::Landed, tip))
                    }
                    _ => None,
                };
                if let Some((reason, tip)) = reason
                    && !crate::delivery_store::delivery_owns_task_lifecycle(&tx, &task.id)?
                {
                    let actor = if reason == DeliveryReason::Parked {
                        task.assignee.as_deref().unwrap_or("cassy")
                    } else {
                        "cassy"
                    };
                    record_delivery_reason_with_conn(
                        &tx, &task.id, &reason, Some(tip), actor, now,
                    )?;
                }
            }

            // Emit status change events only when status actually changed
            // (prev_status is Some only when old status differs from new)
            if let Some(prev) = prev_status {
                let prev_status: TaskStatus = prev.parse().unwrap_or(TaskStatus::Open);
                if prev_status != task.status {
                    let (event_type, summary) = match task.status {
                        TaskStatus::InProgress => (
                            EventType::TaskStarted,
                            format!("Task started: {}", task.title),
                        ),
                        TaskStatus::Closed => (
                            EventType::TaskCompleted,
                            format!("Task completed: {}", task.title),
                        ),
                        TaskStatus::Cancelled => (
                            EventType::TaskBlocked,
                            format!("Task cancelled without delivery: {}", task.title),
                        ),
                        TaskStatus::Blocked => (
                            EventType::TaskBlocked,
                            format!("Task blocked: {}", task.title),
                        ),
                        TaskStatus::Open => (
                            EventType::TaskCreated,
                            format!("Task reopened: {}", task.title),
                        ),
                        TaskStatus::AwaitingMerge => (
                            EventType::TaskBlocked,
                            format!("Task awaiting merge: {}", task.title),
                        ),
                    };
                    let event = Event::new(event_type, EventEntityType::Task, &task.id, summary);
                    let _ = record_event_with_conn(&tx, &event);
                }
            }

            if !receipt_id.is_empty() {
                Self::record_mutation_receipt_with_conn(&tx, receipt_id, &task.id)?;
            }
            crate::shared_db::before_commit(&self.commit_step, &tx, &task.id)?;
            tx.commit()?;
            if retires_merge_retry
                && let Some(root) = conn.path().and_then(|db| Path::new(db).parent())
            {
                retire_merge_ci_retry(root, &task.id);
            }
            Ok(Some(now))
        }) // with_write_retry
    }

    fn parse_datetime(s: &str) -> Option<DateTime<Utc>> {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
            return Some(Utc.from_utc_datetime(&dt));
        }
        None
    }

    fn parse_labels(s: &str) -> Vec<String> {
        if s.is_empty() || s == "[]" {
            return Vec::new();
        }
        serde_json::from_str(s).unwrap_or_default()
    }

    fn parse_deliverables(s: &str) -> TaskDeliverables {
        if s.is_empty() || s == "{}" {
            return TaskDeliverables::default();
        }
        serde_json::from_str(s).unwrap_or_default()
    }

    fn labels_to_string(labels: &[String]) -> String {
        if labels.is_empty() {
            "[]".to_string()
        } else {
            serde_json::to_string(labels).unwrap_or_else(|_| "[]".to_string())
        }
    }

    fn deliverables_to_string(deliverables: &TaskDeliverables) -> String {
        serde_json::to_string(deliverables).unwrap_or_else(|_| "{}".to_string())
    }

    fn parse_risks(value: Option<String>) -> Vec<TaskRisk> {
        value
            .unwrap_or_default()
            .split(',')
            .filter_map(|risk| risk.trim().parse().ok())
            .collect()
    }

    fn risks_to_string(risks: &[TaskRisk]) -> Option<String> {
        (!risks.is_empty()).then(|| {
            risks
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        })
    }

    fn parse_proof_targets(value: Option<String>) -> Vec<String> {
        cas_types::parse_proof_targets(value.as_deref())
    }

    fn proof_targets_to_string(targets: &[String]) -> Option<String> {
        cas_types::proof_targets_to_string(targets)
    }

    fn parse_terminal_outcome(value: Option<String>) -> Option<TaskTerminalOutcome> {
        value.and_then(|value| serde_json::from_str(&value).ok())
    }

    fn terminal_outcome_to_string(outcome: &Option<TaskTerminalOutcome>) -> Option<String> {
        outcome
            .as_ref()
            .and_then(|outcome| serde_json::to_string(outcome).ok())
    }

    fn task_with_default_origin(&self, task: &Task) -> Task {
        let mut task = task.clone();
        if task.origin_project.is_none() {
            task.origin_project = self.origin_project.clone();
        }
        task
    }

    fn append_note_inner(
        &self,
        task_id: &str,
        formatted_note: &str,
        receipt_id: &str,
        trusted: bool,
    ) -> Result<DateTime<Utc>> {
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            let now = Self::append_note_on(tx, task_id, formatted_note, trusted, false)?;
            if !receipt_id.is_empty() {
                Self::record_mutation_receipt_with_conn(tx, receipt_id, task_id)?;
            }
            Ok(now)
        })
    }

    /// A step that adds `note` to a pulled task in the transaction that saves
    /// it, as [`TaskStore::append_synced_note`] would.
    pub fn synced_note_step(note: String) -> crate::CommitStep {
        Arc::new(move |tx, id| Self::append_note_on(tx, id, &note, true, true).map(drop))
    }

    // gate-audit[trusted]: input Distinguishes internal artifact and compaction records from caller notes, whose reserved markers are neutralized.
    // gate-audit[synced]: input A note a pull restores is not an edit, so the row keeps its clock (GH #2105).
    fn append_note_on(
        tx: &Connection,
        task_id: &str,
        formatted_note: &str,
        trusted: bool,
        synced: bool,
    ) -> Result<DateTime<Utc>> {
        use crate::task_note_markers as markers;
        let safe_note = if trusted {
            std::borrow::Cow::Borrowed(formatted_note)
        } else {
            markers::neutralize_new_markers(formatted_note, None)
        };
        let current: Option<(String, String)> = tx.query_row(
            "SELECT notes, updated_at FROM tasks WHERE id = ?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let Some((notes, updated_at)) = current else {
            return Err(StoreError::TaskNotFound(task_id.to_string()));
        };
        let replacement = if trusted {
            if formatted_note.starts_with("--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---") {
                Some(markers::replace_rendered_provenance(&notes, formatted_note))
            } else {
                markers::replace_gate_snapshot(&notes, formatted_note)
                    .or_else(|| markers::replace_raw_artifact_note(&notes, formatted_note))
                    .or_else(|| markers::replace_evidence_sync(&notes, formatted_note))
                    .or_else(|| markers::replace_compaction(&notes, formatted_note))
            }
        } else { None };
        let next = if let Some(next) = replacement {
            std::borrow::Cow::Owned(next)
        } else if trusted && markers::contains_complete_lines(&notes, formatted_note) {
            std::borrow::Cow::Borrowed(notes.as_str())
        } else if notes.is_empty() {
            safe_note.clone()
        } else {
            std::borrow::Cow::Owned(format!("{notes}\n\n{safe_note}"))
        };
        let compacted = markers::compact_gate_notes(&next);
        let unchanged = trusted && compacted == notes.as_str();
        let now = if unchanged || synced {
            Self::parse_datetime(&updated_at)
                .ok_or_else(|| StoreError::Parse("invalid task updated_at".into()))?
        } else {
            Utc::now()
        };
        if !unchanged {
            let stamp = if synced { updated_at } else { now.to_rfc3339() };
            tx.execute("UPDATE tasks SET notes = ?1, updated_at = ?2 WHERE id = ?3",
                params![compacted.as_ref(), stamp, task_id])?;
        }
        Ok(now)
    }

    /// Compare-and-swap reopen: rewrite the row only if it still carries
    /// `expected_status` / `expected_updated_at`.
    ///
    /// cas-ec74: this is the ONE sanctioned exception to the store-owned
    /// `updated_at` contract enforced by [`TaskStore::update`]. Here the
    /// timestamp is an explicit optimistic-concurrency key, not a general write
    /// path, so `task.updated_at` is written through verbatim and
    /// `expected_updated_at` gates the write. Both sides of that equality are
    /// persisted values (`expected_updated_at` is read back off a stored task),
    /// so it never spans two clock reads the way the old occurrence comparison
    /// did. Do not copy this pattern into new write paths.
    pub(crate) fn reopen_exact_with_conn(
        conn: &Connection,
        task: &Task,
        expected_status: TaskStatus,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<()> {
        let prior_notes: Option<String> = if task.notes.lines().any(crate::task_note_markers::is_reserved_line) {
            conn.query_row("SELECT notes FROM tasks WHERE id = ?1", params![task.id], |row| row.get(0)).optional()?
        } else {
            None
        };
        let safe_notes = crate::task_note_markers::neutralize_new_markers(&task.notes, prior_notes.as_deref());
        let safe_notes = crate::task_note_markers::compact_gate_notes(&safe_notes);
        // cas-50b2: reopening a terminal task ends its delivery cycle.
        let mut deliverables = task.deliverables.clone();
        if matches!(expected_status, TaskStatus::Closed | TaskStatus::Cancelled) && !task.is_terminal() {
            deliverables.delivery_cycle = crate::delivery_cycle::end_delivery_cycle_with_conn(
                conn, &task.id, deliverables.delivery_cycle, task.updated_at,
            )?;
        }
        let rows = conn.execute(
            "UPDATE tasks SET title = ?1, description = ?2, design = ?3,
             acceptance_criteria = ?4, notes = ?5, status = ?6, priority = ?7,
             task_type = ?8, assignee = ?9, labels = ?10, updated_at = ?11,
             closed_at = ?12, close_reason = ?13, external_ref = ?14, content_hash = ?15,
             branch = ?16, worktree_id = ?17,
             pending_verification = ?18, pending_worktree_merge = ?19,
             epic_verification_owner = ?20, team_id = ?21, deliverables = ?22,
             demo_statement = ?23, execution_note = ?24, share = ?25, depth = ?26,
             terminal_outcome = ?27, origin_project = COALESCE(?28, origin_project), delivery_mode = ?29,
             risk = ?30, proof_targets = ?31, door = ?32, review_dispatch_id = ?33
             WHERE id = ?34 AND status = ?35 AND updated_at = ?36",
            params![
                task.title,
                task.description,
                task.design,
                task.acceptance_criteria,
                safe_notes.as_ref(),
                task.status.to_string(),
                task.priority.0,
                task.task_type.to_string(),
                task.assignee,
                Self::labels_to_string(&task.labels),
                task.updated_at.to_rfc3339(),
                task.closed_at.map(|t| t.to_rfc3339()),
                task.close_reason,
                task.external_ref,
                task.content_hash,
                task.branch,
                task.worktree_id,
                if task.pending_verification { 1 } else { 0 },
                if task.pending_worktree_merge { 1 } else { 0 },
                task.epic_verification_owner,
                task.team_id,
                Self::deliverables_to_string(&deliverables),
                task.demo_statement,
                task.execution_note,
                task.share.as_ref().map(|s| s.to_string()),
                task.depth.to_string(),
                Self::terminal_outcome_to_string(&task.terminal_outcome),
                task.origin_project,
                task.delivery_mode.to_string(),
                Self::risks_to_string(&task.risk),
                Self::proof_targets_to_string(&task.proof_targets),
                task.door.map(|door| door.to_string()),
                task.review_dispatch_id,
                task.id,
                expected_status.to_string(),
                expected_updated_at.to_rfc3339(),
            ],
        )?;
        if rows != 1 {
            return Err(StoreError::Parse(
                "exact task reopen raced with another task mutation".to_string(),
            ));
        }
        Ok(())
    }

    fn task_from_row(row: &rusqlite::Row) -> rusqlite::Result<Task> {
        Ok(Task {
            id: row.get(0)?,
            scope: Scope::Project, // Tasks in project database are project-scoped
            title: row.get(1)?,
            description: row.get::<_, String>(2)?,
            design: row.get::<_, String>(3)?,
            acceptance_criteria: row.get::<_, String>(4)?,
            notes: row.get::<_, String>(5)?,
            status: row.get::<_, String>(6)?.parse().unwrap_or(TaskStatus::Open),
            priority: Priority(row.get::<_, i32>(7)?),
            task_type: row.get::<_, String>(8)?.parse().unwrap_or(TaskType::Task),
            risk: Self::parse_risks(row.get(31)?),
            door: row
                .get::<_, Option<String>>(33)?
                .and_then(|value| value.parse().ok()),
            proof_targets: Self::parse_proof_targets(row.get(32)?),
            review_dispatch_id: row.get(34)?,
            assignee: row.get(9)?,
            labels: Self::parse_labels(&row.get::<_, String>(10)?),
            created_at: Self::parse_datetime(&row.get::<_, String>(11)?).unwrap_or_else(Utc::now),
            updated_at: Self::parse_datetime(&row.get::<_, String>(12)?).unwrap_or_else(Utc::now),
            closed_at: row
                .get::<_, Option<String>>(13)?
                .and_then(|s| Self::parse_datetime(&s)),
            close_reason: row.get(14)?,
            external_ref: row.get(15)?,
            content_hash: row.get(16)?,
            branch: row.get(17)?,
            worktree_id: row.get(18)?,
            pending_verification: row.get::<_, i32>(19).unwrap_or(0) == 1,
            pending_worktree_merge: row.get::<_, i32>(20).unwrap_or(0) == 1,
            epic_verification_owner: row.get(21)?,
            team_id: row.get(22)?,
            deliverables: Self::parse_deliverables(&row.get::<_, String>(23)?),
            demo_statement: row.get::<_, String>(24)?,
            execution_note: row.get::<_, Option<String>>(25)?,
            share: row
                .get::<_, Option<String>>(26)?
                .as_deref()
                .and_then(|s| s.parse().ok()),
            depth: row
                .get::<_, Option<String>>(27)?
                .as_deref()
                .and_then(|s| s.parse().ok())
                .unwrap_or_default(),
            terminal_outcome: Self::parse_terminal_outcome(row.get(28)?),
            origin_project: row.get(29)?,
            delivery_mode: row
                .get::<_, Option<String>>(30)?
                .as_deref()
                .and_then(|s| s.parse().ok())
                .unwrap_or_default(),
        })
    }

    fn dep_from_row(row: &rusqlite::Row) -> rusqlite::Result<Dependency> {
        Ok(Dependency {
            from_id: row.get(0)?,
            to_id: row.get(1)?,
            dep_type: row
                .get::<_, String>(2)?
                .parse()
                .unwrap_or(DependencyType::Blocks),
            created_at: Self::parse_datetime(&row.get::<_, String>(3)?).unwrap_or_else(Utc::now),
            created_by: row.get(4)?,
        })
    }

    fn validate_task_exists_with_conn(conn: &Connection, task_id: &str) -> Result<()> {
        let exists: bool = conn
            .query_row("SELECT 1 FROM tasks WHERE id = ?", params![task_id], |_| {
                Ok(true)
            })
            .optional()?
            .unwrap_or(false);
        if exists {
            Ok(())
        } else {
            Err(StoreError::TaskNotFound(task_id.to_string()))
        }
    }

    fn record_mutation_receipt_with_conn(
        conn: &Connection,
        receipt_id: &str,
        task_id: &str,
    ) -> Result<()> {
        let rows = conn.execute(
            r#"
            INSERT INTO task_mutation_receipts (receipt_id, entity_id, revision, created_at)
            SELECT ?1, ?2, revision, ?3
            FROM task_mutation_revisions
            WHERE entity_id = ?2 AND present = 1
            "#,
            params![receipt_id, task_id, Utc::now().to_rfc3339()],
        )?;
        if rows != 1 {
            return Err(StoreError::Other(format!(
                "task mutation receipt {receipt_id} could not bind to {task_id}"
            )));
        }
        Ok(())
    }

    fn create_atomic_with_optional_receipt(
        &self,
        task: &Task,
        blocked_by: &[String],
        epic_id: Option<&str>,
        created_by: Option<&str>,
        receipt_id: Option<&str>,
    ) -> Result<()> {
        let task = self.task_with_default_origin(task);
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            let now = Utc::now();
            let epic_id = epic_id.map(str::trim).filter(|id| !id.is_empty());

            if let Some(epic_id) = epic_id {
                let epic_type = tx
                    .query_row(
                        "SELECT task_type FROM tasks WHERE id = ?",
                        params![epic_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?;
                match epic_type {
                    Some(task_type) if task_type == "epic" => {}
                    Some(task_type) => {
                        return Err(StoreError::Parse(format!(
                            "Task {epic_id} is not an epic (type: {task_type})"
                        )));
                    }
                    None => return Err(StoreError::TaskNotFound(epic_id.to_string())),
                }
            }

            Self::add_with_conn(&tx, &task, created_by)?;
            for blocker_id in blocked_by
                .iter()
                .map(|id| id.trim())
                .filter(|id| !id.is_empty())
            {
                Self::add_dependency_with_conn(
                    &tx,
                    &Dependency {
                        from_id: task.id.clone(),
                        to_id: blocker_id.to_string(),
                        dep_type: DependencyType::Blocks,
                        created_at: now,
                        created_by: created_by.map(ToString::to_string),
                    },
                    false,
                )?;
            }
            if let Some(epic_id) = epic_id {
                Self::add_dependency_with_conn(
                    &tx,
                    &Dependency {
                        from_id: task.id.clone(),
                        to_id: epic_id.to_string(),
                        dep_type: DependencyType::ParentChild,
                        created_at: now,
                        created_by: created_by.map(ToString::to_string),
                    },
                    false,
                )?;
            }
            if let Some(receipt_id) = receipt_id {
                Self::record_mutation_receipt_with_conn(&tx, receipt_id, &task.id)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// cas-50b2: mint or append the cycle of a non-terminal task's anchor.
    fn mint_cycle_with_conn(
        conn: &Connection,
        task: &Task,
        deliverables: &TaskDeliverables,
        project: &str,
        replicated: bool,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let Some(anchor) = deliverables.factory_branch_anchor.as_deref().filter(|tip| !tip.trim().is_empty()) else {
            return Ok(());
        };
        if task.is_terminal() {
            return Ok(());
        }
        crate::delivery_cycle::mint_or_append_with_conn(
            conn,
            &crate::delivery_cycle::AnchorWrite {
                project,
                task_id: &task.id,
                anchor,
                counter: crate::delivery_cycle::row_counter(deliverables),
                start_base: deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str()),
                replicated,
            },
            now,
        )?;
        Ok(())
    }

    fn add_with_conn(conn: &Connection, task: &Task, event_session_id: Option<&str>) -> Result<()> {
        let safe_notes = crate::task_note_markers::neutralize_new_markers(&task.notes, None);
        conn.execute(
            "INSERT INTO tasks (id, title, description, design, acceptance_criteria, notes,
             status, priority, task_type, assignee, labels, created_at, updated_at,
             closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
             pending_verification, pending_worktree_merge, epic_verification_owner, team_id, deliverables, demo_statement, execution_note, share, depth, terminal_outcome, origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35)",
            params![
                task.id,
                task.title,
                task.description,
                task.design,
                task.acceptance_criteria,
                safe_notes.as_ref(),
                task.status.to_string(),
                task.priority.0,
                task.task_type.to_string(),
                task.assignee,
                Self::labels_to_string(&task.labels),
                task.created_at.to_rfc3339(),
                task.updated_at.to_rfc3339(),
                task.closed_at.map(|t| t.to_rfc3339()),
                task.close_reason,
                task.external_ref,
                task.content_hash,
                task.branch,
                task.worktree_id,
                if task.pending_verification { 1 } else { 0 },
                if task.pending_worktree_merge { 1 } else { 0 },
                task.epic_verification_owner,
                task.team_id,
                Self::deliverables_to_string(&task.deliverables),
                task.demo_statement,
                task.execution_note,
                task.share.as_ref().map(|s| s.to_string()),
                task.depth.to_string(),
                Self::terminal_outcome_to_string(&task.terminal_outcome),
                task.origin_project,
                task.delivery_mode.to_string(),
                Self::risks_to_string(&task.risk),
                Self::proof_targets_to_string(&task.proof_targets),
                task.door.map(|door| door.to_string()),
                task.review_dispatch_id,
            ],
        )?;
        // cas-50b2: a create that carries an anchor (local or a synced
        // insert) mints its cycle, numbered by the row's replicated counter.
        Self::mint_cycle_with_conn(
            conn, task, &task.deliverables, task.origin_project.as_deref().unwrap_or_default(), false, task.created_at,
        )?;

        // Record event for sidecar activity feed
        let event = Event::new(
            EventType::TaskCreated,
            EventEntityType::Task,
            &task.id,
            format!("Task created: {}", task.title),
        );
        let event = match event_session_id.filter(|session_id| !session_id.trim().is_empty()) {
            Some(session_id) => event.with_session(session_id),
            None => event,
        };
        let _ = record_event_with_conn(conn, &event);

        Ok(())
    }

    fn add_dependency_with_conn(
        conn: &Connection,
        dep: &Dependency,
        check_cycle: bool,
    ) -> Result<()> {
        Self::validate_task_exists_with_conn(conn, &dep.from_id)?;
        Self::validate_task_exists_with_conn(conn, &dep.to_id)?;

        // Cycle checks only apply to "blocks" edges.
        // Uses a single recursive CTE instead of iterative BFS with N queries.
        if check_cycle && dep.dep_type == DependencyType::Blocks {
            let would_cycle: bool = conn.query_row(
                "WITH RECURSIVE reachable(node) AS (
                         SELECT ?1
                         UNION
                         SELECT d.to_id FROM dependencies d
                         JOIN reachable r ON d.from_id = r.node
                         WHERE d.dep_type = 'blocks'
                     )
                     SELECT COUNT(*) FROM reachable WHERE node = ?2",
                params![&dep.to_id, &dep.from_id],
                |row| Ok(row.get::<_, i64>(0)? > 0),
            )?;

            if would_cycle {
                return Err(StoreError::Parse(format!(
                    "adding dependency {} -> {} would create a cycle",
                    dep.from_id, dep.to_id
                )));
            }
        }

        conn.execute(
            "INSERT OR REPLACE INTO dependencies (from_id, to_id, dep_type, created_at, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                dep.from_id,
                dep.to_id,
                dep.dep_type.to_string(),
                dep.created_at.to_rfc3339(),
                dep.created_by,
            ],
        )?;
        Ok(())
    }

    /// Every task's header plus its parent-child dependencies and the ids of
    /// tasks whose explicit `requires-start` prerequisites are not yet
    /// terminal, all read under one lock hold so a task and its epic link are
    /// never seen out of step (panel flicker).
    ///
    /// The body text (description, design, acceptance criteria, notes, demo
    /// statement and close reason) is left empty. The factory director reads
    /// this every refresh, and on a long-lived store notes alone run to
    /// ~100 MB; reading them held the shared connection for 1-2 s a pass
    /// (cas-5461). Read a task's body with `get`.
    ///
    /// A repeat read on the same store takes from the `tasks` table only the rows
    /// whose trigger-kept mutation revision moved since the last one (cas-ddbe);
    /// the rest come from the headers read before. In a live factory a few tasks
    /// change between two refreshes out of thousands, so this replaced reading and
    /// parsing every row each time. A store whose revisions cannot be read, and a
    /// row with none, are read in full as before.
    ///
    /// A finished task that is not an epic also drops its deliverables (cas-ddbe):
    /// parsing them for every closed row on every refresh dominated the read, and
    /// the board reads from them only whether the task closed as evidence-only or
    /// a negative result, so a row naming neither carries none.
    ///
    /// The prerequisite predicate matches `list_ready` and the `start` gate:
    /// a prerequisite resolves only once it is `closed` or `cancelled`.
    pub fn list_heads_with_parent_deps_and_start_gates(
        &self,
    ) -> Result<(Vec<Task>, Vec<Dependency>, HashSet<String>)> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        // One read transaction: the task rows, their links and the start gates
        // are one snapshot even while another process writes.
        let tx = conn.unchecked_transaction()?;
        let tasks = self.read_task_heads(&tx)?;

        let deps = {
            let dep_type_str = DependencyType::ParentChild.to_string();
            let mut stmt = conn.prepare_cached(
                "SELECT from_id, to_id, dep_type, created_at, created_by
                 FROM dependencies WHERE dep_type = ? ORDER BY created_at DESC",
            )?;
            stmt.query_map(params![dep_type_str], Self::dep_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };

        let start_gated = {
            let mut stmt = conn.prepare_cached(
                "SELECT DISTINCT d.from_id
                 FROM dependencies d
                 JOIN tasks prerequisite ON d.to_id = prerequisite.id
                 WHERE d.dep_type = 'requires-start'
                 AND prerequisite.status NOT IN ('closed', 'cancelled')",
            )?;
            stmt.query_map([], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<HashSet<_>, _>>()?
        };
        tx.commit()?;

        Ok((tasks, deps, start_gated))
    }

    /// Every task header, ordered by priority then newest first. Only rows
    /// whose mutation revision moved since the last read are taken from the
    /// `tasks` table; a store whose revisions cannot be read reads them all.
    fn read_task_heads(&self, conn: &Connection) -> Result<Vec<Task>> {
        let current: Option<Vec<(String, Option<i64>)>> = conn
            .prepare_cached(
                "SELECT t.id, r.revision FROM tasks t
                 LEFT JOIN task_mutation_revisions r ON r.entity_id = t.id",
            )
            .and_then(|mut stmt| {
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()
            })
            .ok();
        let mut cache = self.heads_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(current) = current else {
            cache.clear();
            let mut stmt = conn.prepare_cached(&format!("{TASK_HEADS_SELECT} ORDER BY priority, created_at DESC"))?;
            let tasks = stmt
                .query_map([], Self::task_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            self.heads_rows_read.store(tasks.len(), Ordering::Relaxed);
            return Ok(tasks);
        };
        let stale: Vec<&str> = current
            .iter()
            .filter(|(id, revision)| match (revision, cache.get(id)) {
                (Some(revision), Some((cached, _))) => revision != cached,
                _ => true,
            })
            .map(|(id, _)| id.as_str())
            .collect();
        let mut fresh = HashMap::with_capacity(stale.len());
        for chunk in stale.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = conn.prepare_cached(&format!("{TASK_HEADS_SELECT} WHERE id IN ({marks})"))?;
            for task in stmt.query_map(rusqlite::params_from_iter(chunk.iter()), Self::task_from_row)? {
                let task = task?;
                fresh.insert(task.id.clone(), task);
            }
        }
        self.heads_rows_read.store(fresh.len(), Ordering::Relaxed);
        let mut kept = HashMap::with_capacity(current.len());
        let mut tasks = Vec::with_capacity(current.len());
        for (id, revision) in &current {
            let entry = match (fresh.remove(id), cache.remove(id)) {
                (Some(task), _) => Some((revision.unwrap_or(0), task)),
                (None, cached) => cached,
            };
            let Some((cached_revision, task)) = entry else { continue };
            tasks.push(task.clone());
            // A row without a revision is never kept, so it is read again next time.
            if revision.is_some() {
                kept.insert(id.clone(), (cached_revision, task));
            }
        }
        *cache = kept;
        drop(cache);
        tasks.sort_by(|a, b| {
            a.priority.0
                .cmp(&b.priority.0)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(tasks)
    }

    /// How many task rows the last heads read took from the `tasks` table.
    pub fn last_heads_rows_read(&self) -> usize {
        self.heads_rows_read.load(Ordering::Relaxed)
    }
}

/// Clear the pending_verification flag on a task using an existing connection.
///
/// For use in cross-store transactions (e.g., atomic unjail where verification
/// record and flag clear must happen in the same transaction).
pub fn clear_pending_verification_with_conn(conn: &Connection, task_id: &str) -> Result<()> {
    let now = Utc::now();
    let rows = conn.execute(
        "UPDATE tasks SET pending_verification = 0, updated_at = ?1 WHERE id = ?2 AND pending_verification = 1",
        params![now.to_rfc3339(), task_id],
    )?;
    if rows == 0 {
        // Either task doesn't exist or flag was already cleared (idempotent)
        let exists: bool = conn
            .query_row("SELECT 1 FROM tasks WHERE id = ?", params![task_id], |_| {
                Ok(true)
            })
            .optional()?
            .unwrap_or(false);
        if !exists {
            return Err(StoreError::TaskNotFound(task_id.to_string()));
        }
    }
    Ok(())
}

/// A database file (device, inode) at one `PRAGMA schema_version`. Init has
/// nothing left to do for a state it already finished in this process: any
/// DDL, from this process or another, bumps the version, and a replaced file
/// has a new inode (cas-7678).
type SchemaState = (u64, u64, i64);

fn initialized_schemas() -> &'static Mutex<HashSet<SchemaState>> {
    static DONE: std::sync::OnceLock<Mutex<HashSet<SchemaState>>> = std::sync::OnceLock::new();
    DONE.get_or_init(|| Mutex::new(HashSet::new()))
}

#[cfg(unix)]
fn schema_state(conn: &Connection) -> Option<SchemaState> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(conn.path().filter(|path| !path.is_empty())?).ok()?;
    let version = conn.query_row("PRAGMA schema_version", [], |row| row.get(0)).ok()?;
    Some((metadata.dev(), metadata.ino(), version))
}

#[cfg(not(unix))]
fn schema_state(_conn: &Connection) -> Option<SchemaState> {
    None
}

/// Test hook: how many times `init` ran its schema DDL per database file.
#[cfg(test)]
pub(crate) fn schema_init_runs(db_path: &Path) -> u32 {
    let key = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    *schema_init_counts().lock().unwrap().get(&key).unwrap_or(&0)
}

#[cfg(test)]
fn schema_init_counts() -> &'static Mutex<HashMap<std::path::PathBuf, u32>> {
    static RUNS: std::sync::OnceLock<Mutex<HashMap<std::path::PathBuf, u32>>> = std::sync::OnceLock::new();
    RUNS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
fn note_schema_init_run(conn: &Connection) {
    if let Some(path) = conn.path().filter(|path| !path.is_empty()) {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
        *schema_init_counts().lock().unwrap().entry(key).or_default() += 1;
    }
}

impl TaskStore for SqliteTaskStore {
    fn init(&self) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            // cas-7678: uncached opens run this many times a second under the
            // shared connection. The DDL runs once per schema state; the two
            // legacy-row checks below stay on every open and use indexes.
            let ready = schema_state(&conn).is_some_and(|state| {
                initialized_schemas()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .contains(&state)
            });
            if !ready {
                #[cfg(test)]
                note_schema_init_run(&conn);
                // cas-0e57: the DDL is read-only once every object exists.
                conn.execute_batch(&TASK_SCHEMA_DDL)?;
                // `task_leases` is owned by the agent lifecycle (`AGENT_SCHEMA`), but
                // `SqliteTaskStore::delete` issues `DELETE FROM task_leases WHERE
                // task_id = ?` for cleanup. To keep the task store usable without
                // requiring callers to also have constructed `SqliteAgentStore`,
                // we run the agent schema here too. The full AGENT_SCHEMA is the
                // single source of truth — running it from both store inits is
                // idempotent (`CREATE TABLE IF NOT EXISTS`). See cas-bdb9
                // fix-round-1 P1 for why a duplicated slim definition is dangerous.
                conn.execute_batch(crate::AGENT_SCHEMA)?;
                conn.execute_batch(crate::DELIVERY_CYCLE_SCHEMA)?;
                if let Some(state) = schema_state(&conn) {
                    initialized_schemas()
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(state);
                }
            }
            // cas-50b2: anchor writes mint cycles inside task transactions;
            // the backfill is read-only once every open anchored task has one.
            crate::delivery_cycle::backfill_with_conn(&conn, self.origin_project.as_deref())?;
            // cas-0e57: the revision backfill is a write and takes the write
            // lock even when it inserts nothing. Run it only when a task lacks
            // its row.
            let missing_revision: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks t WHERE NOT EXISTS (
                     SELECT 1 FROM task_mutation_revisions r WHERE r.entity_id = t.id))",
                [],
                |row| row.get(0),
            )?;
            if missing_revision {
                conn.execute_batch(TASK_REVISION_BACKFILL)?;
            }
            Ok(())
        })
    }

    fn project_id(&self) -> Option<&str> {
        self.origin_project.as_deref()
    }

    fn generate_id(&self) -> Result<String> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        crate::hash_id::generate_hash_id(&conn, crate::hash_id::IdKind::Task)
    }

    fn add(&self, task: &Task) -> Result<()> {
        let task = self.task_with_default_origin(task);
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            Self::add_with_conn(&tx, &task, None)?;
            crate::shared_db::before_commit(&self.commit_step, &tx, &task.id)?;
            tx.commit()?;
            Ok(())
        })
    }

    fn add_with_mutation_receipt(&self, task: &Task, receipt_id: &str) -> Result<()> {
        let task = self.task_with_default_origin(task);
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;
            Self::add_with_conn(&tx, &task, None)?;
            Self::record_mutation_receipt_with_conn(&tx, receipt_id, &task.id)?;
            tx.commit()?;
            Ok(())
        })
    }

    fn create_atomic(
        &self,
        task: &Task,
        blocked_by: &[String],
        epic_id: Option<&str>,
        created_by: Option<&str>,
    ) -> Result<()> {
        self.create_atomic_with_optional_receipt(task, blocked_by, epic_id, created_by, None)
    }

    fn create_atomic_with_mutation_receipt(
        &self,
        task: &Task,
        blocked_by: &[String],
        epic_id: Option<&str>,
        created_by: Option<&str>,
        receipt_id: &str,
    ) -> Result<()> {
        self.create_atomic_with_optional_receipt(
            task,
            blocked_by,
            epic_id,
            created_by,
            Some(receipt_id),
        )
    }

    fn get(&self, id: &str) -> Result<Task> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        conn.query_row(
            "SELECT id, title, description, design, acceptance_criteria, notes,
             status, priority, task_type, assignee, labels, created_at, updated_at,
             closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
             pending_verification, pending_worktree_merge, epic_verification_owner, team_id, deliverables, demo_statement, execution_note, share, depth, terminal_outcome, origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id
             FROM tasks WHERE id = ?",
            params![id],
            Self::task_from_row,
        )
        .optional()?
        .ok_or_else(|| StoreError::TaskNotFound(id.to_string()))
    }

    fn get_execution_state(&self, task_id: &str) -> Result<Option<Value>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let encoded: Option<String> = conn
            .query_row(
                "SELECT state FROM task_execution_states WHERE task_id = ?",
                params![task_id],
                |row| row.get(0),
            )
            .optional()?;
        encoded
            .map(|encoded| {
                let state: Value = serde_json::from_str(&encoded)?;
                cas_types::validate_task_execution_state(&state)
                    .map_err(StoreError::Parse)
                    .map(|()| state)
            })
            .transpose()
    }

    fn patch_execution_state(&self, task_id: &str, patch: &Value) -> Result<Value> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            Self::validate_task_exists_with_conn(&conn, task_id)?;

            let current = conn
                .query_row(
                    "SELECT state FROM task_execution_states WHERE task_id = ?",
                    params![task_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|encoded| serde_json::from_str::<Value>(&encoded))
                .transpose()?;
            let current = current.unwrap_or_else(|| Value::Object(Default::default()));
            let next = cas_types::merge_task_execution_state_patch(&current, patch)
                .map_err(StoreError::Parse)?;
            let now = Utc::now().to_rfc3339();
            if next.as_object().is_some_and(|object| object.is_empty()) {
                conn.execute(
                    "DELETE FROM task_execution_states WHERE task_id = ?",
                    params![task_id],
                )?;
            } else {
                let encoded = serde_json::to_string(&next)?;
                conn.execute(
                    "INSERT INTO task_execution_states (task_id, state, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(task_id) DO UPDATE SET state = excluded.state,
                     updated_at = excluded.updated_at",
                    params![task_id, encoded, now],
                )?;
            }
            Ok(next)
        })
    }

    fn update(&self, task: &Task) -> Result<DateTime<Utc>> {
        self.update_with_mutation_receipt(task, "")
    }

    fn record_mutation_receipt(&self, task_id: &str, receipt_id: &str) -> Result<()> {
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            Self::record_mutation_receipt_with_conn(tx, receipt_id, task_id)
        })
    }

    fn update_with_mutation_receipt(&self, task: &Task, receipt_id: &str) -> Result<DateTime<Utc>> {
        self.update_checked(task, receipt_id, None, false, None)?
            .ok_or_else(|| StoreError::Other("unconditional task update was refused".to_string()))
    }

    fn update_if_current_with_mutation_receipt(
        &self,
        task: &Task,
        expected: &Task,
        receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        self.update_checked(task, receipt_id, Some(expected), false, None)?
            .ok_or_else(|| StoreError::Other(format!(
                "task changed since close snapshot for {}; park refused (request_changes or another task update may have won). Reload the task before retrying close",
                task.id
            )))
    }

    fn update_if_current_guarded_with_mutation_receipt(
        &self,
        task: &Task,
        expected: &Task,
        receipt_id: &str,
        guard: &crate::WriteGuard<'_>,
    ) -> Result<DateTime<Utc>> {
        self.update_checked(task, receipt_id, Some(expected), false, Some(guard))?
            .ok_or_else(|| StoreError::Other(format!(
                "task changed since close snapshot for {}; park refused (request_changes or another task update may have won). Reload the task before retrying close",
                task.id
            )))
    }

    fn update_from_sync(&self, task: &Task, expected: &Task) -> Result<Option<DateTime<Utc>>> {
        self.update_checked(task, "", Some(expected), true, None)
    }

    fn append_synced_note(&self, task_id: &str, formatted_note: &str) -> Result<()> {
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            Self::append_note_on(tx, task_id, formatted_note, true, true).map(drop)
        })
    }

    fn with_commit_step(&self, db: &Path, step: crate::CommitStep) -> Option<Box<dyn TaskStore>> {
        crate::shared_db::is_open_on(&self.conn, db).then(|| {
            Box::new(Self {
                origin_project: self.origin_project.clone(),
                commit_step: Some(step),
                ..Self::with_connection(Arc::clone(&self.conn))
            }) as Box<dyn TaskStore>
        })
    }

    fn append_note(&self, task_id: &str, formatted_note: &str) -> Result<DateTime<Utc>> {
        self.append_note_with_mutation_receipt(task_id, formatted_note, "")
    }

    fn append_trusted_note(&self, task_id: &str, formatted_note: &str) -> Result<DateTime<Utc>> {
        self.append_note_inner(task_id, formatted_note, "", true)
    }

    fn append_trusted_note_with_mutation_receipt(
        &self,
        task_id: &str,
        formatted_note: &str,
        receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        self.append_note_inner(task_id, formatted_note, receipt_id, true)
    }

    fn record_merge_admission(
        &self,
        task_id: &str,
        merge_commit: &str,
        admission: cas_types::MergeCiAdmission,
    ) -> Result<bool> {
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            let now = Utc::now();
            let rows = tx.execute(
                "UPDATE tasks
                 SET deliverables = json_set(deliverables, '$.green_merge_commit', ?1,
                                             '$.merge_ci_admission', ?5),
                     updated_at = ?2
                 WHERE id = ?3
                   AND status = ?4
                   AND json_valid(deliverables)
                   AND json_type(deliverables) = 'object'
                   AND COALESCE(json_extract(deliverables, '$.merge_conflicted'), 0) = 0",
                params![
                    merge_commit,
                    now.to_rfc3339(),
                    task_id,
                    TaskStatus::AwaitingMerge.to_string(),
                    admission.as_str(),
                ],
            )?;
            if rows == 1 {
                crate::prompt_queue_store::digest_merged_readiness(tx, task_id)?;
                if !crate::delivery_store::delivery_owns_task_lifecycle(tx, task_id)? {
                    record_delivery_reason_with_conn(
                        tx, task_id, &DeliveryReason::Merged, Some(merge_commit), "cassy", now,
                    )?;
                }
            }
            Ok(rows == 1)
        })
    }

    fn append_note_with_mutation_receipt(
        &self,
        task_id: &str,
        formatted_note: &str,
        receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        self.append_note_inner(task_id, formatted_note, receipt_id, false)
    }

    fn delete(&self, id: &str) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let tx = crate::shared_db::ImmediateTx::new(&conn)?;

            // Get task title before deleting for event summary
            let title: Option<String> = tx
                .query_row("SELECT title FROM tasks WHERE id = ?", params![id], |row| {
                    row.get(0)
                })
                .optional()?;

            // Delete associated dependencies first
            tx.execute(
                "DELETE FROM dependencies WHERE from_id = ? OR to_id = ?",
                params![id, id],
            )?;
            // Delete associated task leases
            tx.execute("DELETE FROM task_leases WHERE task_id = ?", params![id])?;
            // Delete the optional machine resume state explicitly so this
            // remains correct on databases that do not enable FK cascades.
            tx.execute(
                "DELETE FROM task_execution_states WHERE task_id = ?",
                params![id],
            )?;
            let rows = tx.execute("DELETE FROM tasks WHERE id = ?", params![id])?;
            if rows == 0 {
                return Err(StoreError::TaskNotFound(id.to_string()));
            }

            // Record event for sidecar activity feed
            if let Some(title) = title {
                let event = Event::new(
                    EventType::TaskDeleted,
                    EventEntityType::Task,
                    id,
                    format!("Task deleted: {title}"),
                );
                let _ = record_event_with_conn(&tx, &event);
            }

            tx.commit()?;
            Ok(())
        }) // with_write_retry
    }

    fn list(&self, status: Option<TaskStatus>) -> Result<Vec<Task>> {
        self.read_task_list(status, false)
    }

    fn ids_by_assignees_and_statuses(
        &self,
        assignees: &[&str],
        statuses: &[TaskStatus],
    ) -> Result<Vec<String>> {
        if assignees.is_empty() || statuses.is_empty() {
            return Ok(Vec::new());
        }
        let assignees = serde_json::to_string(assignees)?;
        let statuses =
            serde_json::to_string(&statuses.iter().map(ToString::to_string).collect::<Vec<_>>())?;
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM tasks
             WHERE assignee COLLATE NOCASE IN (SELECT value FROM json_each(?1))
               AND status IN (SELECT value FROM json_each(?2))
             ORDER BY priority, created_at DESC",
        )?;
        Ok(stmt
            .query_map(params![assignees, statuses], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Find one recorded epic lane, preferring a live owner over historical
    /// terminal rows. Spawn does not decode the project's whole task backlog.
    fn epic_for_branch_excluding(&self, branch: &str, excluded: &[String]) -> Result<Option<Task>> {
        let excluded = serde_json::to_string(excluded)?;
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, title, description, design, acceptance_criteria, notes,
             status, priority, task_type, assignee, labels, created_at, updated_at,
             closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
             pending_verification, pending_worktree_merge, epic_verification_owner, team_id,
             deliverables, demo_statement, execution_note, share, depth, terminal_outcome,
             origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id
             FROM tasks WHERE branch = ? AND task_type = 'epic'
               AND id NOT IN (SELECT value FROM json_each(?))
             ORDER BY CASE WHEN status IN ('closed', 'cancelled') THEN 1 ELSE 0 END,
                      updated_at DESC, id LIMIT 1",
        )?;
        Ok(stmt
            .query_row(params![branch, excluded], Self::task_from_row)
            .optional()?)
    }

    fn list_ready(&self) -> Result<Vec<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        if crate::project_hold::held_on_connection(&conn) { return Ok(Vec::new()); }

        // Ready = open tasks, plus tasks projected Blocked by an open `blocks`
        // edge because those remain startable for parallel preparation. An
        // explicit `requires-start` edge is still a hard start gate, and a
        // Fixy Draft hold keeps a task out whatever its edges say.
        let mut stmt = conn.prepare_cached(
            "SELECT t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM tasks t
             WHERE (t.status = 'open' OR (t.status = 'blocked' AND EXISTS (
                 SELECT 1 FROM dependencies d
                 JOIN tasks blocker ON d.to_id = blocker.id
                 WHERE d.from_id = t.id
                 AND d.dep_type = 'blocks'
                 AND blocker.status NOT IN ('closed', 'cancelled')
             )))
             AND NOT EXISTS (
                 SELECT 1 FROM dependencies d
                 JOIN tasks prerequisite ON d.to_id = prerequisite.id
                 WHERE d.from_id = t.id
                 AND d.dep_type = 'requires-start'
                 AND prerequisite.status NOT IN ('closed', 'cancelled')
             )
             AND NOT EXISTS (
                 SELECT 1 FROM external_task_dependencies external
                 WHERE external.origin_task_id = t.id
                 AND external.resolution_state != 'resolved'
                 AND external.suppressed_at IS NULL
             )
             AND NOT EXISTS (SELECT 1 FROM json_each(t.labels) WHERE value = ?1)
             ORDER BY t.priority, t.created_at DESC",
        )?;

        let tasks = stmt
            .query_map([FIXY_DRAFT_HOLD], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(tasks)
    }

    fn list_blocked(&self) -> Result<Vec<(Task, Vec<Task>)>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        // Fetch blocked tasks
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM tasks t
             WHERE t.status NOT IN ('closed', 'cancelled')
             AND (
                 EXISTS (
                     SELECT 1 FROM dependencies d
                     JOIN tasks blocker ON d.to_id = blocker.id
                     WHERE d.from_id = t.id AND d.dep_type = 'blocks'
                     AND blocker.status NOT IN ('closed', 'cancelled')
                 )
                 OR EXISTS (
                     SELECT 1 FROM external_task_dependencies external
                     WHERE external.origin_task_id = t.id
                     AND external.resolution_state != 'resolved'
                     AND external.suppressed_at IS NULL
                 )
             )
             ORDER BY t.priority, t.created_at DESC",
        )?;

        let blocked_tasks: Vec<Task> = stmt
            .query_map([], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        if blocked_tasks.is_empty() {
            return Ok(Vec::new());
        }

        // Batch-fetch all blockers for all blocked tasks in a single query
        let task_ids: Vec<&str> = blocked_tasks.iter().map(|t| t.id.as_str()).collect();
        let placeholders: String = task_ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT d.from_id,
             t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM dependencies d
             JOIN tasks t ON d.to_id = t.id
             WHERE d.from_id IN ({placeholders})
             AND d.dep_type = 'blocks'
             AND t.status NOT IN ('closed', 'cancelled')"
        );

        let mut blocker_stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::types::ToSql> = task_ids
            .iter()
            .map(|id| id as &dyn rusqlite::types::ToSql)
            .collect();
        let rows = blocker_stmt.query_map(params.as_slice(), |row| {
            let from_id: String = row.get(0)?;
            // task_from_row expects columns starting at index 0, but here they start at 1
            let task = Task {
                id: row.get(1)?,
                scope: Scope::Project,
                title: row.get(2)?,
                description: row.get::<_, String>(3)?,
                design: row.get::<_, String>(4)?,
                acceptance_criteria: row.get::<_, String>(5)?,
                notes: row.get::<_, String>(6)?,
                status: row.get::<_, String>(7)?.parse().unwrap_or(TaskStatus::Open),
                priority: Priority(row.get::<_, i32>(8)?),
                task_type: row.get::<_, String>(9)?.parse().unwrap_or(TaskType::Task),
                risk: Self::parse_risks(row.get(32)?),
                door: row
                    .get::<_, Option<String>>(34)?
                    .and_then(|value| value.parse().ok()),
                proof_targets: Self::parse_proof_targets(row.get(33)?),
                review_dispatch_id: row.get(35)?,
                assignee: row.get(10)?,
                labels: Self::parse_labels(&row.get::<_, String>(11)?),
                created_at: Self::parse_datetime(&row.get::<_, String>(12)?)
                    .unwrap_or_else(Utc::now),
                updated_at: Self::parse_datetime(&row.get::<_, String>(13)?)
                    .unwrap_or_else(Utc::now),
                closed_at: row
                    .get::<_, Option<String>>(14)?
                    .and_then(|s| Self::parse_datetime(&s)),
                close_reason: row.get(15)?,
                external_ref: row.get(16)?,
                content_hash: row.get(17)?,
                branch: row.get(18)?,
                worktree_id: row.get(19)?,
                pending_verification: row.get::<_, i32>(20).unwrap_or(0) == 1,
                pending_worktree_merge: row.get::<_, i32>(21).unwrap_or(0) == 1,
                epic_verification_owner: row.get(22)?,
                team_id: row.get(23)?,
                deliverables: Self::parse_deliverables(&row.get::<_, String>(24)?),
                demo_statement: row.get::<_, String>(25)?,
                execution_note: row.get::<_, Option<String>>(26)?,
                share: row
                    .get::<_, Option<String>>(27)?
                    .as_deref()
                    .and_then(|s| s.parse().ok()),
                depth: row
                    .get::<_, Option<String>>(28)?
                    .as_deref()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default(),
                terminal_outcome: Self::parse_terminal_outcome(row.get(29)?),
                origin_project: row.get(30)?,
                delivery_mode: row
                    .get::<_, Option<String>>(31)?
                    .as_deref()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_default(),
            };
            Ok((from_id, task))
        })?;

        // Group blockers by blocked task id
        let mut blockers_map: std::collections::HashMap<String, Vec<Task>> =
            std::collections::HashMap::new();
        for row in rows {
            let (from_id, blocker) = row?;
            blockers_map.entry(from_id).or_default().push(blocker);
        }

        let result = blocked_tasks
            .into_iter()
            .map(|task| {
                let blockers = blockers_map.remove(&task.id).unwrap_or_default();
                (task, blockers)
            })
            .collect();

        Ok(result)
    }

    fn list_pending_verification(&self) -> Result<Vec<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, title, description, design, acceptance_criteria, notes,
             status, priority, task_type, assignee, labels, created_at, updated_at,
             closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
             pending_verification, pending_worktree_merge, epic_verification_owner, team_id, deliverables, demo_statement, execution_note, share, depth, terminal_outcome, origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id
             FROM tasks WHERE pending_verification = 1",
        )?;
        let tasks = stmt
            .query_map([], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(tasks)
    }

    fn list_pending_worktree_merge(&self) -> Result<Vec<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, title, description, design, acceptance_criteria, notes,
             status, priority, task_type, assignee, labels, created_at, updated_at,
             closed_at, close_reason, external_ref, content_hash, branch, worktree_id,
             pending_verification, pending_worktree_merge, epic_verification_owner, team_id, deliverables, demo_statement, execution_note, share, depth, terminal_outcome, origin_project, delivery_mode, risk, proof_targets, door, review_dispatch_id
             FROM tasks WHERE pending_worktree_merge = 1",
        )?;
        let tasks = stmt
            .query_map([], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(tasks)
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }

    // Dependency operations

    // Dependency writes retry a busy database like every other task write
    // (cas-d5c8, GH #921): one busy_timeout window is not enough under a
    // fleet plus build load.
    fn add_dependency(&self, dep: &Dependency) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            Self::add_dependency_with_conn(&conn, dep, true)
        })
    }

    fn remove_dependency(&self, from_id: &str, to_id: &str) -> Result<()> {
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            conn.execute(
                "DELETE FROM dependencies WHERE from_id = ? AND to_id = ?",
                params![from_id, to_id],
            )?;
            Ok(())
        })
    }

    fn remove_dependency_of_type(
        &self,
        from_id: &str,
        to_id: &str,
        dep_type: DependencyType,
    ) -> Result<bool> {
        let dep_type_str = dep_type.to_string();
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            let rows_deleted = conn.execute(
                "DELETE FROM dependencies WHERE from_id = ? AND to_id = ? AND dep_type = ?",
                params![from_id, to_id, dep_type_str],
            )?;
            Ok(rows_deleted > 0)
        })
    }

    fn remove_dependency_deleted_at(
        &self,
        from_id: &str,
        to_id: &str,
        dep_type: DependencyType,
        deleted_at: DateTime<Utc>,
    ) -> Result<DependencyRemoval> {
        let dep_type = dep_type.to_string();
        crate::shared_db::with_immediate_write_txn_pooled(&self.conn, |tx| {
            let edge = tx
                .query_row(
                    "SELECT from_id, to_id, dep_type, created_at, created_by
                     FROM dependencies WHERE from_id = ? AND to_id = ? AND dep_type = ?",
                    params![from_id, to_id, dep_type],
                    Self::dep_from_row,
                )
                .optional()?;
            match edge {
                None => Ok(DependencyRemoval::Absent),
                Some(edge) if edge.created_at > deleted_at => Ok(DependencyRemoval::KeptNewer),
                Some(_) => {
                    tx.execute(
                        "DELETE FROM dependencies WHERE from_id = ? AND to_id = ? AND dep_type = ?",
                        params![from_id, to_id, dep_type],
                    )?;
                    Ok(DependencyRemoval::Removed)
                }
            }
        })
    }

    fn get_dependencies(&self, task_id: &str) -> Result<Vec<Dependency>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT from_id, to_id, dep_type, created_at, created_by
             FROM dependencies WHERE from_id = ?",
        )?;

        let deps = stmt
            .query_map(params![task_id], Self::dep_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(deps)
    }

    fn get_dependents(&self, task_id: &str) -> Result<Vec<Dependency>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT from_id, to_id, dep_type, created_at, created_by
             FROM dependencies WHERE to_id = ?",
        )?;

        let deps = stmt
            .query_map(params![task_id], Self::dep_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(deps)
    }

    fn get_blockers(&self, task_id: &str) -> Result<Vec<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM tasks t
             JOIN dependencies d ON d.to_id = t.id
             WHERE d.from_id = ? AND d.dep_type = 'blocks' AND t.status NOT IN ('closed', 'cancelled')",
        )?;

        let tasks = stmt
            .query_map(params![task_id], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(tasks)
    }

    fn would_create_cycle(&self, from_id: &str, to_id: &str) -> Result<bool> {
        // Use recursive CTE to check if to_id can reach from_id through blocking deps
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let count: i64 = conn.query_row(
            "WITH RECURSIVE reachable(node) AS (
                 SELECT ?1
                 UNION
                 SELECT d.to_id FROM dependencies d
                 JOIN reachable r ON d.from_id = r.node
                 WHERE d.dep_type = 'blocks'
             )
             SELECT COUNT(*) FROM reachable WHERE node = ?2",
            params![to_id, from_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    fn list_dependencies(&self, dep_type: Option<DependencyType>) -> Result<Vec<Dependency>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let (sql, params): (&str, Vec<String>) = match dep_type {
            Some(t) => (
                "SELECT from_id, to_id, dep_type, created_at, created_by
                 FROM dependencies WHERE dep_type = ? ORDER BY created_at DESC",
                vec![t.to_string()],
            ),
            None => (
                "SELECT from_id, to_id, dep_type, created_at, created_by
                 FROM dependencies ORDER BY created_at DESC",
                vec![],
            ),
        };

        let mut stmt = conn.prepare_cached(sql)?;
        let deps = if params.is_empty() {
            stmt.query_map([], Self::dep_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![params[0]], Self::dep_from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };

        Ok(deps)
    }

    fn get_subtasks(&self, parent_id: &str) -> Result<Vec<Task>> {
        // ParentChild edges point from child to parent. Keep the current
        // parent on the outer side so a fresh store with no planner stats
        // can seek by parent and type instead of walking every edge of that type.
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "WITH RECURSIVE subtree(task_id) AS (
                 SELECT from_id FROM dependencies
                 WHERE to_id = ?1 AND dep_type = 'parent-child'
                 UNION
                 SELECT d.from_id FROM subtree s
                 CROSS JOIN dependencies d ON d.to_id = s.task_id
                 WHERE d.dep_type = 'parent-child'
             )
             SELECT t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM tasks t
             JOIN subtree s ON t.id = s.task_id",
        )?;

        let tasks = stmt
            .query_map(params![parent_id], Self::task_from_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(tasks)
    }

    fn get_sibling_notes(
        &self,
        epic_id: &str,
        exclude_task_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        // Get direct subtasks of the epic that have non-empty notes
        // excluding the specified task
        let mut stmt = conn.prepare_cached(
            "SELECT t.id, t.title, t.notes
             FROM tasks t
             JOIN dependencies d ON d.from_id = t.id
             WHERE d.to_id = ? AND d.dep_type = 'parent-child'
               AND t.id != ?
               AND t.notes IS NOT NULL AND t.notes != ''
             ORDER BY t.updated_at DESC
             LIMIT 10",
        )?;

        let results: Vec<(String, String, String)> = stmt
            .query_map(params![epic_id, exclude_task_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(results)
    }

    fn get_parent_epic(&self, task_id: &str) -> Result<Option<Task>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        // Find parent via ParentChild dependency where the parent is an epic
        let mut stmt = conn.prepare_cached(
            "SELECT t.id, t.title, t.description, t.design, t.acceptance_criteria, t.notes,
             t.status, t.priority, t.task_type, t.assignee, t.labels, t.created_at, t.updated_at,
             t.closed_at, t.close_reason, t.external_ref, t.content_hash, t.branch, t.worktree_id,
             t.pending_verification, t.pending_worktree_merge, t.epic_verification_owner, t.team_id, t.deliverables, t.demo_statement, t.execution_note, t.share, t.depth, t.terminal_outcome, t.origin_project, t.delivery_mode, t.risk, t.proof_targets, t.door, t.review_dispatch_id
             FROM tasks t
             JOIN dependencies d ON d.to_id = t.id
             WHERE d.from_id = ? AND d.dep_type = 'parent-child' AND t.task_type = 'epic'
             ORDER BY (t.status IN ('closed', 'cancelled')), d.created_at DESC, t.id ASC
             LIMIT 1",
        )?;

        let parent = stmt
            .query_map(params![task_id], Self::task_from_row)?
            .next()
            .transpose()?;

        Ok(parent)
    }
}

#[cfg(test)]
#[path = "task_store_tests/tests.rs"]
mod tests;
