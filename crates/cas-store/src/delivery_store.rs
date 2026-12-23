use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use cas_types::{
    VerificationDispatch, VerificationProofBoundary, WorkerCompletionReceipt,
    WorkerCompletionReceiptInput, WorkerDeliveryEvent, WorkerDeliveryState,
    WorkerDeliveryTransaction,
};

use crate::delivery_reasons::{
    DeliveryReason, note_delivery_reason_with_conn, record_delivery_event_reason,
    record_delivery_reason_with_conn,
};
use crate::error::StoreError;
use crate::Result;

pub const DELIVERY_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS worker_completion_receipts (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    worker_agent_id TEXT NOT NULL,
    worker_name TEXT NOT NULL,
    repo_selector TEXT NOT NULL,
    source_branch TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    merge_base_sha TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    target_sha TEXT NOT NULL,
    proof_reference TEXT NOT NULL,
    scope_summary TEXT NOT NULL,
    artifact_path TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_worker_completion_receipts_task
    ON worker_completion_receipts(task_id, created_at DESC);
CREATE TRIGGER IF NOT EXISTS worker_completion_receipts_immutable_update
BEFORE UPDATE ON worker_completion_receipts
BEGIN SELECT RAISE(ABORT, 'worker completion receipts are immutable'); END;
CREATE TRIGGER IF NOT EXISTS worker_completion_receipts_immutable_delete
BEFORE DELETE ON worker_completion_receipts
BEGIN SELECT RAISE(ABORT, 'worker completion receipts are immutable'); END;

CREATE TABLE IF NOT EXISTS worker_delivery_transactions (
    id TEXT PRIMARY KEY,
    receipt_id TEXT NOT NULL UNIQUE,
    task_id TEXT NOT NULL,
    state TEXT NOT NULL,
    supervisor_agent_id TEXT,
    verification_id TEXT,
    merge_commit_sha TEXT,
    last_error_code TEXT,
    last_error_detail TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(receipt_id) REFERENCES worker_completion_receipts(id)
);
CREATE INDEX IF NOT EXISTS idx_worker_delivery_transactions_task
    ON worker_delivery_transactions(task_id, created_at DESC);

CREATE TABLE IF NOT EXISTS worker_delivery_events (
    id TEXT PRIMARY KEY,
    transaction_id TEXT NOT NULL,
    state TEXT NOT NULL,
    actor_agent_id TEXT NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(transaction_id, state),
    FOREIGN KEY(transaction_id) REFERENCES worker_delivery_transactions(id)
);
CREATE TRIGGER IF NOT EXISTS worker_delivery_events_append_only_update
BEFORE UPDATE ON worker_delivery_events
BEGIN SELECT RAISE(ABORT, 'worker delivery events are append-only'); END;
CREATE TRIGGER IF NOT EXISTS worker_delivery_events_append_only_delete
BEFORE DELETE ON worker_delivery_events
BEGIN SELECT RAISE(ABORT, 'worker delivery events are append-only'); END;

-- A supervisor may merge a task before its worker submits a completion
-- receipt. Keep that Git fact distinct from worker-supplied proof: no synthetic
-- worker receipt or verifier verdict is manufactured by worktree_merge.
CREATE TABLE IF NOT EXISTS observed_delivery_merges (
    task_id TEXT NOT NULL,
    source_branch TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    source_commit_sha TEXT NOT NULL,
    merge_commit_sha TEXT NOT NULL,
    actor_agent_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, target_branch, source_commit_sha, merge_commit_sha)
);
CREATE INDEX IF NOT EXISTS idx_observed_delivery_merges_task
    ON observed_delivery_merges(task_id, created_at DESC);
CREATE TRIGGER IF NOT EXISTS observed_delivery_merges_immutable_update
BEFORE UPDATE ON observed_delivery_merges
BEGIN SELECT RAISE(ABORT, 'observed delivery merges are immutable'); END;
CREATE TRIGGER IF NOT EXISTS observed_delivery_merges_immutable_delete
BEFORE DELETE ON observed_delivery_merges
BEGIN SELECT RAISE(ABORT, 'observed delivery merges are immutable'); END;

-- Worktree merges are published before their durable observation is written.
-- Keep an idempotent intent first so a failed observation can be resumed after
-- origin already contains the parked source.
CREATE TABLE IF NOT EXISTS pending_observed_delivery_merges (
    task_id TEXT NOT NULL,
    source_branch TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    source_commit_sha TEXT NOT NULL,
    actor_agent_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(task_id, target_branch, source_commit_sha)
);
CREATE INDEX IF NOT EXISTS idx_pending_observed_delivery_merges_task
    ON pending_observed_delivery_merges(task_id, created_at DESC);
"#;

// These four synchronous operations run while worktree_merge owns the target
// lock. Bound schema installation, busy-handler waits and retry backoffs together
// to 2s per operation (at most 8s of observation contention per merge request),
// rather than allowing each write its own ~32s retry window. A caller can safely
// retry the exact intent/observation/clear after the foreign writer finishes.
const OBSERVED_MERGE_WAIT_BUDGET: Duration = Duration::from_secs(2);

#[cfg(test)]
thread_local! {
    static OBSERVED_MERGE_WAIT_BUDGET_OVERRIDE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn observed_merge_wait_budget() -> Duration {
    #[cfg(test)]
    if let Some(budget) = OBSERVED_MERGE_WAIT_BUDGET_OVERRIDE.with(std::cell::Cell::get) {
        return budget;
    }
    OBSERVED_MERGE_WAIT_BUDGET
}

/// Persist an authenticated worktree_merge observation after Git has advanced
/// the task's declared target. This is a delivery fact, not worker proof.
pub fn record_observed_delivery_merge(
    root: &Path,
    task_id: &str,
    source_branch: &str,
    target_branch: &str,
    source_commit_sha: &str,
    merge_commit_sha: &str,
    actor_agent_id: &str,
) -> Result<()> {
    if [
        task_id,
        source_branch,
        target_branch,
        source_commit_sha,
        merge_commit_sha,
        actor_agent_id,
    ]
        .iter()
        .any(|value| value.trim().is_empty())
    {
        return Err(StoreError::Parse(
            "observed merge requires complete task, branch, commit, and actor identity"
                .to_string(),
        ));
    }
    // The merge and push already happened when this observation is written.
    // Retry the whole one-statement write on SQLITE_BUSY; INSERT OR IGNORE
    // keeps a retry after an ambiguous completion idempotent.
    let _wait = crate::wait_budget::bound_waits_for(observed_merge_wait_budget());
    crate::shared_db::with_write_retry(|| {
        let conn = open(root)?;
        conn.execute(
            "INSERT OR IGNORE INTO observed_delivery_merges
             (task_id, source_branch, target_branch, source_commit_sha, merge_commit_sha, actor_agent_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                task_id,
                source_branch,
                target_branch,
                source_commit_sha,
                merge_commit_sha,
                actor_agent_id,
                Utc::now().to_rfc3339()
            ],
        )?;
        note_delivery_reason_with_conn(
            &conn, task_id, &DeliveryReason::Landed, Some(merge_commit_sha), actor_agent_id,
        );
        Ok(())
    })
}

/// One recorded worktree_merge into a target branch (cas-dcc9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedDeliveryMerge {
    pub task_id: String,
    pub source_branch: String,
    pub source_commit_sha: String,
    pub merge_commit_sha: String,
    pub created_at: DateTime<Utc>,
}

/// Every observed merge into `target_branch`, oldest first. The release train
/// reads these to find a child's merge and the train's first landing.
pub fn observed_delivery_merges_into(
    root: &Path,
    target_branch: &str,
) -> Result<Vec<ObservedDeliveryMerge>> {
    let conn = open(root)?;
    let mut statement = conn.prepare(
        "SELECT task_id, source_branch, source_commit_sha, merge_commit_sha, created_at
         FROM observed_delivery_merges WHERE target_branch = ?1 ORDER BY created_at, rowid",
    )?;
    let rows = statement.query_map(params![target_branch], |row| {
        Ok(ObservedDeliveryMerge {
            task_id: row.get(0)?,
            source_branch: row.get(1)?,
            source_commit_sha: row.get(2)?,
            merge_commit_sha: row.get(3)?,
            created_at: parse_time(row.get(4)?)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

/// Every observed merge into any target, oldest first: the ledger's record of
/// which deliveries actually landed and when (cas-3dd7).
pub fn observed_delivery_merges(root: &Path) -> Result<Vec<ObservedDeliveryMerge>> {
    let conn = open(root)?;
    observed_delivery_merges_with_conn(&conn)
}

/// Read merge history from an existing connection without initializing its schema.
pub fn observed_delivery_merges_with_conn(conn: &Connection) -> Result<Vec<ObservedDeliveryMerge>> {
    if !conn.table_exists(None, "observed_delivery_merges")? {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(
        "SELECT task_id, source_branch, source_commit_sha, merge_commit_sha, created_at
         FROM observed_delivery_merges ORDER BY created_at, rowid",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(ObservedDeliveryMerge {
            task_id: row.get(0)?,
            source_branch: row.get(1)?,
            source_commit_sha: row.get(2)?,
            merge_commit_sha: row.get(3)?,
            created_at: parse_time(row.get(4)?)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
}

/// Persist the recovery intent before a nontransactional Git merge starts.
/// If the later observation write fails after publication, worktree_merge can
/// distinguish its retry from an ordinary already-contained no-op.
pub fn record_pending_observed_delivery_merge(
    root: &Path,
    task_id: &str,
    source_branch: &str,
    target_branch: &str,
    source_commit_sha: &str,
    actor_agent_id: &str,
) -> Result<()> {
    if [
        task_id,
        source_branch,
        target_branch,
        source_commit_sha,
        actor_agent_id,
    ]
    .iter()
    .any(|value| value.trim().is_empty())
    {
        return Err(StoreError::Parse(
            "pending observed merge requires complete task, branch, commit, and actor identity"
                .to_string(),
        ));
    }
    let _wait = crate::wait_budget::bound_waits_for(observed_merge_wait_budget());
    crate::shared_db::with_write_retry(|| {
        let conn = open(root)?;
        conn.execute(
            "INSERT OR IGNORE INTO pending_observed_delivery_merges
             (task_id, source_branch, target_branch, source_commit_sha, actor_agent_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                task_id,
                source_branch,
                target_branch,
                source_commit_sha,
                actor_agent_id,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    })
}

/// Whether this exact parked source has an unfinished observation recovery.
pub fn has_pending_observed_delivery_merge(
    root: &Path,
    task_id: &str,
    source_branch: &str,
    target_branch: &str,
    source_commit_sha: &str,
) -> Result<bool> {
    let _wait = crate::wait_budget::bound_waits_for(observed_merge_wait_budget());
    // open() installs the schema on the first call after an upgrade, so even
    // this read must retry the whole operation on a transient SQLITE_BUSY.
    crate::shared_db::with_write_retry(|| {
        let conn = open(root)?;
        Ok(conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM pending_observed_delivery_merges
                 WHERE task_id = ?1 AND source_branch = ?2 AND target_branch = ?3
                   AND source_commit_sha = ?4
             )",
            params![task_id, source_branch, target_branch, source_commit_sha],
            |row| row.get(0),
        )?)
    })
}

/// Remove a pending intent after the observation and its close/dispatch path
/// have been durably resumed. Repeated clears are harmless.
pub fn clear_pending_observed_delivery_merge(
    root: &Path,
    task_id: &str,
    source_branch: &str,
    target_branch: &str,
    source_commit_sha: &str,
) -> Result<()> {
    let _wait = crate::wait_budget::bound_waits_for(observed_merge_wait_budget());
    crate::shared_db::with_write_retry(|| {
        let conn = open(root)?;
        clear_pending_observed_delivery_merge_with_conn(&conn, task_id, source_branch, target_branch, source_commit_sha)
    })
}

pub(crate) fn clear_pending_observed_delivery_merge_with_conn(
    conn: &Connection, task_id: &str, source_branch: &str, target_branch: &str, source_commit_sha: &str,
) -> Result<()> {
    conn.execute(
        "DELETE FROM pending_observed_delivery_merges
         WHERE task_id = ?1 AND source_branch = ?2 AND target_branch = ?3
           AND source_commit_sha = ?4",
        params![task_id, source_branch, target_branch, source_commit_sha],
    )?;
    Ok(())
}

fn open(root: &Path) -> Result<Connection> {
    let conn = crate::shared_db::open_writable(&root.join("cas.db"))?;
    crate::shared_db::install_busy_handler(&conn)?;
    conn.execute_batch(DELIVERY_SCHEMA)?;
    Ok(conn)
}

fn digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

pub fn build_worker_completion_receipt(
    input: &WorkerCompletionReceiptInput,
    worker_name: &str,
    created_at: DateTime<Utc>,
) -> WorkerCompletionReceipt {
    build_worker_completion_receipt_in_cycle(input, worker_name, created_at, 1)
}

/// cas-50b2: the receipt id hashes the task's delivery cycle, so two cycles
/// parking the same commit get distinct receipts. Cycle 1 keeps the legacy id.
pub fn build_worker_completion_receipt_in_cycle(
    input: &WorkerCompletionReceiptInput,
    worker_name: &str,
    created_at: DateTime<Utc>,
    cycle: u32,
) -> WorkerCompletionReceipt {
    let cycle = (cycle > 1).then(|| format!("cycle:{cycle}"));
    let mut parts = vec![
        &input.task_id,
        &input.worker_agent_id,
        worker_name,
        &input.repo_selector,
        &input.source_branch,
        &input.commit_sha,
        &input.merge_base_sha,
        &input.target_branch,
        &input.target_sha,
        &input.proof_reference,
        &input.scope_summary,
    ];
    // Preserve legacy receipt IDs when no artifact was supplied. That keeps
    // old retried completion JSON idempotent while binding a new path into the
    // immutable proof identity whenever it is present.
    if let Some(path) = input.artifact_path.as_deref() {
        parts.push(path);
    }
    parts.extend(cycle.as_deref());
    let hash = digest(&parts);
    WorkerCompletionReceipt {
        id: format!("wcr-{}", &hash[..24]),
        task_id: input.task_id.clone(),
        worker_agent_id: input.worker_agent_id.clone(),
        worker_name: worker_name.to_string(),
        repo_selector: input.repo_selector.clone(),
        source_branch: input.source_branch.clone(),
        commit_sha: input.commit_sha.clone(),
        merge_base_sha: input.merge_base_sha.clone(),
        target_branch: input.target_branch.clone(),
        target_sha: input.target_sha.clone(),
        proof_reference: input.proof_reference.clone(),
        scope_summary: input.scope_summary.clone(),
        artifact_path: input.artifact_path.clone(),
        created_at,
    }
}

fn parse_time(value: String) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
}

fn parse_state(value: String) -> rusqlite::Result<WorkerDeliveryState> {
    WorkerDeliveryState::from_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

fn receipt_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkerCompletionReceipt> {
    Ok(WorkerCompletionReceipt {
        id: row.get(0)?,
        task_id: row.get(1)?,
        worker_agent_id: row.get(2)?,
        worker_name: row.get(3)?,
        repo_selector: row.get(4)?,
        source_branch: row.get(5)?,
        commit_sha: row.get(6)?,
        merge_base_sha: row.get(7)?,
        target_branch: row.get(8)?,
        target_sha: row.get(9)?,
        proof_reference: row.get(10)?,
        scope_summary: row.get(11)?,
        artifact_path: row.get(12)?,
        created_at: parse_time(row.get(13)?)?,
    })
}

fn transaction_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkerDeliveryTransaction> {
    Ok(WorkerDeliveryTransaction {
        id: row.get(0)?,
        receipt_id: row.get(1)?,
        task_id: row.get(2)?,
        state: parse_state(row.get(3)?)?,
        supervisor_agent_id: row.get(4)?,
        verification_id: row.get(5)?,
        merge_commit_sha: row.get(6)?,
        last_error_code: row.get(7)?,
        last_error_detail: row.get(8)?,
        created_at: parse_time(row.get(9)?)?,
        updated_at: parse_time(row.get(10)?)?,
    })
}

fn insert_event(
    conn: &Connection,
    transaction_id: &str,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    detail: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    let hash = digest(&[transaction_id, &state.to_string()]);
    let event_id = format!("wde-{}", &hash[..24]);
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO worker_delivery_events
         (id, transaction_id, state, actor_agent_id, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            event_id,
            transaction_id,
            state.to_string(),
            actor_agent_id,
            detail,
            now.to_rfc3339(),
        ],
    )?;
    if inserted == 1 {
        let task_id: String = conn.query_row(
            "SELECT task_id FROM worker_delivery_transactions WHERE id = ?1",
            params![transaction_id],
            |row| row.get(0),
        )?;
        record_delivery_event_reason(conn, &task_id, &event_id, state, actor_agent_id, now)?;
    }
    Ok(())
}

pub fn create_worker_delivery(
    root: &Path,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
) -> Result<WorkerDeliveryTransaction> {
    let conn = open(root)?;
    // BEGIN IMMEDIATE with bounded retry, not a DEFERRED transaction: a
    // deferred read-then-write fails on upgrade under fleet contention
    // (cas-d5c8, GH #921).
    let tx = crate::shared_db::begin_immediate_with_retry(&conn)?;
    let transaction = create_worker_delivery_with_conn(&tx, receipt, state, actor_agent_id)?;
    tx.commit()?;
    Ok(transaction)
}

fn same_immutable_receipt_payload(
    persisted: &WorkerCompletionReceipt,
    receipt: &WorkerCompletionReceipt,
) -> bool {
    persisted.id == receipt.id
        && persisted.task_id == receipt.task_id
        && persisted.worker_agent_id == receipt.worker_agent_id
        && persisted.worker_name == receipt.worker_name
        && persisted.repo_selector == receipt.repo_selector
        && persisted.source_branch == receipt.source_branch
        && persisted.commit_sha == receipt.commit_sha
        && persisted.merge_base_sha == receipt.merge_base_sha
        && persisted.target_branch == receipt.target_branch
        && persisted.target_sha == receipt.target_sha
        && persisted.proof_reference == receipt.proof_reference
        && persisted.scope_summary == receipt.scope_summary
        && persisted.artifact_path == receipt.artifact_path
}

fn create_worker_delivery_with_conn(
    conn: &Connection,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
) -> Result<WorkerDeliveryTransaction> {
    conn.execute(
        "INSERT OR IGNORE INTO worker_completion_receipts
         (id, task_id, worker_agent_id, worker_name, repo_selector, source_branch,
          commit_sha, merge_base_sha, target_branch, target_sha, proof_reference,
          scope_summary, artifact_path, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            receipt.id,
            receipt.task_id,
            receipt.worker_agent_id,
            receipt.worker_name,
            receipt.repo_selector,
            receipt.source_branch,
            receipt.commit_sha,
            receipt.merge_base_sha,
            receipt.target_branch,
            receipt.target_sha,
            receipt.proof_reference,
            receipt.scope_summary,
            receipt.artifact_path,
            receipt.created_at.to_rfc3339(),
        ],
    )?;
    let persisted = conn.query_row(
        "SELECT id, task_id, worker_agent_id, worker_name, repo_selector, source_branch,
                commit_sha, merge_base_sha, target_branch, target_sha, proof_reference,
                scope_summary, artifact_path, created_at
         FROM worker_completion_receipts WHERE id = ?1",
        params![receipt.id],
        receipt_from_row,
    )?;
    if !same_immutable_receipt_payload(&persisted, receipt) {
        return Err(StoreError::Parse(
            "immutable worker completion receipt mismatch".to_string(),
        ));
    }
    let now = Utc::now();
    let transaction_id = worker_delivery_transaction_id(&receipt.id);
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO worker_delivery_transactions
         (id, receipt_id, task_id, state, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![
            transaction_id,
            receipt.id,
            receipt.task_id,
            state.to_string(),
            now.to_rfc3339(),
        ],
    )?;
    let transaction = conn.query_row(
        "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
         FROM worker_delivery_transactions WHERE receipt_id = ?1",
        params![receipt.id],
        transaction_from_row,
    )?;
    if inserted == 1 {
        record_delivery_reason_with_conn(
            conn, &receipt.task_id, &DeliveryReason::Parked, Some(&transaction_id), actor_agent_id, now,
        )?;
        insert_event(conn, &transaction_id, state, actor_agent_id, None, now)?;
    } else if transaction.state != state {
        return Err(StoreError::Parse(format!(
            "worker delivery initial state mismatch: persisted {}, requested {}",
            transaction.state, state
        )));
    }
    Ok(transaction)
}

/// Atomically persist a new immutable delivery and its exact verification
/// dispatch. Git remains outside SQLite; this transaction only establishes
/// the monotonic intent that later Git/reconciliation steps consume.
pub fn create_worker_delivery_with_dispatch(
    root: &Path,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    owner_agent_id: &str,
    deadline_at: DateTime<Utc>,
) -> Result<(WorkerDeliveryTransaction, VerificationDispatch)> {
    let mut conn = open(root)?;
    conn.execute_batch(crate::verification_store::VERIFICATION_SCHEMA)?;
    // Dispatch lookup and insertion must share the cross-process write lock.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let boundary = VerificationProofBoundary::delivery(
        receipt.id.clone(),
        worker_delivery_transaction_id(&receipt.id),
    );
    let transaction = create_worker_delivery_with_conn(&tx, receipt, state, actor_agent_id)?;
    let dispatch = crate::verification_store::create_verification_dispatch_bound_with_conn(
        &tx,
        &receipt.task_id,
        actor_agent_id,
        owner_agent_id,
        &boundary,
        deadline_at,
        false,
    )?;
    tx.commit()?;
    Ok((transaction, dispatch))
}

/// Atomically revalidate the exact active task-lease generation before
/// persisting a new receipt, delivery transaction, or verification dispatch.
pub fn create_worker_delivery_with_dispatch_for_lease(
    root: &Path,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    expected_lease_epoch: u64,
    owner_agent_id: &str,
    deadline_at: DateTime<Utc>,
) -> Result<(WorkerDeliveryTransaction, VerificationDispatch)> {
    create_worker_delivery_with_dispatch_for_lease_bound(
        root, receipt, state, actor_agent_id, expected_lease_epoch, owner_agent_id, deadline_at, None,
    )
}

/// Accept an unpublished delivery with its candidate proof in the same lease-
/// checked transaction as the receipt and dispatch. No second review is added.
pub fn create_worker_delivery_with_dispatch_for_lease_at_repository(
    root: &Path,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    expected_lease_epoch: u64,
    owner_agent_id: &str,
    deadline_at: DateTime<Utc>,
    repository: &cas_types::RepositoryProofBoundary,
) -> Result<(WorkerDeliveryTransaction, VerificationDispatch)> {
    create_worker_delivery_with_dispatch_for_lease_bound(
        root, receipt, state, actor_agent_id, expected_lease_epoch, owner_agent_id, deadline_at, Some(repository),
    )
}

fn create_worker_delivery_with_dispatch_for_lease_bound(
    root: &Path,
    receipt: &WorkerCompletionReceipt,
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    expected_lease_epoch: u64,
    owner_agent_id: &str,
    deadline_at: DateTime<Utc>,
    repository: Option<&cas_types::RepositoryProofBoundary>,
) -> Result<(WorkerDeliveryTransaction, VerificationDispatch)> {
    let mut conn = open(root)?;
    conn.execute_batch(crate::agent_store::AGENT_SCHEMA)?;
    conn.execute_batch(crate::verification_store::VERIFICATION_SCHEMA)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let authority = tx
        .query_row(
            "SELECT l.agent_id, l.epoch, l.expires_at, a.role, a.status
             FROM task_leases l
             JOIN agents a ON a.id = l.agent_id
             WHERE l.task_id = ?1 AND l.status = 'active'",
            params![receipt.task_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let valid = authority.is_some_and(|(agent_id, epoch, expires_at, role, status)| {
        receipt.worker_agent_id == actor_agent_id
            && agent_id == actor_agent_id
            && epoch == expected_lease_epoch as i64
            && role == "worker"
            && matches!(status.as_str(), "active" | "idle")
            && DateTime::parse_from_rfc3339(&expires_at)
                .map(|expires| expires.with_timezone(&Utc) > Utc::now())
                .unwrap_or(false)
    });
    if !valid {
        // cas-0081d: two exact submissions of one receipt by the lease owner
        // both read the lease before either wrote. The first persists the
        // boundary and releases the lease, so the second arrives here with no
        // lease to match. It is an exact replay of a boundary this session
        // already persisted, which a lease-less retry may always re-read.
        if let Some(replay) = exact_receipt_replay_with_conn(&tx, receipt, actor_agent_id)? {
            if repository.is_some() && replay.1.repository.as_ref() != repository {
                return Err(StoreError::Parse("immutable delivery candidate proof mismatch".into()));
            }
            return Ok(replay);
        }
        return Err(StoreError::Parse(
            "exact active task lease changed, expired, or no longer belongs to the authenticated worker session"
                .to_string(),
        ));
    }
    let mut boundary = VerificationProofBoundary::delivery(
        receipt.id.clone(),
        worker_delivery_transaction_id(&receipt.id),
    );
    boundary.repository = repository.cloned();
    let transaction = create_worker_delivery_with_conn(&tx, receipt, state, actor_agent_id)?;
    let dispatch = crate::verification_store::create_verification_dispatch_bound_with_conn(
        &tx,
        &receipt.task_id,
        actor_agent_id,
        owner_agent_id,
        &boundary,
        deadline_at,
        false,
    )?;
    tx.commit()?;
    Ok((transaction, dispatch))
}

/// The already-persisted delivery and dispatch for this exact receipt, when
/// the caller is the live worker session that persisted it and no other
/// session holds the task lease. Read-only: it writes nothing, so a refused
/// lease still never creates a boundary.
fn exact_receipt_replay_with_conn(
    conn: &Connection,
    receipt: &WorkerCompletionReceipt,
    actor_agent_id: &str,
) -> Result<Option<(WorkerDeliveryTransaction, VerificationDispatch)>> {
    if receipt.worker_agent_id != actor_agent_id {
        return Ok(None);
    }
    let foreign_lease: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_leases
         WHERE task_id = ?1 AND status = 'active' AND agent_id != ?2)",
        params![receipt.task_id, actor_agent_id],
        |row| row.get(0),
    )?;
    let live_worker: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents
         WHERE id = ?1 AND role = 'worker' AND status IN ('active', 'idle'))",
        params![actor_agent_id],
        |row| row.get(0),
    )?;
    if foreign_lease || !live_worker {
        return Ok(None);
    }
    let persisted = conn
        .query_row(
            "SELECT id, task_id, worker_agent_id, worker_name, repo_selector, source_branch,
                    commit_sha, merge_base_sha, target_branch, target_sha, proof_reference,
                    scope_summary, artifact_path, created_at
             FROM worker_completion_receipts WHERE id = ?1",
            params![receipt.id],
            receipt_from_row,
        )
        .optional()?;
    let Some(persisted) = persisted else {
        return Ok(None);
    };
    if !same_immutable_receipt_payload(&persisted, receipt) {
        return Ok(None);
    }
    let transaction = conn
        .query_row(
            "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                    merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
             FROM worker_delivery_transactions WHERE receipt_id = ?1",
            params![receipt.id],
            transaction_from_row,
        )
        .optional()?;
    let Some(transaction) = transaction else {
        return Ok(None);
    };
    let dispatch = crate::verification_store::get_latest_verification_dispatch_with_conn(conn,&receipt.task_id)?;
    let dispatch = match dispatch {
        Some(dispatch) if dispatch.receipt().map_err(StoreError::Parse)?.transaction()
            == Some((receipt.id.as_str(),transaction.id.as_str())) => Some(dispatch),
        _ => None,
    };
    Ok(dispatch.map(|dispatch| (transaction, dispatch)))
}

pub fn worker_delivery_transaction_id(receipt_id: &str) -> String {
    receipt_id.replacen("wcr-", "wdt-", 1)
}

pub fn get_worker_delivery_by_receipt(
    root: &Path,
    receipt_id: &str,
) -> Result<Option<(WorkerCompletionReceipt, WorkerDeliveryTransaction)>> {
    let conn = open(root)?;
    conn.query_row(
        "SELECT r.id, r.task_id, r.worker_agent_id, r.worker_name, r.repo_selector,
                r.source_branch, r.commit_sha, r.merge_base_sha, r.target_branch,
                r.target_sha, r.proof_reference, r.scope_summary, r.artifact_path, r.created_at,
                t.id, t.receipt_id, t.task_id, t.state, t.supervisor_agent_id,
                t.verification_id, t.merge_commit_sha, t.last_error_code,
                t.last_error_detail, t.created_at, t.updated_at
         FROM worker_completion_receipts r
         JOIN worker_delivery_transactions t ON t.receipt_id = r.id
         WHERE r.id = ?1",
        params![receipt_id],
        |row| {
            let receipt = receipt_from_row(row)?;
            let transaction = WorkerDeliveryTransaction {
                id: row.get(14)?,
                receipt_id: row.get(15)?,
                task_id: row.get(16)?,
                state: parse_state(row.get(17)?)?,
                supervisor_agent_id: row.get(18)?,
                verification_id: row.get(19)?,
                merge_commit_sha: row.get(20)?,
                last_error_code: row.get(21)?,
                last_error_detail: row.get(22)?,
                created_at: parse_time(row.get(23)?)?,
                updated_at: parse_time(row.get(24)?)?,
            };
            Ok((receipt, transaction))
        },
    )
    .optional()
    .map_err(Into::into)
}

/// Read delivery authority on the task writer's connection and transaction,
/// so a receipt created before its task projection cannot race a sync write.
/// Every incomplete transaction retains ownership, including failed cycles
/// awaiting fresh proof. Only Delivered releases it for an authorized reopen.
/// No schema is created on this read path (old/non-factory stores are valid).
pub(crate) fn delivery_owns_task_lifecycle(conn: &Connection, task_id: &str) -> Result<bool> {
    delivery_owns_sync_transition(conn, task_id, false)
}

pub(crate) fn delivery_owns_sync_transition(
    conn: &Connection,
    task_id: &str,
    restores_same_park: bool,
) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table'
         AND name = 'worker_delivery_transactions')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let delivery: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT t.state, t.last_error_code FROM worker_delivery_transactions t
             JOIN worker_completion_receipts r ON r.id = t.receipt_id
             WHERE t.task_id = ?1 ORDER BY r.created_at DESC, r.id DESC LIMIT 1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((state, error_code)) = delivery else { return Ok(false) };
    let state: WorkerDeliveryState = state.parse().map_err(|error| {
        StoreError::Parse(format!("invalid delivery state during sync: {error}"))
    })?;
    Ok(state != WorkerDeliveryState::Delivered
        && !(restores_same_park && state == WorkerDeliveryState::Stale
            && error_code.as_deref() == Some("proof_scope_corrected")))
}

pub fn get_latest_worker_delivery(
    root: &Path,
    task_id: &str,
) -> Result<Option<(WorkerCompletionReceipt, WorkerDeliveryTransaction)>> {
    let conn = open(root)?;
    conn.query_row(
        "SELECT r.id, r.task_id, r.worker_agent_id, r.worker_name, r.repo_selector,
                r.source_branch, r.commit_sha, r.merge_base_sha, r.target_branch,
                r.target_sha, r.proof_reference, r.scope_summary, r.artifact_path, r.created_at,
                t.id, t.receipt_id, t.task_id, t.state, t.supervisor_agent_id,
                t.verification_id, t.merge_commit_sha, t.last_error_code,
                t.last_error_detail, t.created_at, t.updated_at
         FROM worker_completion_receipts r
         JOIN worker_delivery_transactions t ON t.receipt_id = r.id
         WHERE r.task_id = ?1 ORDER BY r.created_at DESC LIMIT 1",
        params![task_id],
        |row| {
            let receipt = receipt_from_row(row)?;
            let transaction = WorkerDeliveryTransaction {
                id: row.get(14)?,
                receipt_id: row.get(15)?,
                task_id: row.get(16)?,
                state: parse_state(row.get(17)?)?,
                supervisor_agent_id: row.get(18)?,
                verification_id: row.get(19)?,
                merge_commit_sha: row.get(20)?,
                last_error_code: row.get(21)?,
                last_error_detail: row.get(22)?,
                created_at: parse_time(row.get(23)?)?,
                updated_at: parse_time(row.get(24)?)?,
            };
            Ok((receipt, transaction))
        },
    )
    .optional()
    .map_err(Into::into)
}

pub fn transition_worker_delivery(
    root: &Path,
    transaction_id: &str,
    expected: &[WorkerDeliveryState],
    state: WorkerDeliveryState,
    actor_agent_id: &str,
    supervisor_agent_id: Option<&str>,
    verification_id: Option<&str>,
    merge_commit_sha: Option<&str>,
    error: Option<(&str, &str)>,
) -> Result<WorkerDeliveryTransaction> {
    let conn = open(root)?;
    // Reads the current state, then writes: take the write lock first so the
    // upgrade cannot fail under contention (cas-d5c8, GH #921).
    let tx = crate::shared_db::begin_immediate_with_retry(&conn)?;
    let current = tx.query_row(
        "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
         FROM worker_delivery_transactions WHERE id = ?1",
        params![transaction_id],
        transaction_from_row,
    )?;
    if current.state == state {
        tx.commit()?;
        return Ok(current);
    }
    if !expected.contains(&current.state) {
        return Err(StoreError::Parse(format!(
            "delivery transition rejected: {} -> {}",
            current.state, state
        )));
    }
    let now = Utc::now();
    let (error_code, error_detail) = error
        .map(|(code, detail)| (Some(code), Some(detail)))
        .unwrap_or((None, None));
    tx.execute(
        "UPDATE worker_delivery_transactions
         SET state = ?2,
             supervisor_agent_id = COALESCE(?3, supervisor_agent_id),
             verification_id = COALESCE(?4, verification_id),
             merge_commit_sha = COALESCE(?5, merge_commit_sha),
             last_error_code = ?6,
             last_error_detail = ?7,
             updated_at = ?8
         WHERE id = ?1",
        params![
            transaction_id,
            state.to_string(),
            supervisor_agent_id,
            verification_id,
            merge_commit_sha,
            error_code,
            error_detail,
            now.to_rfc3339(),
        ],
    )?;
    insert_event(
        &tx,
        transaction_id,
        state,
        actor_agent_id,
        error_detail,
        now,
    )?;
    let updated = tx.query_row(
        "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
         FROM worker_delivery_transactions WHERE id = ?1",
        params![transaction_id],
        transaction_from_row,
    )?;
    tx.commit()?;
    Ok(updated)
}

pub fn transition_worker_delivery_verification_with_conn(
    conn: &Connection,
    transaction_id: &str,
    verification_id: &str,
    approved: bool,
    actor_agent_id: &str,
) -> Result<Option<WorkerDeliveryTransaction>> {
    conn.execute_batch(DELIVERY_SCHEMA)?;
    let current = conn
        .query_row(
            "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                    merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
             FROM worker_delivery_transactions
             WHERE id = ?1",
            params![transaction_id],
            transaction_from_row,
        )
        .optional()?;
    let Some(current) = current else {
        return Ok(None);
    };
    if current.state != WorkerDeliveryState::AwaitingVerification {
        return Ok(None);
    }
    let dispatch_id: Option<String> = conn.query_row("SELECT dispatch_id FROM verifications WHERE id=?1",
        [verification_id], |r|r.get(0)).optional()?.flatten();
    let dispatch = dispatch_id.map(|id| crate::get_verification_dispatch_with_conn(conn,&id)).transpose()?;
    let Some(dispatch) = dispatch.filter(|dispatch| dispatch.task_id==current.task_id) else {
        return Err(StoreError::Parse("delivery verification has no exact dispatch".into()));
    };
    if dispatch.receipt().map_err(StoreError::Parse)?.transaction()!=Some((current.receipt_id.as_str(),current.id.as_str())) {
        return Err(StoreError::Parse("delivery verification has a different receipt or transaction".into()));
    }
    let exact_binding: i64 = conn.query_row(
        "SELECT EXISTS(
            SELECT 1
            FROM verifications v
            JOIN verification_dispatches d ON d.id = v.dispatch_id
            JOIN worker_completion_receipts r ON r.id = ?4
            WHERE v.id = ?1
              AND v.task_id = ?2
              AND v.agent_id = ?3
              AND d.task_id = ?2
              AND d.id = ?5
              AND d.state = 'resolved'
              AND r.id = ?4
              AND r.task_id = ?2
              AND ((?6 = 1 AND v.status = 'approved')
                   OR (?6 = 0 AND v.status IN ('rejected', 'error')))
        )",
        params![
            verification_id,
            current.task_id,
            actor_agent_id,
            current.receipt_id,
            dispatch.id,
            approved as i64,
        ],
        |row| row.get(0),
    )?;
    if exact_binding != 1 {
        return Err(StoreError::Parse(
            "delivery verification is not bound to the exact receipt, transaction, task, and verifier"
                .to_string(),
        ));
    }
    let target = if approved {
        WorkerDeliveryState::AwaitingMerge
    } else {
        WorkerDeliveryState::VerificationFailed
    };
    let now = Utc::now();
    let changed = conn.execute(
        "UPDATE worker_delivery_transactions
         SET state = ?2, verification_id = ?3,
             last_error_code = ?4, last_error_detail = ?5, updated_at = ?6
         WHERE id = ?1 AND state = 'awaiting_verification'",
        params![
            current.id,
            target.to_string(),
            verification_id,
            if approved {
                None::<&str>
            } else {
                Some("verification_failed")
            },
            if approved {
                None::<&str>
            } else {
                Some("durable verification rejected")
            },
            now.to_rfc3339(),
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "exact delivery verification transition raced".to_string(),
        ));
    }
    insert_event(
        conn,
        &current.id,
        target,
        actor_agent_id,
        if approved {
            None
        } else {
            Some("durable verification rejected")
        },
        now,
    )?;
    conn.query_row(
        "SELECT id, receipt_id, task_id, state, supervisor_agent_id, verification_id,
                merge_commit_sha, last_error_code, last_error_detail, created_at, updated_at
         FROM worker_delivery_transactions WHERE id = ?1",
        params![current.id],
        transaction_from_row,
    )
    .map(Some)
    .map_err(Into::into)
}

pub fn list_worker_delivery_events(
    root: &Path,
    transaction_id: &str,
) -> Result<Vec<WorkerDeliveryEvent>> {
    let conn = open(root)?;
    let mut stmt = conn.prepare(
        "SELECT id, transaction_id, state, actor_agent_id, detail, created_at
         FROM worker_delivery_events WHERE transaction_id = ?1 ORDER BY created_at",
    )?;
    let rows = stmt.query_map(params![transaction_id], |row| {
        Ok(WorkerDeliveryEvent {
            id: row.get(0)?,
            transaction_id: row.get(1)?,
            state: parse_state(row.get(2)?)?,
            actor_agent_id: row.get(3)?,
            detail: row.get(4)?,
            created_at: parse_time(row.get(5)?)?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentStore, SqliteAgentStore, SqliteTaskStore, TaskStore};
    use cas_types::{Agent, AgentRole, ClaimResult, Task, TaskStatus, VerificationDispatchState};
    use std::time::Duration;
    use tempfile::TempDir;

    fn input() -> WorkerCompletionReceiptInput {
        WorkerCompletionReceiptInput {
            task_id: "cas-delivery".into(),
            worker_agent_id: "worker-session".into(),
            repo_selector: "remote:github.com/org/repo".into(),
            source_branch: "factory/worker".into(),
            commit_sha: "a".repeat(40),
            merge_base_sha: "b".repeat(40),
            target_branch: "epic/cas-delivery".into(),
            target_sha: "c".repeat(40),
            proof_reference: "proof:workspace-1".into(),
            scope_summary: "bounded delivery change".into(),
            artifact_path: None,
        }
    }

    #[test]
    fn observed_merges_read_across_every_target_oldest_first() {
        let root = TempDir::new().unwrap();
        record_observed_delivery_merge(root.path(), "cas-a", "factory/a", "epic/train", "s1", "m1", "sup").unwrap();
        record_observed_delivery_merge(root.path(), "cas-b", "factory/b", "main", "s2", "m2", "sup").unwrap();
        let merges = observed_delivery_merges(root.path()).unwrap();
        assert_eq!(merges.iter().map(|m| m.task_id.as_str()).collect::<Vec<_>>(), ["cas-a", "cas-b"]);
        assert_eq!(observed_delivery_merges_into(root.path(), "main").unwrap().len(), 1);
    }

    #[test]
    fn supervisor_changes_request_reopens_exact_unmerged_delivery_without_losing_assignee() {
        for cycle_bound in [false,true] {
        let root = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(root.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-delivery".into(), "declined work".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "remote:github.com/org/repo".into(),
            target_branch: "epic/cas-delivery".into(),
        });
        task.deliverables.delivery_pr_number = Some(932);
        task.deliverables.delivery_pr_merge_commit = Some("merge-tip".into());
        task.deliverables.delivery_pr_merged_at = Some(Utc::now());
        task.pending_worktree_merge = true;
        task_store.add(&task).unwrap();
        // cas-50b2: creating an anchored task mints its open cycle. A delivery
        // parked before cycles existed gets the same one cycle at store open.
        let cycles = || crate::delivery_cycles(root.path(), &task.id).unwrap();
        let shape = || cycles().into_iter().map(|c| (c.cycle, c.anchors, c.ended)).collect::<Vec<_>>();
        assert_eq!(shape(), [(1, vec!["a".repeat(40)], false)]);
        let forget_cycles = |id: &str| {
            Connection::open(root.path().join("cas.db")).unwrap()
                .execute("DELETE FROM delivery_cycles WHERE task_id = ?1", [id]).unwrap();
        };
        forget_cycles(&task.id);
        SqliteTaskStore::open(root.path()).unwrap().init().unwrap();
        assert_eq!(shape(), [(1, vec!["a".repeat(40)], false)]);

        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let (delivery, dispatch) = create_worker_delivery_with_dispatch(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
            "supervisor-session",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();
        let conn = Connection::open(root.path().join("cas.db")).unwrap();
        crate::resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "supervisor-session",
            None,
            true,
        )
        .unwrap();
        drop(conn);

        if cycle_bound {
            let connection = Connection::open(root.path().join("cas.db")).unwrap();
            connection.execute("UPDATE verification_dispatches SET receipt_id=?1,delivery_transaction_id=NULL WHERE id=?2",params![cycles()[0].cycle_id,dispatch.id]).unwrap();
        }

        // GH #1276: deterministically pause a close retry after its read,
        // then let the supervisor commit request_changes before it writes.
        let stale_park = task_store.get(&task.id).unwrap();
        let invalid = crate::request_changes_for_parked_delivery_with_merge_sources(
            root.path(), &task.id, "supervisor-session", "required import", &["release/moving".into()],
        ).unwrap_err();

        assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
        let outcome = crate::request_changes_for_parked_delivery_with_merge_sources(
            root.path(),
            &task.id,
            "supervisor-session",
            &format!("Keep the parser refactor, but revert the public output change before re-delivery. merge_source={}", "d".repeat(40)),
            &["d".repeat(40)],
        )
        .unwrap();
        assert_eq!(outcome.boundary, if cycle_bound { crate::RequestChangesBoundary::UnboundDelivery } else { crate::RequestChangesBoundary::Exact });
        assert_eq!(
            outcome.delivery_transaction_id.as_deref(),
            Some(delivery.id.as_str())
        );

        let stale_writer = SqliteTaskStore::open(root.path()).unwrap();
        let refused = stale_writer.update_if_current(&stale_park, &stale_park)
            .expect_err("a stale re-park must not erase request_changes");

        let reopened = task_store.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee.as_deref(), Some("worker"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert_eq!(
            reopened.deliverables.historical_factory_branch_anchors,
            vec!["a".repeat(40)]
        );
        assert!(reopened.deliverables.parked_branch.is_none());
        assert!(reopened.deliverables.delivery_pr_number.is_none());
        assert!(reopened.deliverables.delivery_pr_merge_commit.is_none());
        assert!(reopened.deliverables.delivery_pr_merged_at.is_none());
        assert!(!reopened.pending_worktree_merge);

        assert_eq!(shape(), [(1, vec!["a".repeat(40)], true)]);
        assert!(reopened.notes.contains("factory/worker"));
        assert!(reopened.notes.contains("revert the public output change"));
        let sources = &reopened.deliverables.authorized_merge_sources;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].commit, "d".repeat(40));
        assert_eq!(sources[0].supervisor_id, "supervisor-session");
        assert_eq!(Some(&sources[0].work_target), task.deliverables.work_target.as_ref());

        let (_, delivery) = get_worker_delivery_by_receipt(root.path(), &receipt.id)
            .unwrap()
            .unwrap();
        assert_eq!(delivery.state, WorkerDeliveryState::ChangesRequested);
        assert_eq!(
            crate::get_verification_dispatch(root.path(), &dispatch.id)
                .unwrap()
                .state,
            VerificationDispatchState::Invalidated
        );

        let rejected_retry = create_worker_delivery_with_dispatch(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            "supervisor-session",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .expect_err("the rejected receipt cannot become a fresh close authority");

        let mut corrected_input = input();
        corrected_input.commit_sha = "c".repeat(40);
        let corrected_receipt =
            build_worker_completion_receipt(&corrected_input, "worker", Utc::now());
        create_worker_delivery_with_dispatch(
            root.path(),
            &corrected_receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            "supervisor-session",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .expect("a new corrective commit opens a fresh delivery cycle");

        // A fresh corrective cycle may park. A stale retry from the original
        // cycle must still fail even though status is awaiting_merge again.
        let mut corrective = reopened.clone();
        corrective.status = TaskStatus::InProgress;
        task_store.update(&corrective).unwrap();
        let expected = task_store.get(&task.id).unwrap();
        corrective = expected.clone();
        corrective.status = TaskStatus::AwaitingMerge;
        corrective.deliverables.factory_branch_anchor = Some(corrected_input.commit_sha);
        let parked_at = task_store.update_if_current(&corrective, &expected).unwrap();
        assert!(stale_writer.update_if_current(&stale_park, &stale_park).is_err());
        let retained = task_store.get(&task.id).unwrap();
        assert_eq!(retained.updated_at, parked_at);
        assert_eq!(retained.deliverables.factory_branch_anchor,
            corrective.deliverables.factory_branch_anchor);
        // The re-park mints cycle 2; the same commit parked in cycle 2 gets a
        // receipt id distinct from cycle 1's.
        assert_eq!(shape(), [(1, vec!["a".repeat(40)], true), (2, vec!["c".repeat(40)], false)]);
        assert_eq!(build_worker_completion_receipt_in_cycle(&input(), "worker", Utc::now(), 1).id, receipt.id);
        assert_ne!(build_worker_completion_receipt_in_cycle(&input(), "worker", Utc::now(), 2).id, receipt.id);
        // Opposite ordering: when park commits first, request_changes wins.
        crate::request_changes_for_parked_delivery(
            root.path(), &task.id, "supervisor-session", "Corrective delivery also needs changes",
        ).unwrap();
        let current = task_store.get(&task.id).unwrap();
        assert_eq!(current.status, TaskStatus::Open);
        // A synced create and a synced update from another machine number the
        // cycle from the replicated counter, so both machines get the same id;
        // a backfill honours that counter too.
        let mut peer = Task::new("cas-synced".into(), "peer delivery".into());
        peer.deliverables.delivery_cycle = 3;
        peer.deliverables.mint_or_append(&"e".repeat(40));
        task_store.add(&peer).unwrap();
        let peer_shape = || crate::delivery_cycles(root.path(), &peer.id).unwrap()
            .into_iter().map(|c| (c.cycle_id, c.cycle, c.anchors)).collect::<Vec<_>>();
        let peer_id = crate::delivery_cycle_id("", &peer.id, 3);
        assert_eq!(peer_shape(), [(peer_id.clone(), 3, vec!["e".repeat(40)])]);
        let current = task_store.get(&peer.id).unwrap();
        let mut synced = current.clone();
        synced.deliverables.mint_or_append(&"f".repeat(40));
        synced.updated_at = current.updated_at + chrono::Duration::seconds(1);
        task_store.update_from_sync(&synced, &current).unwrap().unwrap();
        assert_eq!(peer_shape(), [(peer_id.clone(), 3, vec!["e".repeat(40), "f".repeat(40)])]);
        forget_cycles(&peer.id);
        SqliteTaskStore::open(root.path()).unwrap().init().unwrap();
        assert_eq!(peer_shape(), [(peer_id, 3, vec!["f".repeat(40)])]);
        // A legacy row with no counter but one declined delivery [A] and a
        // current B is in cycle 2 whether a sync creates it or a backfill
        // finds it.
        let mut legacy = Task::new("cas-legacy".into(), "legacy peer delivery".into());
        legacy.deliverables.historical_factory_branch_anchors = vec!["a".repeat(40)];
        legacy.deliverables.declined_factory_branch_anchors = Some(vec!["a".repeat(40)]);
        legacy.deliverables.mint_or_append(&"b".repeat(40));
        task_store.add(&legacy).unwrap();
        let open_cycle = || crate::delivery_cycles(root.path(), &legacy.id).unwrap()
            .into_iter().filter(|c| !c.ended).map(|c| (c.cycle, c.cycle_id, c.anchors)).collect::<Vec<_>>();
        let expected = [(2, crate::delivery_cycle_id("", &legacy.id, 2), vec!["b".repeat(40)])];
        assert_eq!(open_cycle(), expected, "fresh sync creation");
        forget_cycles(&legacy.id);
        SqliteTaskStore::open(root.path()).unwrap().init().unwrap();
        assert_eq!(open_cycle(), expected, "backfill");
        let mut terminal_legacy = task_store.get(&legacy.id).unwrap();
        terminal_legacy.status = TaskStatus::Closed;
        task_store.update(&terminal_legacy).unwrap();
        forget_cycles(&legacy.id);
        SqliteTaskStore::open(root.path()).unwrap().init().unwrap();
        assert!(crate::delivery_cycles(root.path(), &legacy.id).unwrap().is_empty());
        crate::backfill_delivery_cycles(root.path(), "").unwrap();
        assert_eq!(open_cycle(), expected, "explicit terminal delivery history recovery");
        }
    }

    /// GH #55 case 1: post-merge review returns AMENDMENT REQUIRED while the
    /// task is still parked AwaitingMerge. `request_changes` must reopen it
    /// (assignee preserved) instead of deadlocking the task.
    #[test]
    fn changes_request_reopens_parked_task_after_the_delivery_already_merged() {
        let root = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(root.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-delivery".into(), "already merged work".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task_store.add(&task).unwrap();

        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let (delivery, dispatch) = create_worker_delivery_with_dispatch(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
            "supervisor-session",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();
        let conn = Connection::open(root.path().join("cas.db")).unwrap();
        crate::resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "supervisor-session",
            None,
            true,
        )
        .unwrap();
        drop(conn);
        transition_worker_delivery(
            root.path(),
            &delivery.id,
            &[WorkerDeliveryState::AwaitingMerge],
            WorkerDeliveryState::Merged,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            Some(&"b".repeat(40)),
            None,
        )
        .unwrap();

        let outcome = crate::request_changes_for_parked_delivery(
            root.path(),
            &task.id,
            "supervisor-session",
            "Amendment required: the merged output drops the trailing summary row.",
        )
        .expect("a post-merge amendment verdict must have a sanctioned exit");
        assert_eq!(outcome.boundary, crate::RequestChangesBoundary::Merged);

        let reopened = task_store.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee.as_deref(), Some("worker"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert_eq!(
            reopened.deliverables.historical_factory_branch_anchors,
            vec!["a".repeat(40)]
        );

        assert!(reopened.notes.contains("trailing summary row"));

        // The merge itself is a fact and stays recorded; only the proof that
        // authorized close is invalidated so re-close needs a fresh cycle.
        let (_, delivery) = get_worker_delivery_by_receipt(root.path(), &delivery.receipt_id)
            .unwrap()
            .unwrap();
        assert_eq!(delivery.state, WorkerDeliveryState::Merged);
        assert_eq!(
            crate::get_verification_dispatch(root.path(), &dispatch.id)
                .unwrap()
                .state,
            VerificationDispatchState::Invalidated
        );
    }

    /// GH #55 recurrence: the supervisor declines the merge on a task that
    /// never produced an exact delivery boundary (legacy close path). The only
    /// exit used to be `reset force=true`, which clears the assignee.
    #[test]
    fn changes_request_reopens_parked_task_with_no_delivery_boundary_at_all() {
        let root = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(root.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-legacy".into(), "declined legacy work".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task.deliverables.parked_branch = Some("factory/legacy-worker".into());
        task.pending_worktree_merge = true;
        task_store.add(&task).unwrap();

        let outcome = crate::request_changes_for_parked_delivery(
            root.path(),
            &task.id,
            "supervisor-session",
            "The silhouettes are not cats; redraw before re-delivery.",
        )
        .expect("a parked task without an exact boundary still needs a sanctioned exit");
        assert_eq!(outcome.boundary, crate::RequestChangesBoundary::Legacy);
        assert!(outcome.delivery_transaction_id.is_none());

        let reopened = task_store.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee.as_deref(), Some("worker"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert!(reopened.deliverables.parked_branch.is_none());
        assert!(!reopened.pending_worktree_merge);

        assert!(
            reopened.notes.contains("factory/legacy-worker"));
    }

    /// GH #82 steps 4-5: the update path reported an ACTIVE proof boundary
    /// while `request_changes` reported none. A delivery that exists but whose
    /// dispatch is still unresolved/unbound must not be a recovery deadlock.
    #[test]
    fn changes_request_reopens_parked_task_whose_dispatch_is_unresolved() {
        let root = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(root.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-delivery".into(), "unbound boundary work".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.parked_branch = Some("factory/worker".into());
        task_store.add(&task).unwrap();

        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        // Dispatch stays Pending: no verdict was ever resolved onto it.
        let (delivery, dispatch) = create_worker_delivery_with_dispatch(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
            "supervisor-session",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();

        let outcome = crate::request_changes_for_parked_delivery(
            root.path(),
            &task.id,
            "supervisor-session",
            "Declining the merge; the diff touches unrelated files.",
        )
        .expect("an unbound/unresolved proof boundary must not deadlock recovery");
        assert_eq!(
            outcome.boundary,
            crate::RequestChangesBoundary::UnboundDelivery
        );

        let reopened = task_store.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert_eq!(reopened.assignee.as_deref(), Some("worker"));

        let (_, delivery) = get_worker_delivery_by_receipt(root.path(), &delivery.receipt_id)
            .unwrap()
            .unwrap();
        assert_eq!(delivery.state, WorkerDeliveryState::ChangesRequested);
        assert_eq!(
            crate::get_verification_dispatch(root.path(), &dispatch.id)
                .unwrap()
                .state,
            VerificationDispatchState::Invalidated
        );
    }

    #[test]
    fn changes_request_rejects_a_task_that_is_not_parked_awaiting_merge() {
        let root = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(root.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-open".into(), "still in progress".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("worker".into());
        task_store.add(&task).unwrap();

        let error = crate::request_changes_for_parked_delivery(
            root.path(),
            &task.id,
            "supervisor-session",
            "nothing to decline yet",
        )
        .expect_err("request_changes only declines a parked delivery");

        assert_eq!(
            task_store.get(&task.id).unwrap().status,
            TaskStatus::InProgress
        );
    }

    #[test]
    fn changes_request_rejects_a_replaced_open_delivery_cas_b5b7() {
        let root = TempDir::new().unwrap();
        let tasks = SqliteTaskStore::open(root.path()).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("cas-open".into(), "Observed delivery".into());
        let branch = "factory/worker";
        let observed_anchor = "a".repeat(40);
        let replacement_anchor = "b".repeat(40);
        task.deliverables.record_park(Some(branch), Some(&observed_anchor), None);
        tasks.add(&task).unwrap();
        let observed = tasks.get(&task.id).unwrap();

        let mut replacement = observed.clone();
        replacement.deliverables.mint_or_append(&replacement_anchor);
        tasks.update_if_current(&replacement, &observed).unwrap();
        let error = crate::request_changes_for_reviewed_delivery(
            root.path(), &task.id, "supervisor-session", "Revise the observed delivery",
            &[], None, Some(&observed),
        ).expect_err("a stale decision cannot decline the replacement delivery");
        assert!(matches!(error, crate::StoreError::Parse(_)), "{error}");
        let current = tasks.get(&task.id).unwrap();
        assert_eq!(current.status, TaskStatus::Open);
        assert_eq!(current.deliverables.factory_branch_anchor.as_deref(), Some(replacement_anchor.as_str()));
    }

    fn register_worker(store: &SqliteAgentStore, id: &str, name: &str) {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = AgentRole::Worker;
        store.register(&agent).unwrap();
    }

    fn delivery_boundary_counts(root: &Path, receipt_id: &str) -> (i64, i64, i64) {
        let conn = open(root).unwrap();
        conn.execute_batch(crate::verification_store::VERIFICATION_SCHEMA)
            .unwrap();
        let receipts = conn
            .query_row(
                "SELECT COUNT(*) FROM worker_completion_receipts WHERE id = ?1",
                params![receipt_id],
                |row| row.get(0),
            )
            .unwrap();
        let deliveries = conn
            .query_row(
                "SELECT COUNT(*) FROM worker_delivery_transactions WHERE receipt_id = ?1",
                params![receipt_id],
                |row| row.get(0),
            )
            .unwrap();
        let dispatches = conn
            .query_row(
                "SELECT COUNT(*) FROM verification_dispatches WHERE task_id = 'cas-delivery'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        (receipts, deliveries, dispatches)
    }

    #[test]
    fn receipt_write_revalidates_expired_and_replaced_lease_generation_atomically() {
        for scenario in ["expired", "replaced", "dead"] {
            let root = TempDir::new().unwrap();
            let store = SqliteAgentStore::open(root.path()).unwrap();
            store.init().unwrap();
            register_worker(&store, "worker-session", "worker");
            register_worker(&store, "replacement-session", "worker");

            let duration = if scenario == "expired" { -1 } else { 600 };
            let ClaimResult::Success(original) = store
                .try_claim("cas-delivery", "worker-session", duration, Some(scenario))
                .unwrap()
            else {
                panic!("fixture lease must be claimed")
            };
            if scenario == "replaced" {
                store
                    .release_lease("cas-delivery", "worker-session")
                    .unwrap();
                assert!(matches!(
                    store
                        .try_claim(
                            "cas-delivery",
                            "replacement-session",
                            600,
                            Some("replacement race"),
                        )
                        .unwrap(),
                    ClaimResult::Success(_)
                ));
            } else if scenario == "dead" {
                store.mark_stale("worker-session").unwrap();
            }

            let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
            let before = delivery_boundary_counts(root.path(), &receipt.id);
            let error = create_worker_delivery_with_dispatch_for_lease(
                root.path(),
                &receipt,
                WorkerDeliveryState::AwaitingVerification,
                "worker-session",
                original.epoch,
                "verifier-owner",
                Utc::now() + chrono::Duration::minutes(10),
            )
            .expect_err("stale lease authority must fail closed");

            assert_eq!(
                delivery_boundary_counts(root.path(), &receipt.id),
                before,
                "{scenario} authority persisted receipt, transaction, or dispatch"
            );
        }
    }

    /// cas-0081d: two exact submissions by the lease owner both pass the
    /// pre-transaction lease read; the first persists and releases the lease.
    /// The second must re-read that same boundary, not fail as if its
    /// authority were stale, and must persist nothing new. A different
    /// session's lease still refuses it.
    #[test]
    fn exact_receipt_replay_after_its_own_lease_release_returns_the_persisted_boundary() {
        let root = TempDir::new().unwrap();
        let store = SqliteAgentStore::open(root.path()).unwrap();
        store.init().unwrap();
        register_worker(&store, "worker-session", "worker");
        register_worker(&store, "replacement-session", "worker");
        let ClaimResult::Success(lease) = store
            .try_claim("cas-delivery", "worker-session", 600, Some("owner"))
            .unwrap()
        else {
            panic!("fixture lease must be claimed")
        };
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let deadline = Utc::now() + chrono::Duration::minutes(10);
        let proof = cas_types::RepositoryProofBoundary {
        peer_premerge: None,
            repository_root: root.path().to_string_lossy().into_owned(),
            worktree_root: root.path().join("candidate").to_string_lossy().into_owned(),
            head_commit: "c".repeat(40), state_digest: "immutable candidate".into(),
            target_branch: None, anchor_commits: Vec::new(),
        };
        let (first, first_dispatch) = create_worker_delivery_with_dispatch_for_lease_at_repository(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            lease.epoch,
            "verifier-owner",
            deadline,
            &proof,
        )
        .unwrap();
        assert!(
            store
                .release_lease_if_owner_epoch(
                    "cas-delivery",
                    "worker-session",
                    lease.epoch,
                    "handoff"
                )
                .unwrap()
        );
        let after_first = delivery_boundary_counts(root.path(), &receipt.id);

        let (replay, replay_dispatch) = create_worker_delivery_with_dispatch_for_lease_at_repository(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            lease.epoch,
            "verifier-owner",
            deadline,
            &proof,
        )
        .expect("exact replay by the persisting session re-reads its boundary");
        assert_eq!(replay.id, first.id);
        assert_eq!(replay_dispatch.id, first_dispatch.id);
        assert_eq!(replay_dispatch.repository.as_ref(), Some(&proof));
        let connection = open(root.path()).unwrap();
        connection.execute("UPDATE verification_dispatches SET receipt_id='dc-foreign',delivery_transaction_id=NULL WHERE id=?1",[&first_dispatch.id]).unwrap();
        assert!(exact_receipt_replay_with_conn(&connection,&receipt,"worker-session").unwrap().is_none());
        connection.execute("UPDATE verification_dispatches SET receipt_id=?1,delivery_transaction_id=?2 WHERE id=?3",
            params![receipt.id,first.id,first_dispatch.id]).unwrap();
        drop(connection);

        let mut changed = proof.clone();
        changed.state_digest = "a different candidate".into();
        assert!(create_worker_delivery_with_dispatch_for_lease_at_repository(
            root.path(), &receipt, WorkerDeliveryState::AwaitingVerification,
            "worker-session", lease.epoch, "verifier-owner", deadline, &changed,
        ).is_err(), "an exact receipt cannot substitute another candidate after lease release");
        assert_eq!(
            delivery_boundary_counts(root.path(), &receipt.id),
            after_first
        );
        assert_eq!(
            list_worker_delivery_events(root.path(), &first.id)
                .unwrap()
                .len(),
            1,
            "a replay emits no second event"
        );

        // Another session's receipt for the same boundary is never a replay.
        let mut foreign = receipt.clone();
        foreign.worker_agent_id = "replacement-session".to_string();
        assert!(
            create_worker_delivery_with_dispatch_for_lease(
                root.path(),
                &foreign,
                WorkerDeliveryState::AwaitingVerification,
                "replacement-session",
                lease.epoch,
                "verifier-owner",
                deadline,
            )
            .is_err()
        );

        // Once a different session holds the lease, the original session's
        // replay fails closed as before.
        assert!(matches!(
            store
                .try_claim(
                    "cas-delivery",
                    "replacement-session",
                    600,
                    Some("replacement")
                )
                .unwrap(),
            ClaimResult::Success(_)
        ));
        let error = create_worker_delivery_with_dispatch_for_lease(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            lease.epoch,
            "verifier-owner",
            deadline,
        )
        .expect_err("a foreign lease refuses the replay");

        assert_eq!(
            delivery_boundary_counts(root.path(), &receipt.id),
            after_first
        );
    }

    #[test]
    fn receipt_is_immutable_and_retries_are_idempotent() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let first = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
        )
        .unwrap();
        let retry = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
        )
        .unwrap();
        assert_eq!(first.id, retry.id);
        let rebuilt = build_worker_completion_receipt(
            &input(),
            "worker",
            Utc::now() + chrono::Duration::seconds(1),
        );
        assert_eq!(rebuilt.id, receipt.id);
        assert_eq!(
            create_worker_delivery(
                root.path(),
                &rebuilt,
                WorkerDeliveryState::AwaitingVerification,
                "worker-session",
            )
            .unwrap()
            .id,
            first.id
        );
        assert_eq!(
            list_worker_delivery_events(root.path(), &first.id)
                .unwrap()
                .len(),
            1
        );
        let before_mismatch = get_worker_delivery_by_receipt(root.path(), &receipt.id)
            .unwrap()
            .expect("persisted delivery boundary");
        let events_before_mismatch = list_worker_delivery_events(root.path(), &first.id).unwrap();
        let mismatch = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::Delivered,
            "worker-session",
        )
        .expect_err("a retry cannot rename the immutable initial state");

        assert_eq!(
            get_worker_delivery_by_receipt(root.path(), &receipt.id)
                .unwrap()
                .expect("delivery survives rejected retry"),
            before_mismatch,
            "different-state retry mutated the receipt or transaction"
        );
        assert_eq!(
            list_worker_delivery_events(root.path(), &first.id).unwrap(),
            events_before_mismatch,
            "different-state retry appended a false event"
        );
        let conn = open(root.path()).unwrap();
        assert!(
            conn.execute(
                "UPDATE worker_completion_receipts SET scope_summary = 'changed' WHERE id = ?1",
                params![receipt.id],
            )
            .is_err()
        );
        assert!(
            conn.execute(
                "DELETE FROM worker_completion_receipts WHERE id = ?1",
                params![receipt.id],
            )
            .is_err()
        );
    }

    #[test]
    fn durable_artifact_path_is_persisted_and_part_of_the_receipt_identity() {
        let root = TempDir::new().unwrap();
        let legacy = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let mut with_artifact = input();
        with_artifact.artifact_path = Some("/durable/cas-delivery/proof.json".into());
        let receipt = build_worker_completion_receipt(&with_artifact, "worker", Utc::now());
        assert_ne!(receipt.id, legacy.id, "a durable artifact binds the proof identity");

        create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
        )
        .unwrap();
        let (persisted, _) = get_worker_delivery_by_receipt(root.path(), &receipt.id)
            .unwrap()
            .expect("persisted receipt");
        assert_eq!(persisted.artifact_path, with_artifact.artifact_path);
    }

    #[test]
    fn concurrent_retries_are_state_and_event_idempotent() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
        )
        .unwrap();
        let before = get_worker_delivery_by_receipt(root.path(), &receipt.id)
            .unwrap()
            .expect("persisted delivery boundary");
        let events_before = list_worker_delivery_events(root.path(), &transaction.id).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));

        let outcomes = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for index in 0..8 {
                let root = root.path().to_path_buf();
                let receipt = receipt.clone();
                let barrier = barrier.clone();
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    let requested_state = if index == 7 {
                        WorkerDeliveryState::Delivered
                    } else {
                        WorkerDeliveryState::AwaitingVerification
                    };
                    create_worker_delivery(&root, &receipt, requested_state, "worker-session")
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("retry thread must not panic"))
                .collect::<Vec<_>>()
        });

        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 7);
        let errors = outcomes
            .iter()
            .filter_map(|result| result.as_ref().err())
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1);

        assert_eq!(
            get_worker_delivery_by_receipt(root.path(), &receipt.id)
                .unwrap()
                .expect("delivery survives concurrent retries"),
            before,
            "concurrent retries mutated the receipt or transaction"
        );
        assert_eq!(
            list_worker_delivery_events(root.path(), &transaction.id).unwrap(),
            events_before,
            "concurrent retries appended duplicate or false events"
        );
    }

    #[test]
    fn different_receipt_cannot_persist_under_an_active_proof_cycle() {
        let root = TempDir::new().unwrap();
        let receipt_a = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let (transaction_a, dispatch_a) = create_worker_delivery_with_dispatch(
            root.path(),
            &receipt_a,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
            "verifier-owner",
            Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();

        let mut input_b = input();
        input_b.commit_sha = "d".repeat(40);
        let receipt_b = build_worker_completion_receipt(&input_b, "worker", Utc::now());
        assert_ne!(receipt_a.id, receipt_b.id);
        assert!(
            create_worker_delivery_with_dispatch(
                root.path(),
                &receipt_b,
                WorkerDeliveryState::AwaitingVerification,
                "worker-session",
                "verifier-owner",
                Utc::now() + chrono::Duration::minutes(10),
            )
            .is_err(),
            "receipt B must not replace active dispatch A"
        );
        assert!(
            get_worker_delivery_by_receipt(root.path(), &receipt_b.id)
                .unwrap()
                .is_none(),
            "receipt B and its transaction must roll back with the rejected dispatch"
        );
        assert_eq!(
            crate::verification_store::get_latest_verification_dispatch(
                root.path(),
                "cas-delivery",
            )
            .unwrap()
            .unwrap()
            .id,
            dispatch_a.id
        );
        assert_eq!(
            get_latest_worker_delivery(root.path(), "cas-delivery")
                .unwrap()
                .unwrap()
                .1
                .id,
            transaction_a.id
        );
    }

    #[test]
    fn transitions_are_strict_and_corrupt_state_fails_loudly() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "worker-session",
        )
        .unwrap();
        transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::AwaitingVerification],
            WorkerDeliveryState::AwaitingMerge,
            "supervisor",
            Some("supervisor"),
            Some("ver-1"),
            None,
            None,
        )
        .unwrap();
        let merge_sha = "d".repeat(40);
        assert!(
            transition_worker_delivery(
                root.path(),
                &transaction.id,
                &[WorkerDeliveryState::AwaitingVerification],
                WorkerDeliveryState::Merged,
                "supervisor",
                Some("supervisor"),
                None,
                Some(&merge_sha),
                None,
            )
            .is_err()
        );
        let conn = open(root.path()).unwrap();
        conn.execute(
            "UPDATE worker_delivery_transactions SET state = 'mystery' WHERE id = ?1",
            params![transaction.id],
        )
        .unwrap();
        assert!(get_latest_worker_delivery(root.path(), "cas-delivery").is_err());
    }

    #[test]
    fn verification_projection_returns_none_without_an_exact_state_mutation() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
        )
        .unwrap();
        let conn = open(root.path()).unwrap();

        let projected = transition_worker_delivery_verification_with_conn(
            &conn,
            &transaction.id,
            "ver-noop",
            true,
            "verifier-session",
        )
        .unwrap();

        assert!(
            projected.is_none(),
            "a non-awaiting delivery must not report a verification transition"
        );
        let (_, unchanged) = get_latest_worker_delivery(root.path(), "cas-delivery")
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.state, WorkerDeliveryState::AwaitingMerge);
        assert!(unchanged.verification_id.is_none());
        assert_eq!(
            list_worker_delivery_events(root.path(), &transaction.id)
                .unwrap()
                .len(),
            1,
            "a no-op projection must not append an event"
        );
    }

    #[test]
    fn merge_intent_retry_resume_and_events_are_idempotent_and_portable() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
        )
        .unwrap();
        let authorized = transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::AwaitingMerge],
            WorkerDeliveryState::MergeAuthorized,
            "supervisor-session",
            Some("supervisor-session"),
            Some("ver-approved"),
            None,
            None,
        )
        .unwrap();
        let retry = transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::AwaitingMerge],
            WorkerDeliveryState::MergeAuthorized,
            "supervisor-session",
            Some("supervisor-session"),
            Some("ver-approved"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(authorized, retry);
        let merge_sha = "d".repeat(40);
        transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::MergeAuthorized],
            WorkerDeliveryState::Merged,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            Some(&merge_sha),
            None,
        )
        .unwrap();
        transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::Merged],
            WorkerDeliveryState::CloseReady,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            Some(&merge_sha),
            None,
        )
        .unwrap();
        transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::CloseReady],
            WorkerDeliveryState::Delivered,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            Some(&merge_sha),
            None,
        )
        .unwrap();
        let events = list_worker_delivery_events(root.path(), &transaction.id).unwrap();
        assert_eq!(events.len(), 5);
        let persisted = serde_json::to_string(&(receipt, events)).unwrap();
        assert!(!persisted.contains("/home/"));
        assert!(!persisted.contains("proof payload"));

        let conn = open(root.path()).unwrap();
        assert!(
            conn.execute(
                "UPDATE worker_delivery_events SET detail = 'changed' WHERE transaction_id = ?1",
                params![transaction.id],
            )
            .is_err()
        );
        assert!(
            conn.execute(
                "DELETE FROM worker_delivery_events WHERE transaction_id = ?1",
                params![transaction.id],
            )
            .is_err()
        );
    }

    #[test]
    fn merge_conflict_is_durable_and_requires_a_new_receipt() {
        let root = TempDir::new().unwrap();
        let receipt = build_worker_completion_receipt(&input(), "worker", Utc::now());
        let transaction = create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingMerge,
            "worker-session",
        )
        .unwrap();
        transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::AwaitingMerge],
            WorkerDeliveryState::MergeAuthorized,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            None,
            None,
        )
        .unwrap();
        let conflict = transition_worker_delivery(
            root.path(),
            &transaction.id,
            &[WorkerDeliveryState::MergeAuthorized],
            WorkerDeliveryState::Conflict,
            "supervisor-session",
            Some("supervisor-session"),
            None,
            None,
            Some((
                "merge_conflict",
                "Git merge did not complete; explicit conflict/recovery is required.",
            )),
        )
        .unwrap();
        assert_eq!(conflict.state, WorkerDeliveryState::Conflict);
        assert!(
            transition_worker_delivery(
                root.path(),
                &transaction.id,
                &[WorkerDeliveryState::AwaitingMerge],
                WorkerDeliveryState::MergeAuthorized,
                "supervisor-session",
                Some("supervisor-session"),
                None,
                None,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn observed_delivery_merge_contention_is_bounded_and_recoverable() {
        // pin: the shortened test budget must not lower the production one.
        assert_eq!(OBSERVED_MERGE_WAIT_BUDGET, Duration::from_secs(2));
        // Exercise all observation operations, including first-use schema
        // installation by the pending check on an upgraded database.
        for operation in ["check", "intent", "observe", "clear"] {
            let root = TempDir::new().unwrap();
            if operation != "check" {
                record_pending_observed_delivery_merge(
                    root.path(),
                    "cas-bounded",
                    "factory/worker",
                    "epic/release",
                    "source",
                    "supervisor",
                )
                .unwrap();
            }
            let holder = Connection::open(root.path().join("cas.db")).unwrap();
            holder
                .execute_batch("BEGIN EXCLUSIVE; PRAGMA user_version = 1;")
                .unwrap();
            let path = root.path().to_path_buf();
            let (sent, received) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                // A shortened budget on this thread; the production one is 2 s.
                OBSERVED_MERGE_WAIT_BUDGET_OVERRIDE
                    .with(|budget| budget.set(Some(Duration::from_millis(250))));
                let result = match operation {
                    "check" => has_pending_observed_delivery_merge(
                        &path,
                        "cas-bounded",
                        "factory/worker",
                        "epic/release",
                        "source",
                    )
                    .map(|_| ()),
                    "intent" => record_pending_observed_delivery_merge(
                        &path,
                        "cas-bounded",
                        "factory/worker",
                        "epic/release",
                        "source",
                        "supervisor",
                    ),
                    "observe" => record_observed_delivery_merge(
                        &path,
                        "cas-bounded",
                        "factory/worker",
                        "epic/release",
                        "source",
                        "target",
                        "supervisor",
                    ),
                    "clear" => clear_pending_observed_delivery_merge(
                        &path,
                        "cas-bounded",
                        "factory/worker",
                        "epic/release",
                        "source",
                    ),
                    _ => unreachable!(),
                };
                sent.send(result).unwrap();
            });
            // Always release/join before asserting, even against the old
            // unbounded implementation. No sleeping lock-holder thread leaks.
            let result = received.recv_timeout(Duration::from_secs(3));
            holder.execute_batch("COMMIT").unwrap();
            worker.join().unwrap();
            let error = result
                .expect("observation waits must end within three seconds")
                .expect_err("the foreign lock must outlast the observation wait budget");
            assert!(crate::shared_db::is_busy_error(match &error {
                StoreError::Database(error) => error,
                other => panic!("{operation}: {other}"),
            }));
            record_pending_observed_delivery_merge(
                root.path(),
                "cas-bounded",
                "factory/worker",
                "epic/release",
                "source",
                "supervisor",
            )
            .unwrap();
            assert!(
                has_pending_observed_delivery_merge(
                    root.path(),
                    "cas-bounded",
                    "factory/worker",
                    "epic/release",
                    "source",
                )
                .unwrap()
            );
            for _ in 0..2 {
                record_observed_delivery_merge(
                    root.path(),
                    "cas-bounded",
                    "factory/worker",
                    "epic/release",
                    "source",
                    "target",
                    "supervisor",
                )
                .unwrap();
                clear_pending_observed_delivery_merge(
                    root.path(),
                    "cas-bounded",
                    "factory/worker",
                    "epic/release",
                    "source",
                )
                .unwrap();
            }
            assert!(
                !has_pending_observed_delivery_merge(
                    root.path(),
                    "cas-bounded",
                    "factory/worker",
                    "epic/release",
                    "source",
                )
                .unwrap()
            );
            let count: i64 = open(root.path())
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM observed_delivery_merges WHERE task_id = 'cas-bounded'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "recovery must remain idempotent");
        }
    }
}
