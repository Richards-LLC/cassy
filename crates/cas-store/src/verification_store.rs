//! Verification storage for task quality gates
//!
//! Stores verification results in SQLite. Verifications are created when
//! attempting to close a task, with a Haiku subagent reviewing the work.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use crate::Result;
use crate::SqliteEventStore;
use crate::TaskStore;
use crate::agent_store::register_agent_with_conn;
use crate::delivery_reasons::{
    DeliveryReason, record_delivery_event_reason, record_delivery_reason_with_conn,
};
use crate::error::StoreError;
use crate::event_store::record_event_with_conn;
use std::fmt;

use crate::task_store::SqliteTaskStore;
use cas_types::{
    Agent, AgentRole, AgentStatus, AgentType, Dependency, DependencyType, Event, EventEntityType,
    EventType, IssueSeverity, Task, TaskDeliverables, TaskStatus, Verification,
    VerificationDispatch, VerificationDispatchState, VerificationIssue, VerificationProofBoundary,
    VerificationProvenance, VerificationRecoveryAction, VerificationStatus, VerificationType,
    VerifierCapability, WorkerDeliveryState,
};

#[derive(Debug, Clone)]
pub enum ParentDependencyUpdate {
    Unchanged,
    Replace(Option<Dependency>),
}

// Helper to convert lock errors
fn sanitized_verification_for_write(verification: &Verification) -> Verification {
    let mut sanitized = verification.clone();
    if matches!(
        sanitized.provenance,
        VerificationProvenance::TaskVerifier | VerificationProvenance::SupervisorDirect
    ) {
        sanitized.sanitize_verifier_authored_content();
    }
    sanitized
}

fn validate_verification_authority_with_conn(
    conn: &Connection,
    verification: &Verification,
    allow_resolved: bool,
) -> Result<()> {
    let fail =
        || StoreError::Parse("verification provenance lacks exact durable authority".to_string());
    match verification.provenance {
        VerificationProvenance::Legacy => {
            if verification.capability_id.is_some()
                || verification.dispatch_id.is_some()
                || verification.issuer_agent_id.is_some()
            {
                return Err(fail());
            }
            Ok(())
        }
        VerificationProvenance::System | VerificationProvenance::PeerAttested => Err(fail()),
        VerificationProvenance::SupervisorDirect => {
            let agent_id = verification.agent_id.as_deref().ok_or_else(fail)?;
            let issuer_id = verification.issuer_agent_id.as_deref().ok_or_else(fail)?;
            let dispatch_id = verification.dispatch_id.as_deref().ok_or_else(fail)?;
            if agent_id != issuer_id || verification.capability_id.is_some() {
                return Err(fail());
            }
            let valid: i64 = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM agents a
                    JOIN verification_dispatches d ON d.id = ?2
                    WHERE a.id = ?1 AND a.role = 'supervisor'
                      AND a.status IN ('active', 'idle')
                      AND d.task_id = ?3
                      AND d.state IN ('pending', 'claimed', 'timed_out', 'resolved')
                      AND (?4 = 1 OR d.state != 'resolved')
                )",
                params![
                    agent_id,
                    dispatch_id,
                    verification.task_id,
                    allow_resolved as i64
                ],
                |row| row.get(0),
            )?;
            if valid == 1 { Ok(()) } else { Err(fail()) }
        }
        VerificationProvenance::TaskVerifier => {
            let agent_id = verification.agent_id.as_deref().ok_or_else(fail)?;
            let issuer_id = verification.issuer_agent_id.as_deref().ok_or_else(fail)?;
            let dispatch_id = verification.dispatch_id.as_deref().ok_or_else(fail)?;
            let capability_id = verification.capability_id.as_deref().ok_or_else(fail)?;
            // cas-8999: the dispatch's live owner vouches for the claim. That is
            // the issuer, or a supervisor that adopted the claim unchanged
            // across a restart; the verdict still names the original issuer.
            let valid: i64 = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM verification_capabilities c
                    JOIN verification_dispatches d ON d.id = c.dispatch_id
                    JOIN agents owner ON owner.id = d.owner_agent_id
                    WHERE c.id = ?1 AND c.task_id = ?2 AND c.dispatch_id = ?3
                      AND c.issuer_agent_id = ?4 AND c.verifier_agent_id = ?5
                      AND c.consumed_at IS NOT NULL
                      AND d.task_id = ?2 AND d.verifier_agent_id = ?5
                      AND d.capability_id = ?1
                      AND d.state IN ('claimed', 'resolved')
                      AND (?6 = 1 OR d.state != 'resolved')
                      AND owner.status IN ('active', 'idle')
                      AND (owner.id = c.issuer_agent_id OR owner.role = 'supervisor')
                )",
                params![
                    capability_id,
                    verification.task_id,
                    dispatch_id,
                    issuer_id,
                    agent_id,
                    allow_resolved as i64
                ],
                |row| row.get(0),
            )?;
            if valid == 1 { Ok(()) } else { Err(fail()) }
        }
    }
}

/// SQLite DDL for the `verifications` and `verification_issues` tables.
///
/// Re-exported via `cas_store::VERIFICATION_SCHEMA` so the migration runner in
/// `cas-cli` can bootstrap the base tables before applying ALTER migrations.
/// See cas-bdb9 / EPIC cas-9fdb.
pub const VERIFICATION_ISSUE_IMPACT_STATEMENT: &str =
    "ALTER TABLE verification_issues ADD COLUMN impact TEXT";

pub const VERIFICATION_ISSUE_TRIAGE_STATEMENT: &str =
    "ALTER TABLE verification_issues ADD COLUMN triage TEXT NOT NULL DEFAULT '{}'";

pub const VERIFICATION_DURATION_SOURCE_STATEMENT: &str =
    "ALTER TABLE verifications ADD COLUMN duration_source TEXT";

pub const VERIFICATION_STATUS_DETAIL_STATEMENT: &str =
    "ALTER TABLE verifications ADD COLUMN status_detail TEXT";
pub const VERIFICATION_STATUS_NORMALIZE_STATEMENT: &str =
    "UPDATE verifications SET status_detail = status, status = 'error'
     WHERE status IN ('pending', 'supervisor_call')";

pub const VERIFICATION_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS verifications (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    agent_id TEXT,
    verification_type TEXT NOT NULL DEFAULT 'task',
    provenance TEXT NOT NULL DEFAULT 'legacy',
    capability_id TEXT,
    dispatch_id TEXT,
    issuer_agent_id TEXT,
    status TEXT NOT NULL DEFAULT 'approved',
    status_detail TEXT,
    confidence REAL,
    summary TEXT NOT NULL DEFAULT '',
    files_reviewed TEXT NOT NULL DEFAULT '[]',
    duration_ms INTEGER,
    duration_source TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS verification_issues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    verification_id TEXT NOT NULL,
    file TEXT NOT NULL,
    line INTEGER,
    severity TEXT NOT NULL DEFAULT 'blocking',
    category TEXT NOT NULL,
    code TEXT NOT NULL DEFAULT '',
    problem TEXT NOT NULL,
    suggestion TEXT,
    triage TEXT NOT NULL DEFAULT '{}',
    impact TEXT,
    FOREIGN KEY (verification_id) REFERENCES verifications(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS verification_capabilities (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    dispatch_id TEXT,
    issuer_agent_id TEXT NOT NULL,
    verifier_agent_id TEXT,
    token_hash TEXT NOT NULL,
    issued_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    bound_at TEXT,
    consumed_at TEXT
);

CREATE TABLE IF NOT EXISTS verification_handoffs (
    capability_id TEXT PRIMARY KEY,
    issuer_agent_id TEXT NOT NULL,
    verifier_agent_id TEXT,
    tool_use_id_hash TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL,
    bound_at TEXT,
    consumed_at TEXT,
    FOREIGN KEY (capability_id) REFERENCES verification_capabilities(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS verification_dispatches (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    receipt_id TEXT,
    delivery_transaction_id TEXT,
    repository_proof TEXT,
    requester_agent_id TEXT NOT NULL,
    owner_agent_id TEXT NOT NULL,
    verifier_agent_id TEXT,
    capability_id TEXT,
    state TEXT NOT NULL DEFAULT 'pending',
    requested_at TEXT NOT NULL,
    deadline_at TEXT NOT NULL,
    resolved_at TEXT,
    recovery_action TEXT NOT NULL DEFAULT 'supervisor_redispatch_or_direct',
    reviewed_proof TEXT,
    owner_factory_session TEXT,
    owner_machine_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_verifications_task ON verifications(task_id);
CREATE INDEX IF NOT EXISTS idx_verifications_status ON verifications(status);
CREATE INDEX IF NOT EXISTS idx_verifications_created ON verifications(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_verification_issues_verification ON verification_issues(verification_id);
CREATE INDEX IF NOT EXISTS idx_verification_capabilities_task
    ON verification_capabilities(task_id, consumed_at, expires_at);
CREATE INDEX IF NOT EXISTS idx_verification_handoffs_child
    ON verification_handoffs(verifier_agent_id, state);
CREATE UNIQUE INDEX IF NOT EXISTS idx_verification_handoffs_pending_parent
    ON verification_handoffs(issuer_agent_id)
    WHERE state = 'pending';
CREATE INDEX IF NOT EXISTS idx_verification_dispatches_task
    ON verification_dispatches(task_id, requested_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_verification_dispatches_active_task
    ON verification_dispatches(task_id)
    WHERE state IN ('pending', 'claimed');
"#;

/// Additive m230 upgrade for dispatches written before repository proofs were
/// durable. Kept here so the store-open repair and numbered migration execute
/// the exact same DDL.
pub const VERIFICATION_DISPATCH_REPOSITORY_PROOF_STATEMENT: &str =
    "ALTER TABLE verification_dispatches ADD COLUMN repository_proof TEXT";

pub const VERIFICATION_DISPATCH_REVIEWED_PROOF_STATEMENT: &str =
    "ALTER TABLE verification_dispatches ADD COLUMN reviewed_proof TEXT";

pub const VERIFICATION_DISPATCH_OWNER_FACTORY_SESSION_STATEMENT: &str =
    "ALTER TABLE verification_dispatches ADD COLUMN owner_factory_session TEXT";

pub const VERIFICATION_DISPATCH_OWNER_MACHINE_STATEMENT: &str =
    "ALTER TABLE verification_dispatches ADD COLUMN owner_machine_id TEXT";

/// A verifier credential's lifetime from issue; its verdict cannot be recorded later.
pub const VERIFIER_CAPABILITY_TTL_MINUTES: i64 = 30;
const SERVER_HANDOFF_ID_PREFIX: &str = "vhnd-";

/// Newly issued capability. The bearer token exists only in this return value
/// and must be delivered directly to the verifier child; it is never stored.
#[derive(Clone)]
pub struct IssuedVerifierCapability {
    pub capability: VerifierCapability,
    pub token: String,
}

/// Trait for verification storage operations
pub trait VerificationStore: Send + Sync {
    /// Initialize the store (create tables)
    fn init(&self) -> Result<()>;

    /// Generate a new unique verification ID (e.g., ver-a1b2)
    fn generate_id(&self) -> Result<String>;

    /// Add a new verification with its issues
    fn add(&self, verification: &Verification) -> Result<()>;

    /// Get a verification by ID (includes issues)
    fn get(&self, id: &str) -> Result<Verification>;

    /// Update an existing verification
    fn update(&self, verification: &Verification) -> Result<()>;

    /// Delete a verification and its issues
    fn delete(&self, id: &str) -> Result<()>;

    /// Get verifications for a task
    fn get_for_task(&self, task_id: &str) -> Result<Vec<Verification>>;

    /// Get the most recent verification for a task
    fn get_latest_for_task(&self, task_id: &str) -> Result<Option<Verification>>;

    /// Get the most recent verification for a task of a specific type
    fn get_latest_for_task_by_type(
        &self,
        task_id: &str,
        verification_type: VerificationType,
    ) -> Result<Option<Verification>>;

    /// List recent verifications
    fn list_recent(&self, limit: usize) -> Result<Vec<Verification>>;

    /// List verifications by status
    fn list_by_status(&self, status: VerificationStatus) -> Result<Vec<Verification>>;

    /// Delete verifications older than the given number of days
    fn prune(&self, older_than_days: i64) -> Result<usize>;

    /// Close the store
    fn close(&self) -> Result<()>;
}

/// SQLite-based verification store
pub struct SqliteVerificationStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteVerificationStore {
    pub fn latest_repeated_rejection(&self, task_id: &str) -> Result<Option<(String, DateTime<Utc>, u64)>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        latest_repeated_rejection_with_conn(&conn, task_id)
    }

    /// Live tasks with two or more rejections. An open task nobody holds is
    /// shelved: it has no owner to hold, and starting it brings it back.
    pub fn tasks_with_repeated_rejections(&self, now: DateTime<Utc>) -> Result<Vec<String>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut query = conn.prepare_cached(
            "SELECT verifications.task_id FROM verifications JOIN tasks ON tasks.id = verifications.task_id
             WHERE verifications.status = 'rejected' AND verifications.created_at <= ?1
               AND tasks.status NOT IN ('closed', 'cancelled')
               AND NOT (tasks.status = 'open' AND COALESCE(tasks.assignee, '') = '')
             GROUP BY verifications.task_id HAVING COUNT(*) >= 2",
        )?;
        let rows = query.query_map(params![now.to_rfc3339()], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Open or create a SQLite verification store
    pub fn open(cas_dir: &Path) -> Result<Self> {
        let db_path = cas_dir.join("cas.db");
        let conn = crate::shared_db::shared_connection(&db_path)?;

        let store = Self { conn };

        store.init()?;
        Ok(store)
    }

    fn parse_verification(row: &rusqlite::Row) -> rusqlite::Result<Verification> {
        let verification_type_str: String = row.get(3)?;
        let verification_type =
            VerificationType::from_str(&verification_type_str).unwrap_or_default();

        let provenance_str: String = row.get(4)?;
        let provenance = VerificationProvenance::from_str(&provenance_str).unwrap_or_default();

        let status_str: String = row.get(8)?;
        let detail: Option<String> = row.get(14)?;
        let status = VerificationStatus::from_storage(&status_str, detail.as_deref());

        let created_at_str: String = row.get(13)?;
        let created_at = DateTime::parse_from_rfc3339(&created_at_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        let files_reviewed_json: String = row.get(11)?;
        let files_reviewed: Vec<String> =
            serde_json::from_str(&files_reviewed_json).unwrap_or_default();

        Ok(Verification {
            id: row.get(0)?,
            task_id: row.get(1)?,
            agent_id: row.get(2)?,
            verification_type,
            provenance,
            capability_id: row.get(5)?,
            dispatch_id: row.get(6)?,
            issuer_agent_id: row.get(7)?,
            status,
            confidence: row.get(9)?,
            summary: row.get(10)?,
            files_reviewed,
            duration_ms: row.get::<_, Option<i64>>(12)?.map(|v| v as u64),
            duration_source: row.get(15)?,
            created_at,
            issues: Vec::new(), // Issues loaded separately
        })
    }

    fn load_issues(
        conn: &Connection,
        verification_id: &str,
    ) -> Result<Vec<VerificationIssue>> {
        let mut stmt = conn.prepare_cached(
            "SELECT file, line, severity, category, code, problem, suggestion, triage, impact
             FROM verification_issues WHERE verification_id = ?1
             ORDER BY id",
        )?;

        let issues = stmt
            .query_map(params![verification_id], |row| {
                let severity_str: String = row.get(2)?;
                let severity = IssueSeverity::from_str(&severity_str).unwrap_or_default();

                Ok(VerificationIssue {
                    impact: row.get::<_, Option<String>>(8)?.and_then(|value| serde_json::from_str(&value).ok()),
                    triage: serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default(),
                    file: row.get(0)?,
                    line: row.get::<_, Option<i32>>(1)?.map(|v| v as u32),
                    severity,
                    category: row.get(3)?,
                    code: row.get(4)?,
                    problem: row.get(5)?,
                    suggestion: row.get(6)?,
                })
            })?
            .filter_map(|r| r.ok())
            .collect();

        Ok(issues)
    }

    fn load_issues_batch(
        &self,
        conn: &Connection,
        verification_ids: &[&str],
    ) -> Result<HashMap<String, Vec<VerificationIssue>>> {
        if verification_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let placeholders: Vec<String> = (0..verification_ids.len())
            .map(|i| format!("?{}", i + 1))
            .collect();
        let query = format!(
            "SELECT verification_id, file, line, severity, category, code, problem, suggestion, triage, impact
             FROM verification_issues WHERE verification_id IN ({})
             ORDER BY id",
            placeholders.join(", ")
        );

        let mut stmt = conn.prepare(&query)?;
        let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(verification_ids.len());
        for id in verification_ids {
            params_vec.push(id);
        }

        let rows = stmt.query_map(params_vec.as_slice(), |row| {
            let vid: String = row.get(0)?;
            let severity_str: String = row.get(3)?;
            let severity = IssueSeverity::from_str(&severity_str).unwrap_or_default();

            Ok((
                vid,
                VerificationIssue {
                    impact: row.get::<_, Option<String>>(9)?.and_then(|value| serde_json::from_str(&value).ok()),
                    triage: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
                    file: row.get(1)?,
                    line: row.get::<_, Option<i32>>(2)?.map(|v| v as u32),
                    severity,
                    category: row.get(4)?,
                    code: row.get(5)?,
                    problem: row.get(6)?,
                    suggestion: row.get(7)?,
                },
            ))
        })?;

        let mut map: HashMap<String, Vec<VerificationIssue>> = HashMap::new();
        for row in rows.filter_map(|r| r.ok()) {
            map.entry(row.0).or_default().push(row.1);
        }
        Ok(map)
    }

    fn attach_issues_batch(
        &self,
        conn: &Connection,
        verifications: &mut [Verification],
    ) -> Result<()> {
        let ids: Vec<&str> = verifications.iter().map(|v| v.id.as_str()).collect();
        let mut map = self.load_issues_batch(conn, &ids)?;
        for v in verifications.iter_mut() {
            v.issues = map.remove(&v.id).unwrap_or_default();
        }
        Ok(())
    }

    fn save_issues(&self, conn: &Connection, verification: &Verification) -> Result<()> {
        // Delete existing issues first
        conn.execute(
            "DELETE FROM verification_issues WHERE verification_id = ?1",
            params![verification.id],
        )?;

        // Insert new issues
        let mut stmt = conn.prepare_cached(
            "INSERT INTO verification_issues
             (verification_id, file, line, severity, category, code, problem, suggestion, triage, impact)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;

        for issue in &verification.issues {
            stmt.execute(params![
                verification.id,
                issue.file,
                issue.line.map(|v| v as i32),
                issue.severity.to_string(),
                issue.category,
                issue.code,
                issue.problem,
                issue.suggestion,
                serde_json::to_string(&issue.triage)?,
                issue.impact.map(|impact| serde_json::to_string(&impact)).transpose()?,
            ])?;
        }

        Ok(())
    }
}

/// Return the verdict bound to one exact durable proof-cycle dispatch.
///
/// Legacy task-wide rows have `dispatch_id IS NULL` and are intentionally
/// invisible here so they cannot authorize a current close cycle.
pub fn get_verification_for_dispatch(
    cas_dir: &Path,
    dispatch_id: &str,
) -> Result<Option<Verification>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    get_verification_for_dispatch_with_conn(&conn, dispatch_id)
}

pub fn get_verification_for_dispatch_with_conn(
    conn: &Connection,
    dispatch_id: &str,
) -> Result<Option<Verification>> {
    let verification = conn
        .query_row(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications WHERE dispatch_id = ?1
             ORDER BY created_at DESC, id DESC LIMIT 1",
            params![dispatch_id],
            SqliteVerificationStore::parse_verification,
        )
        .optional()
        .map_err(StoreError::Database)?;
    match verification {
        Some(mut verification) => {
            verification.issues = SqliteVerificationStore::load_issues(conn, &verification.id)?;
            Ok(Some(verification))
        }
        None => Ok(None),
    }
}

/// Add a verification record using an existing connection (for cross-store transactions).
///
/// Caller is responsible for managing the transaction. Does not save issues -
/// call `save_verification_issues_with_conn` separately.
fn insert_verification_with_conn(conn: &Connection, verification: &Verification) -> Result<()> {
    let files_reviewed_json =
        serde_json::to_string(&verification.files_reviewed).unwrap_or_else(|_| "[]".to_string());

    conn.execute(
        "INSERT INTO verifications
         (id, task_id, agent_id, verification_type, provenance, capability_id, dispatch_id,
          issuer_agent_id, status, confidence, summary, files_reviewed, duration_ms, created_at, status_detail, duration_source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            verification.id,
            verification.task_id,
            verification.agent_id,
            verification.verification_type.to_string(),
            verification.provenance.to_string(),
            verification.capability_id,
            verification.dispatch_id,
            verification.issuer_agent_id,
            verification.status.storage_status(),
            verification.confidence,
            verification.summary,
            files_reviewed_json,
            verification.duration_ms.map(|v| v as i64),
            verification.created_at.to_rfc3339(),
            verification.status.storage_detail(),
            verification.duration_source,
        ],
    )?;

    // Save issues inline
    save_verification_issues_with_conn(conn, &verification)?;

    Ok(())
}

pub fn add_verification_with_conn(conn: &Connection, verification: &Verification) -> Result<()> {
    let verification = sanitized_verification_for_write(verification);
    validate_verification_authority_with_conn(conn, &verification, false)?;
    insert_verification_with_conn(conn, &verification)
}

/// Persist an internal close-flow verification that cannot be supplied through
/// the generic store contract.
pub fn add_system_verification(cas_dir: &Path, verification: &Verification) -> Result<()> {
    if verification.provenance != VerificationProvenance::System {
        return Err(StoreError::Parse(
            "internal verification write requires system provenance".to_string(),
        ));
    }
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    insert_verification_with_conn(&conn, verification)
}

/// A local dispatch nobody can still resolve: it timed out, or it is still
/// pending or claimed past its deadline (a crashed verifier). A peer approval
/// of the delivered tip may supersede it (GH #1913); a live or already
/// resolved local cycle keeps its ownership.
pub fn verification_dispatch_is_stale(dispatch: &VerificationDispatch, now: DateTime<Utc>) -> bool {
    match dispatch.state {
        VerificationDispatchState::TimedOut => true,
        VerificationDispatchState::Pending | VerificationDispatchState::Claimed => dispatch.deadline_at <= now,
        VerificationDispatchState::Resolved | VerificationDispatchState::Invalidated => false,
    }
}

/// Atomically admit daemon-validated peer authority into the existing proof
/// records. Generic store writes cannot mint this provenance. A replay never
/// updates a verdict or replaces a local verification cycle. A newer source
/// review may supersede its stale admitted peer approval, retaining both rows.
pub fn import_peer_premerge_verification(
    cas_dir: &Path,
    expected_task: &Task,
    dispatch: &VerificationDispatch,
    verification: &Verification,
    approval_event: &Event,
) -> Result<bool> {
    let fail = || StoreError::Parse("peer pre-merge proof does not match the current delivery cycle".into());
    let attestation = dispatch.repository.as_ref()
        .and_then(|proof| proof.peer_premerge.as_ref()).ok_or_else(fail)?;
    let receipt = &attestation.receipt;
    if receipt.status != VerificationStatus::Approved
        || verification.provenance != VerificationProvenance::PeerAttested
        || verification.status != VerificationStatus::Approved
        || dispatch.state != VerificationDispatchState::Resolved
        || dispatch.id != receipt.dispatch_id || verification.id != receipt.verdict_id
        || dispatch.task_id != receipt.task_id || verification.task_id != receipt.task_id
        || verification.dispatch_id.as_deref() != Some(dispatch.id.as_str())
        || verification.issuer_agent_id.as_deref() != Some(receipt.supervisor_id.as_str())
        || expected_task.id != receipt.task_id || expected_task.is_terminal()
        || expected_task.deliverables.factory_branch_anchor.as_deref() != Some(receipt.source_sha.as_str())
        || attestation.message_id.is_empty() || attestation.sender_machine_id.is_empty()
        || attestation.sender_session.is_empty()
    { return Err(fail()); }
    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let updated: String = tx.query_row("SELECT updated_at FROM tasks WHERE id=?1", [&expected_task.id], |row| row.get(0))?;
    if DateTime::parse_from_rfc3339(&updated).map_err(|_| fail())?.with_timezone(&Utc) != expected_task.updated_at {
        return Err(fail());
    }
    let mut superseded = None;
    if let Some(existing) = get_latest_verification_dispatch_with_conn(&tx, &expected_task.id)? {
        if existing == *dispatch {
            // The exact imported row is immutable, including transport identity.
            let existing_verdict: Option<String> = tx.query_row(
                "SELECT id FROM verifications WHERE dispatch_id=?1 AND provenance='peer_attested' AND status='approved'",
                [&dispatch.id], |row| row.get(0),
            ).optional()?;
            if existing_verdict.as_deref() == Some(verification.id.as_str()) { return Ok(false); }
        }
        let prior = existing.repository.as_ref().and_then(|proof| proof.peer_premerge.as_ref());
        let old_verdict: Option<(String, String, String, Option<String>)> = tx.query_row(
            "SELECT id,provenance,status,issuer_agent_id FROM verifications WHERE dispatch_id=?1
             ORDER BY created_at DESC,id DESC LIMIT 1",
            [&existing.id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).optional()?;
        // The approval must also be the newer proof, or the superseded row
        // would stay the task's latest dispatch.
        let stale_local = prior.is_none() && old_verdict.is_none() && existing.id != dispatch.id
            && dispatch.requested_at > existing.requested_at
            && verification_dispatch_is_stale(&existing, Utc::now());
        let replaceable = stale_local || matches!(existing.state, VerificationDispatchState::Resolved | VerificationDispatchState::Invalidated)
            && existing.id != dispatch.id && dispatch.requested_at > existing.requested_at
            && prior.is_some_and(|prior| {
                prior.receipt.status == VerificationStatus::Approved
                    && prior.receipt.dispatch_id == existing.id
                    && prior.receipt.verdict_id != receipt.verdict_id
                    && prior.receipt.source_sha != receipt.source_sha
                    && prior.receipt.project_id == receipt.project_id
                    && prior.receipt.target_branch == receipt.target_branch
                    && prior.receipt.supervisor_id == receipt.supervisor_id
                    && prior.sender_machine_id == attestation.sender_machine_id
                    && old_verdict.as_ref().is_some_and(|(id, provenance, status, issuer)| {
                        id == &prior.receipt.verdict_id && provenance == "peer_attested" && status == "approved"
                            && issuer.as_deref() == Some(receipt.supervisor_id.as_str())
                    })
            });
        if !replaceable {
            return Err(StoreError::VerificationDispatchConflict { dispatch: Box::new(existing) });
        }
        tx.execute("UPDATE verification_dispatches SET state='invalidated' WHERE id=?1", [&existing.id])?;
        superseded = Some((existing, stale_local));
    }
    // Legacy local verdicts also represent an existing proof cycle.
    let has_verdict: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM verifications WHERE task_id=?1)", [&expected_task.id], |row| row.get(0))?;
    if has_verdict && superseded.is_none() { return Err(fail()); }
    tx.execute(
        "INSERT INTO verification_dispatches
         (id,task_id,receipt_id,repository_proof,requester_agent_id,owner_agent_id,state,requested_at,deadline_at,resolved_at,recovery_action)
         VALUES (?1,?2,?10,?3,?4,?5,'resolved',?6,?7,?8,?9)",
        params![dispatch.id,dispatch.task_id,
            serde_json::to_string(&dispatch.repository).map_err(|_| fail())?,
            dispatch.requester_agent_id,dispatch.owner_agent_id,
            dispatch.requested_at.to_rfc3339(),dispatch.deadline_at.to_rfc3339(),
            dispatch.resolved_at.map(|at| at.to_rfc3339()),dispatch.recovery_action.to_string(),dispatch.receipt_id],
    )?;
    insert_verification_with_conn(&tx, verification)?;
    record_event_with_conn(&tx, approval_event)?;
    if let Some((prior, stale_local)) = superseded {
        let (summary, code) = if stale_local {
            ("Peer approval superseded a stale local verification dispatch", "peer_premerge_stale_dispatch_superseded")
        } else {
            ("Peer approval replaced after source review of repaired delivery", "peer_premerge_approval_replaced")
        };
        let event = Event::new(EventType::VerificationAdded, EventEntityType::Task, &expected_task.id, summary)
            .with_metadata(serde_json::json!({
                "code": code,
                "old_dispatch_id": prior.id, "new_dispatch_id": dispatch.id,
                "old_source_sha": prior.repository.as_ref().and_then(|proof| proof.peer_premerge.as_ref())
                    .map(|peer| peer.receipt.source_sha.as_str()),
                "new_source_sha": receipt.source_sha, "verdict_id": verification.id,
                "message_id": attestation.message_id, "sender_machine_id": attestation.sender_machine_id,
                "supervisor_id": receipt.supervisor_id,
            }));
        record_event_with_conn(&tx, &event)?;
    }
    tx.commit()?;
    Ok(true)
}

/// Update mutable result fields on an existing internal close-flow record.
pub fn update_system_verification(cas_dir: &Path, verification: &Verification) -> Result<()> {
    if verification.provenance != VerificationProvenance::System {
        return Err(StoreError::Parse(
            "internal verification update requires system provenance".to_string(),
        ));
    }
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let existing = conn
        .query_row(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                duration_ms, created_at, status_detail, duration_source FROM verifications WHERE id = ?1",
            params![verification.id],
            SqliteVerificationStore::parse_verification,
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(verification.id.clone()))?;
    if existing.task_id != verification.task_id
        || existing.agent_id != verification.agent_id
        || existing.verification_type != verification.verification_type
        || existing.provenance != verification.provenance
        || existing.capability_id != verification.capability_id
        || existing.dispatch_id != verification.dispatch_id
        || existing.issuer_agent_id != verification.issuer_agent_id
    {
        return Err(StoreError::Parse(
            "verification authority and identity fields are immutable".to_string(),
        ));
    }
    let files =
        serde_json::to_string(&verification.files_reviewed).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        "UPDATE verifications SET status = ?2, confidence = ?3, summary = ?4,
         files_reviewed = ?5, duration_ms = ?6, status_detail = ?7, duration_source = ?8 WHERE id = ?1",
        params![
            verification.id,
            verification.status.storage_status(),
            verification.confidence,
            verification.summary,
            files,
            verification.duration_ms.map(|v| v as i64),
            verification.status.storage_detail(),
            verification.duration_source,
        ],
    )?;
    save_verification_issues_with_conn(&conn, verification)
}

/// Save verification issues using an existing connection (for cross-store transactions).
pub fn save_verification_issues_with_conn(
    conn: &Connection,
    verification: &Verification,
) -> Result<()> {
    let verification = sanitized_verification_for_write(verification);
    conn.execute(
        "DELETE FROM verification_issues WHERE verification_id = ?1",
        params![verification.id],
    )?;

    let mut stmt = conn.prepare_cached(
        "INSERT INTO verification_issues
         (verification_id, file, line, severity, category, code, problem, suggestion, triage, impact)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;

    for issue in &verification.issues {
        stmt.execute(params![
            verification.id,
            issue.file,
            issue.line.map(|v| v as i32),
            issue.severity.to_string(),
            issue.category,
            issue.code,
            issue.problem,
            issue.suggestion,
            serde_json::to_string(&issue.triage)?,
                issue.impact.map(|impact| serde_json::to_string(&impact)).transpose()?,
        ])?;
    }

    Ok(())
}

fn capability_token_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cas-verifier-capability-v1\0");
    hasher.update(token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn verifier_handoff_tool_hash(tool_use_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cas-verifier-handoff-tool-v1\0");
    hasher.update(tool_use_id.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn verifier_handoff_secret_hash(secret: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cas-verifier-handoff-secret-v1\0");
    hasher.update(secret);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_server_handoff(capability: &VerifierCapability) -> bool {
    capability.id.starts_with(SERVER_HANDOFF_ID_PREFIX)
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.as_bytes()
        .iter()
        .zip(right.as_bytes())
        .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

fn capability_id_from_token(token: &str) -> Result<&str> {
    let Some((id, secret)) = token.split_once('.') else {
        return Err(StoreError::Parse(
            "malformed verifier capability".to_string(),
        ));
    };
    if !id.starts_with("vcap-")
        || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        || secret.len() < 32
    {
        return Err(StoreError::Parse(
            "malformed verifier capability".to_string(),
        ));
    }
    Ok(id)
}

/// Validate a bearer against its stored digest without binding or consuming it.
///
/// This exists so the MCP boundary can persist an exact dispatch timeout
/// before beginning the verdict transaction. The raw token is never returned.
pub fn inspect_verifier_capability(cas_dir: &Path, token: &str) -> Result<VerifierCapability> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let id = capability_id_from_token(token)?;
    let capability = load_capability_with_conn(&conn, id)?;
    if !constant_time_eq(&capability.token_hash, &capability_token_hash(token)) {
        return Err(StoreError::Parse(
            "verifier capability is invalid".to_string(),
        ));
    }
    Ok(capability)
}

fn load_capability_with_conn(conn: &Connection, id: &str) -> Result<VerifierCapability> {
    conn.query_row(
        "SELECT id, task_id, dispatch_id, issuer_agent_id, verifier_agent_id, token_hash,
                issued_at, expires_at, bound_at, consumed_at
         FROM verification_capabilities WHERE id = ?1",
        params![id],
        |row| {
            let parse_time = |index| -> rusqlite::Result<DateTime<Utc>> {
                let value: String = row.get(index)?;
                DateTime::parse_from_rfc3339(&value)
                    .map(|time| time.with_timezone(&Utc))
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            index,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })
            };
            let parse_optional_time = |index| -> rusqlite::Result<Option<DateTime<Utc>>> {
                let value: Option<String> = row.get(index)?;
                value
                    .map(|value| {
                        DateTime::parse_from_rfc3339(&value)
                            .map(|time| time.with_timezone(&Utc))
                            .map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    index,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })
                    })
                    .transpose()
            };
            Ok(VerifierCapability {
                id: row.get(0)?,
                task_id: row.get(1)?,
                dispatch_id: row.get(2)?,
                issuer_agent_id: row.get(3)?,
                verifier_agent_id: row.get(4)?,
                token_hash: row.get(5)?,
                issued_at: parse_time(6)?,
                expires_at: parse_time(7)?,
                bound_at: parse_optional_time(8)?,
                consumed_at: parse_optional_time(9)?,
            })
        },
    )
    .map_err(|error| match error {
        rusqlite::Error::QueryReturnedNoRows => {
            StoreError::NotFound("verifier capability".to_string())
        }
        other => StoreError::Database(other),
    })
}

fn parse_dispatch(row: &rusqlite::Row) -> rusqlite::Result<VerificationDispatch> {
    let parse_time = |index| -> rusqlite::Result<DateTime<Utc>> {
        let value: String = row.get(index)?;
        DateTime::parse_from_rfc3339(&value)
            .map(|time| time.with_timezone(&Utc))
            .map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
    };
    let parse_optional_time = |index| -> rusqlite::Result<Option<DateTime<Utc>>> {
        let value: Option<String> = row.get(index)?;
        value
            .map(|value| {
                DateTime::parse_from_rfc3339(&value)
                    .map(|time| time.with_timezone(&Utc))
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            index,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })
            })
            .transpose()
    };
    let repository = row
        .get::<_, Option<String>>(4)?
        .map(|value| {
            serde_json::from_str(&value).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()?;
    let state_value: String = row.get(9)?;
    let state = VerificationDispatchState::from_str(&state_value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let recovery_value: String = row.get(13)?;
    let recovery_action =
        VerificationRecoveryAction::from_str(&recovery_value).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                13,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    Ok(VerificationDispatch {
        id: row.get(0)?,
        task_id: row.get(1)?,
        receipt_id: row.get(2)?,
        delivery_transaction_id: row.get(3)?,
        repository,
        requester_agent_id: row.get(5)?,
        owner_agent_id: row.get(6)?,
        owner_factory_session: row.get(14)?,
        owner_machine_id: row.get(15)?,
        verifier_agent_id: row.get(7)?,
        capability_id: row.get(8)?,
        state,
        requested_at: parse_time(10)?,
        deadline_at: parse_time(11)?,
        resolved_at: parse_optional_time(12)?,
        recovery_action,
    })
}

pub fn get_latest_verification_dispatch_with_conn(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<VerificationDispatch>> {
    conn.query_row(
        "SELECT id, task_id, receipt_id, delivery_transaction_id, repository_proof, requester_agent_id,
                owner_agent_id, verifier_agent_id, capability_id, state, requested_at,
                deadline_at, resolved_at, recovery_action, owner_factory_session, owner_machine_id
         FROM verification_dispatches
         WHERE task_id = ?1
         ORDER BY requested_at DESC, id DESC
         LIMIT 1",
        params![task_id],
        parse_dispatch,
    )
    .optional()
    .map_err(StoreError::Database)
}

/// Return the latest typed dispatch for one task.
pub fn get_latest_verification_dispatch(
    cas_dir: &Path,
    task_id: &str,
) -> Result<Option<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    get_latest_verification_dispatch_with_conn(&conn, task_id)
}

/// cas-e54c: whether the task's criteria stand amended since the rejected review
/// and a live registered supervisor ruled on exactly those criteria after it
/// closed: the current [`cas_types::acceptance_digest`] differs from the one the
/// rejection judged and equals the one stamped on a DECISION note recorded
/// later. The notes tool stamps both fields, and only for that authority, so a
/// worker cannot author one, a decision on unchanged criteria does not count, and
/// restoring the rejected criteria withdraws the amendment. The unchanged
/// rejected tip then earns a review of the amended requirements; otherwise the
/// same tip stays refused.
fn premerge_repair_amended_with_conn(
    conn: &Connection,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<bool> {
    let Some(rejected) = repair.acceptance.as_deref() else { return Ok(false) };
    let tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('events', 'tasks')",
        [], |row| row.get(0),
    )?;
    if tables < 2 { return Ok(false); }
    let Some(criteria) = conn.query_row(
        "SELECT acceptance_criteria FROM tasks WHERE id = ?1", params![task_id], |row| row.get::<_, String>(0),
    ).optional()? else { return Ok(false) };
    let current = cas_types::acceptance_digest(&criteria);
    if current == rejected { return Ok(false); }
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM verification_dispatches d
            JOIN (SELECT entity_id, created_at,
                         CASE WHEN json_valid(metadata) THEN metadata ELSE '{}' END AS meta
                  FROM events WHERE entity_type = 'task' AND event_type = 'task_note_added') m
              ON m.entity_id = d.task_id
            WHERE d.id = ?1 AND d.task_id = ?2 AND d.resolved_at IS NOT NULL
              AND json_type(m.meta, '$.supervisor_decision') = 'text'
              AND json_extract(m.meta, '$.acceptance') = ?3
              AND julianday(m.created_at) > julianday(d.resolved_at))",
        params![repair.dispatch_id, task_id, current], |row| row.get(0),
    )?)
}

/// See [`premerge_repair_amended_with_conn`].
pub fn premerge_repair_amended(
    cas_dir: &Path,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<bool> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    premerge_repair_amended_with_conn(&conn, task_id, repair)
}

/// Whether any proof cycle still owns live verification work for this task.
/// Do not infer this from the latest row: older claimed work can still exist.
pub fn has_active_verification_dispatch(cas_dir: &Path, task_id: &str) -> Result<bool> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM verification_dispatches WHERE task_id=?1 AND state IN ('pending','claimed'))",
        [task_id],
        |row| row.get(0),
    )
    .map_err(StoreError::Database)
}

/// Latest verification dispatch, bound verdict (if any), and boundary timestamp
/// (`resolved_at` or `requested_at`) per task id.
///
/// Read-only (runs no DDL) so director snapshots can query it on every refresh
/// without contending on write locks. Prefers any active (`pending`/`claimed`)
/// dispatch over older rows so concurrent cycles cannot hide live review work.
/// Includes `invalidated` top rows so callers can reject stale merge receipts
/// written before the invalidation boundary.
pub fn latest_verification_dispatch_states(
    cas_dir: &Path,
    task_ids: &[String],
) -> Result<
    HashMap<
        String,
        (
            String,
            VerificationDispatchState,
            Option<VerificationStatus>,
            Option<DateTime<Utc>>,
        ),
    >,
> {
    if task_ids.is_empty() || !cas_dir.join("cas.db").is_file() {
        return Ok(HashMap::new());
    }
    let conn = crate::shared_db::shared_connection(&cas_dir.join("cas.db"))?;
    let conn = crate::shared_db::lock_connection(&conn)?;
    let has_dispatches: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'verification_dispatches')",
        [],
        |row| row.get(0),
    )?;
    if !has_dispatches {
        return Ok(HashMap::new());
    }
    let has_verifications: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'verifications')",
        [],
        |row| row.get(0),
    )?;
    let has_status_detail: bool = has_verifications
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('verifications') WHERE name = 'status_detail')",
            [],
            |row| row.get(0),
        )?;
    let verdict_select = if has_status_detail {
        "(SELECT v.status FROM verifications v WHERE v.dispatch_id = d.id ORDER BY v.created_at DESC, v.id DESC LIMIT 1), \
         (SELECT v.status_detail FROM verifications v WHERE v.dispatch_id = d.id ORDER BY v.created_at DESC, v.id DESC LIMIT 1)"
    } else if has_verifications {
        "(SELECT v.status FROM verifications v WHERE v.dispatch_id = d.id ORDER BY v.created_at DESC, v.id DESC LIMIT 1), NULL"
    } else {
        "NULL, NULL"
    };

    let mut result = HashMap::new();
    let mut seen = std::collections::HashSet::with_capacity(task_ids.len());
    for chunk in task_ids.chunks(400) {
        let placeholders = (1..=chunk.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT d.task_id, d.id, d.state, {verdict_select}, COALESCE(d.resolved_at, d.requested_at)
             FROM verification_dispatches d
             WHERE d.task_id IN ({placeholders})
             ORDER BY d.task_id,
                      CASE WHEN d.state IN ('pending', 'claimed') THEN 0 ELSE 1 END,
                      d.requested_at DESC,
                      d.id DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (task_id, dispatch_id, state_str, verdict_status, verdict_detail, boundary_str) =
                row?;
            if !seen.insert(task_id.clone()) {
                continue;
            }
            let Ok(state) = VerificationDispatchState::from_str(&state_str) else {
                continue;
            };
            let boundary_at = boundary_str
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let verdict = (state != VerificationDispatchState::Invalidated)
                .then(|| {
                    verdict_status.as_deref().map(|status| {
                        VerificationStatus::from_storage(status, verdict_detail.as_deref())
                    })
                })
                .flatten();
            result.insert(task_id, (dispatch_id, state, verdict, boundary_at));
        }
    }
    Ok(result)
}

pub fn verification_dispatch_reviewed_proof_with_conn(conn: &Connection, dispatch_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT reviewed_proof FROM verification_dispatches WHERE id = ?1",
        params![dispatch_id], |row| row.get(0),
    ).map_err(StoreError::Database)
}

pub fn get_verification_dispatch_with_conn(
    conn: &Connection,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    conn.query_row(
        "SELECT id, task_id, receipt_id, delivery_transaction_id, repository_proof, requester_agent_id,
                owner_agent_id, verifier_agent_id, capability_id, state, requested_at,
                deadline_at, resolved_at, recovery_action, owner_factory_session, owner_machine_id
         FROM verification_dispatches WHERE id = ?1",
        params![dispatch_id],
        parse_dispatch,
    )
    .map_err(|error| match error {
        rusqlite::Error::QueryReturnedNoRows => {
            StoreError::NotFound("verification dispatch".to_string())
        }
        other => StoreError::Database(other),
    })
}

/// Return one exact durable proof-cycle dispatch.
pub fn get_verification_dispatch(
    cas_dir: &Path,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    get_verification_dispatch_with_conn(&conn, dispatch_id)
}

/// Resolve a task verifier's dispatch reference to the current pending cycle
/// when a previous task-only repository cycle was superseded without changing
/// its exact proof boundary.
///
/// Supervisor-direct verification normally names the dispatch it was handed.
/// A close retry can, however, retire that row and mint a replacement before
/// the supervisor submits the verdict. Reusing the old id is safe only when
/// both rows are task-only repository cycles with byte-for-byte identical
/// repository proofs; receipt-bound delivery cycles and changed tips remain
/// exact and are never aliased.
pub fn resolve_verification_dispatch_for_add_with_conn(
    conn: &Connection,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let requested = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    if requested.state != VerificationDispatchState::Invalidated {
        return Ok(requested);
    }

    let Some(current) = get_latest_verification_dispatch_with_conn(conn, &requested.task_id)?
    else {
        return Ok(requested);
    };
    let requested_receipt = requested.receipt().map_err(StoreError::Parse)?;
    let current_receipt = current.receipt().map_err(StoreError::Parse)?;
    let same_task_only_proof = requested_receipt == current_receipt
        && requested_receipt.transaction().is_none()
        && requested.repository.is_some()
        && requested.repository == current.repository;
    if current.id != requested.id
        && matches!(
            current.state,
            VerificationDispatchState::Pending | VerificationDispatchState::Claimed
        )
        && same_task_only_proof
    {
        return Ok(current);
    }
    Ok(requested)
}

/// Resolve a task verifier's dispatch reference using a fresh store
/// connection. See [`resolve_verification_dispatch_for_add_with_conn`].
pub fn resolve_verification_dispatch_for_add(
    cas_dir: &Path,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    resolve_verification_dispatch_for_add_with_conn(&conn, dispatch_id)
}

/// Create one durable task-scoped dispatch, returning an existing active
/// dispatch when a retry races the same pending transition.
pub fn create_verification_dispatch_bound(
    cas_dir: &Path,
    task_id: &str,
    requester_agent_id: &str,
    owner_agent_id: &str,
    boundary: &VerificationProofBoundary,
    deadline_at: DateTime<Utc>,
    supervisor_recovery: bool,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    // Pooled connection: take the write lock without holding the process
    // mutex across the wait (cas-3f65e), then run the in-transaction body.
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = create_verification_dispatch_bound_in_transaction(
        &tx,
        task_id,
        requester_agent_id,
        owner_agent_id,
        boundary,
        None,
        deadline_at,
        supervisor_recovery,
    )?;
    tx.commit()?;
    Ok(dispatch)
}

/// Create an exact dispatch on a caller-owned SQLite transaction.
///
/// This is used to make delivery receipt, transaction, and proof-boundary
/// intent one atomic persistence step. An autocommit connection is promoted
/// to an IMMEDIATE transaction here; callers with an existing transaction
/// must acquire its write lock before invoking this function.
pub fn create_verification_dispatch_bound_with_conn(
    conn: &Connection,
    task_id: &str,
    requester_agent_id: &str,
    owner_agent_id: &str,
    boundary: &VerificationProofBoundary,
    deadline_at: DateTime<Utc>,
    supervisor_recovery: bool,
) -> Result<VerificationDispatch> {
    create_verification_dispatch_reviewing_with_conn(
        conn,
        task_id,
        requester_agent_id,
        owner_agent_id,
        boundary,
        None,
        deadline_at,
        supervisor_recovery,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_verification_dispatch_reviewing_with_conn(
    conn: &Connection,
    task_id: &str,
    requester_agent_id: &str,
    owner_agent_id: &str,
    boundary: &VerificationProofBoundary,
    reviewed_proof: Option<&str>,
    deadline_at: DateTime<Utc>,
    supervisor_recovery: bool,
) -> Result<VerificationDispatch> {
    if conn.is_autocommit() {
        let tx = crate::shared_db::begin_immediate_with_retry(conn)?;
        let dispatch = create_verification_dispatch_bound_in_transaction(
            &tx,
            task_id,
            requester_agent_id,
            owner_agent_id,
            boundary,
            reviewed_proof,
            deadline_at,
            supervisor_recovery,
        )?;
        tx.commit()?;
        return Ok(dispatch);
    }

    create_verification_dispatch_bound_in_transaction(
        conn,
        task_id,
        requester_agent_id,
        owner_agent_id,
        boundary,
        reviewed_proof,
        deadline_at,
        supervisor_recovery,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_verification_dispatch_bound_in_transaction(
    conn: &Connection,
    task_id: &str,
    requester_agent_id: &str,
    owner_agent_id: &str,
    boundary: &VerificationProofBoundary,
    reviewed_proof: Option<&str>,
    deadline_at: DateTime<Utc>,
    supervisor_recovery: bool,
) -> Result<VerificationDispatch> {
    if let Some(existing) = get_latest_verification_dispatch_with_conn(&conn, task_id)?
        && matches!(
            existing.state,
            VerificationDispatchState::Pending | VerificationDispatchState::Claimed
        )
    {
        if existing.requester_agent_id == requester_agent_id
            && existing.owner_agent_id == owner_agent_id
            && existing.receipt().map_err(StoreError::Parse)? == boundary.receipt().map_err(StoreError::Parse)?
            && existing.repository == boundary.repository
        {
            return Ok(existing);
        }
        return Err(StoreError::VerificationDispatchConflict {
            dispatch: Box::new(existing),
        });
    }
    if let Some(existing) = get_latest_verification_dispatch_with_conn(&conn, task_id)?
        && existing.state == VerificationDispatchState::TimedOut
        && !supervisor_recovery
        // A task-only retry requests a new review; it grants no approval and
        // leaves the expired row available for audit. Delivery receipt recovery
        // still requires supervisor authority, including partial boundaries.
        && (existing.receipt_id.is_some() || existing.delivery_transaction_id.is_some()
            || boundary.receipt_id.is_some() || boundary.delivery_transaction_id.is_some())
    {
        return Err(StoreError::Parse(format!(
            "verification dispatch {} timed out; registered-supervisor recovery must name it",
            existing.id
        )));
    }

    // Guard every mint, including receipt-path closes. Exact pending replays
    // above remain idempotent; a synthetic candidate head is never a source.
    let has_tasks: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks')",
        [], |row| row.get(0),
    )?;
    if has_tasks && let Some(json) = conn.query_row(
        "SELECT deliverables FROM tasks WHERE id = ?1", params![task_id], |row| row.get::<_, String>(0),
    ).optional()? {
        let deliverables: TaskDeliverables = serde_json::from_str(&json)?;
        if let Some(repair) = &deliverables.premerge_repair
            && repair.repair_cycle == crate::delivery_cycle::row_counter(&deliverables)
        {
            let source = if let Some((receipt_id, transaction_id)) = boundary.receipt().map_err(StoreError::Parse)?.transaction() {
                // Atomic receipt constructors persist this row first, under
                // the same write lock. Any refusal rolls the whole intent back.
                conn.query_row(
                    "SELECT r.commit_sha FROM worker_completion_receipts r
                     JOIN worker_delivery_transactions t ON t.receipt_id = r.id
                     WHERE r.id = ?1 AND t.id = ?2 AND r.task_id = ?3 AND t.task_id = ?3",
                    params![receipt_id, transaction_id, task_id], |row| row.get::<_, String>(0),
                ).optional()?
            } else { deliverables.factory_branch_anchor.clone() };
            let unprovable = source.as_deref().is_none_or(|source|
                !matches!(source.len(), 40 | 64) || !source.bytes().all(|byte| byte.is_ascii_hexdigit()));
            let same_tip = source.as_deref().is_some_and(|source| source.eq_ignore_ascii_case(&repair.rejected_anchor));
            if unprovable || (same_tip && !premerge_repair_amended_with_conn(conn, task_id, repair)?) {
                return Err(StoreError::PremergeRepairRequiresNewCommit { dispatch_id: repair.dispatch_id.clone() });
            }
        }
    }
    let has_agents: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agents')",
        [], |row| row.get(0),
    )?;
    let (owner_factory_session, owner_machine_id) = if has_agents {
        conn.query_row(
            "SELECT NULLIF(trim(factory_session), ''), machine_id FROM agents WHERE id = ?1 AND status IN ('active', 'idle')",
            params![owner_agent_id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?.unwrap_or_default()
    } else {
        (None, None)
    };
    let requested_at = Utc::now();
    let dispatch = VerificationDispatch {
        id: format!("vdispatch-{:032x}", rand::random::<u128>()),
        task_id: task_id.to_string(),
        receipt_id: boundary.receipt_id.clone(),
        delivery_transaction_id: boundary.delivery_transaction_id.clone(),
        repository: boundary.repository.clone(),
        requester_agent_id: requester_agent_id.to_string(),
        owner_agent_id: owner_agent_id.to_string(),
        owner_factory_session,
        owner_machine_id,
        verifier_agent_id: None,
        capability_id: None,
        state: VerificationDispatchState::Pending,
        requested_at,
        deadline_at,
        resolved_at: None,
        recovery_action: VerificationRecoveryAction::SupervisorRedispatchOrDirect,
    };
    conn.execute(
        "INSERT INTO verification_dispatches
         (id, task_id, receipt_id, delivery_transaction_id, repository_proof, requester_agent_id,
          owner_agent_id, verifier_agent_id, capability_id, state, requested_at,
          deadline_at, resolved_at, recovery_action, reviewed_proof, owner_factory_session, owner_machine_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9, ?10, NULL, ?11, ?12, ?13, ?14)",
        params![
            dispatch.id,
            dispatch.task_id,
            dispatch.receipt_id,
            dispatch.delivery_transaction_id,
            dispatch
                .repository
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|error| StoreError::Parse(format!("invalid repository proof: {error}")))?,
            dispatch.requester_agent_id,
            dispatch.owner_agent_id,
            dispatch.state.to_string(),
            dispatch.requested_at.to_rfc3339(),
            dispatch.deadline_at.to_rfc3339(),
            dispatch.recovery_action.to_string(),
            reviewed_proof,
            dispatch.owner_factory_session,
            dispatch.owner_machine_id,
        ],
    )?;
    // Partial legacy boundaries still need to be persisted for timeout recovery.
    if matches!(boundary.receipt(), Ok(cas_types::VerificationReceipt::DeliveryCycle(_))) {
        record_delivery_reason_with_conn(
            conn, task_id, &DeliveryReason::VerifierQueued, Some(&dispatch.id),
            requester_agent_id, requested_at,
        )?;
    }
    Ok(dispatch)
}

/// Backward-compatible task-only dispatch creation.
///
/// A timed-out task-only cycle may request a fresh pending review. Receipt-bound
/// delivery recovery requires the explicit bound API and supervisor authority.
pub fn create_verification_dispatch(
    cas_dir: &Path,
    task_id: &str,
    requester_agent_id: &str,
    owner_agent_id: &str,
    deadline_at: DateTime<Utc>,
) -> Result<VerificationDispatch> {
    create_verification_dispatch_bound(
        cas_dir,
        task_id,
        requester_agent_id,
        owner_agent_id,
        &VerificationProofBoundary::task(),
        deadline_at,
        false,
    )
}

/// Bind an active dispatch to the exact verifier child and capability.
pub fn claim_verification_dispatch_bound(
    cas_dir: &Path,
    dispatch_id: &str,
    owner_agent_id: &str,
    verifier_agent_id: &str,
    capability_id: &str,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let now = Utc::now();
    let changed = tx.execute(
        "UPDATE verification_dispatches
         SET verifier_agent_id = ?3, capability_id = ?4, state = 'claimed'
         WHERE id = ?1 AND owner_agent_id = ?2 AND state = 'pending'
               AND deadline_at > ?5",
        params![
            dispatch_id,
            owner_agent_id,
            verifier_agent_id,
            capability_id,
            now.to_rfc3339()
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verification dispatch cannot be claimed by this owner/verifier".to_string(),
        ));
    }
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    record_verifier_running(&tx, &dispatch, verifier_agent_id, now)?;
    tx.commit()?;
    Ok(dispatch)
}

/// Backward-compatible task-only claim that still resolves to one exact
/// current dispatch before performing the compare-and-update.
pub fn claim_verification_dispatch(
    cas_dir: &Path,
    task_id: &str,
    owner_agent_id: &str,
    verifier_agent_id: &str,
    capability_id: &str,
) -> Result<VerificationDispatch> {
    let dispatch = get_latest_verification_dispatch(cas_dir, task_id)?
        .ok_or_else(|| StoreError::NotFound("verification dispatch".to_string()))?;
    claim_verification_dispatch_bound(
        cas_dir,
        &dispatch.id,
        owner_agent_id,
        verifier_agent_id,
        capability_id,
    )
}

/// Resolve an active dispatch inside the verdict transaction.
///
/// Capability-bound verifiers must match both child and capability. A
/// capability-free verdict is accepted only when the server has already
/// derived registered-supervisor authority for the caller.
pub fn resolve_verification_dispatch_with_conn(
    conn: &Connection,
    dispatch_id: &str,
    verifier_agent_id: &str,
    capability_id: Option<&str>,
    supervisor_direct: bool,
) -> Result<Option<VerificationDispatch>> {
    finish_verification_dispatch_with_conn(conn, dispatch_id, verifier_agent_id, capability_id, supervisor_direct, true)
}

/// An infrastructure failure consumes the failed child's authority, not the review.
pub fn retry_verification_dispatch_after_error_with_conn(
    conn: &Connection, dispatch_id: &str, verifier_agent_id: &str,
    capability_id: Option<&str>, supervisor_direct: bool,
) -> Result<Option<VerificationDispatch>> {
    if latest_dispatch_status(conn, dispatch_id)? != Some(VerificationStatus::Error) {
        return Err(StoreError::Parse("only an infrastructure ERROR can release review authority".into()));
    }
    finish_verification_dispatch_with_conn(conn, dispatch_id, verifier_agent_id, capability_id, supervisor_direct, false)
}

fn finish_verification_dispatch_with_conn(
    conn: &Connection, dispatch_id: &str, verifier_agent_id: &str,
    capability_id: Option<&str>, supervisor_direct: bool, terminal: bool,
) -> Result<Option<VerificationDispatch>> {
    let dispatch = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    let now = Utc::now();
    // A server handoff consumed by the same atomic verdict transaction has
    // already passed expiry or the current-premerge exception. Keep raw bearer
    // capability expiry strict, and never cross into a newer proof cycle.
    let consumed_current_server = if let Some(id) =
        capability_id.filter(|id| id.starts_with(SERVER_HANDOFF_ID_PREFIX))
    {
        let consumed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM verification_handoffs h JOIN verification_capabilities c ON c.id=h.capability_id
             WHERE c.id=?1 AND c.dispatch_id=?2 AND c.verifier_agent_id=?3 AND c.consumed_at IS NOT NULL
               AND h.state='consumed' AND h.verifier_agent_id=?3 AND h.consumed_at IS NOT NULL)",
            params![id, dispatch_id, verifier_agent_id], |row| row.get(0),
        )?;
        consumed
            && get_latest_verification_dispatch_with_conn(conn, &dispatch.task_id)?
                .is_some_and(|current| current.id == dispatch.id)
    } else {
        false
    };
    let authorized = match capability_id {
        Some(capability_id) => {
            dispatch.state == VerificationDispatchState::Claimed
                && (dispatch.deadline_at > now || consumed_current_server)
                && dispatch.verifier_agent_id.as_deref() == Some(verifier_agent_id)
                && dispatch.capability_id.as_deref() == Some(capability_id)
        }
        None => {
            supervisor_direct
                && matches!(
                    dispatch.state,
                    VerificationDispatchState::Pending
                        | VerificationDispatchState::Claimed
                        | VerificationDispatchState::TimedOut
                )
        }
    };
    if !authorized {
        return Err(StoreError::Parse(
            "verification dispatch is owned by another verifier".to_string(),
        ));
    }
    if !terminal { retire_dispatch_claim(conn, &dispatch)?; }
    let changed = conn.execute(
        "UPDATE verification_dispatches
         SET state = ?2, resolved_at = ?3,
             verifier_agent_id = CASE WHEN ?4 THEN verifier_agent_id ELSE NULL END,
             capability_id = CASE WHEN ?4 THEN capability_id ELSE NULL END
         WHERE id = ?1 AND state IN ('pending', 'claimed', 'timed_out')",
        params![dispatch.id, if terminal { "resolved" } else { "pending" },
            terminal.then(|| now.to_rfc3339()), terminal],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verification dispatch resolution raced".to_string(),
        ));
    }
    if matches!(dispatch.receipt(), Ok(cas_types::VerificationReceipt::DeliveryCycle(_)))
        && get_latest_verification_dispatch_with_conn(conn, &dispatch.task_id)?.is_some_and(|current| current.id == dispatch.id)
    {
        let reason = if terminal {
            match latest_dispatch_status(conn, dispatch_id)? {
                Some(VerificationStatus::Approved | VerificationStatus::Skipped) => {
                    Some(DeliveryReason::AwaitingMergeOwner)
                }
                Some(VerificationStatus::Rejected) => Some(DeliveryReason::VerifierRejected),
                _ => None,
            }
        } else {
            Some(DeliveryReason::VerifierQueued)
        };
        if let Some(reason) = reason {
            record_delivery_reason_with_conn(
                conn, &dispatch.task_id, &reason, Some(dispatch_id), verifier_agent_id, now,
            )?;
        }
    }
    get_verification_dispatch_with_conn(conn, dispatch_id).map(Some)
}

fn latest_dispatch_status(conn: &Connection, id: &str) -> Result<Option<VerificationStatus>> {
    let row: Option<(String, Option<String>)> = conn.query_row(
        "SELECT status,status_detail FROM verifications WHERE dispatch_id=?1 ORDER BY created_at DESC,id DESC LIMIT 1",
        [id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    Ok(row.map(|(status, detail)| VerificationStatus::from_storage(&status, detail.as_deref())))
}

fn retire_dispatch_claim(conn: &Connection, dispatch: &VerificationDispatch) -> Result<()> {
    if let Some(capability) = &dispatch.capability_id {
        let now = Utc::now().to_rfc3339();
        conn.execute("UPDATE verification_capabilities SET consumed_at=COALESCE(consumed_at,?2) WHERE id=?1", params![capability,now])?;
        conn.execute("UPDATE verification_handoffs SET state='consumed',consumed_at=COALESCE(consumed_at,?2) WHERE capability_id=?1 AND state IN ('pending','bound')", params![capability,now])?;
    }
    Ok(())
}

/// Repair the old writer's resolved ERROR only at an authorized write boundary.
/// A real terminal verdict or a newer dispatch can never be reopened here.
pub fn recover_errored_verification_dispatch_with_conn(conn: &Connection, id: &str) -> Result<()> {
    let dispatch = get_verification_dispatch_with_conn(conn, id)?;
    if dispatch.state == VerificationDispatchState::Resolved
        && latest_dispatch_status(conn, id)? == Some(VerificationStatus::Error)
        && get_latest_verification_dispatch_with_conn(conn, &dispatch.task_id)?.is_some_and(|d| d.id == id)
    {
        retire_dispatch_claim(conn, &dispatch)?;
        conn.execute("UPDATE verification_dispatches SET state='pending',resolved_at=NULL,verifier_agent_id=NULL,capability_id=NULL WHERE id=?1 AND state='resolved'", [id])?;
    }
    Ok(())
}

/// Current dispatches awaiting expiry recovery (pending, claimed or timed out)
/// whose deadline passed in `since..=now`, oldest deadline first, at most
/// `limit`. A close-persisted timeout still needs the same idempotent expiry
/// relay. Read-only: timing out stays with the close and verification paths.
pub fn expired_verification_dispatches(
    cas_dir: &Path,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    limit: usize,
) -> Result<Vec<VerificationDispatch>> {
    if limit == 0 { return Ok(Vec::new()); }
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let ids = {
        let mut statement = conn.prepare(
            "SELECT d.id FROM verification_dispatches d
             WHERE d.state IN ('pending', 'claimed', 'timed_out')
                   AND d.deadline_at > ?1 AND d.deadline_at <= ?2
             ORDER BY d.deadline_at ASC, d.id ASC",
        )?;
        statement
            .query_map(
                params![since.to_rfc3339(), now.to_rfc3339()],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut expired = Vec::new();
    for id in ids {
        let dispatch = get_verification_dispatch_with_conn(&conn, &id)?;
        if get_latest_verification_dispatch_with_conn(&conn, &dispatch.task_id)?.is_some_and(|latest| latest.id == id) {
            expired.push(dispatch);
            if expired.len() == limit { break; }
        }
    }
    Ok(expired)
}

/// cas-5f88: the latest unexpired Pending dispatch per task that no verifier
/// was ever launched for (no capability row), requested at or before
/// `requested_before`. The factory daemon launches these, so a launch whose
/// requesting process exited is still started.
pub fn unlaunched_pending_verification_dispatches(
    cas_dir: &Path,
    requested_before: DateTime<Utc>,
    now: DateTime<Utc>,
    limit: usize,
) -> Result<Vec<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let ids = {
        let mut statement = conn.prepare(
            "SELECT d.id FROM verification_dispatches d
             WHERE d.state = 'pending' AND d.deadline_at > ?2 AND d.requested_at <= ?1
                   AND NOT EXISTS (SELECT 1 FROM verification_capabilities c WHERE c.dispatch_id = d.id)
                   AND d.id = (SELECT latest.id FROM verification_dispatches latest
                               WHERE latest.task_id = d.task_id
                               ORDER BY latest.requested_at DESC, latest.id DESC LIMIT 1)
             ORDER BY d.requested_at ASC, d.id ASC
             LIMIT ?3",
        )?;
        statement
            .query_map(
                params![requested_before.to_rfc3339(), now.to_rfc3339(), limit as i64],
                |row| row.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    ids.iter()
        .map(|id| get_verification_dispatch_with_conn(&conn, id))
        .collect()
}

/// Adopt only the latest unresolved proof for an orphaned owner. An ERROR or
/// pending-marker verdict leaves it unresolved and it restarts; a verifier's
/// question, or a claim held by a daemon-owned verifier that has not shut
/// down, keeps its exact claim and only changes owner, so the successor can
/// still answer it or receive its verdict. The caller supplies positively dead
/// process snapshots; status/PID/fingerprint are compared again under the
/// write lock so a revived owner is never displaced.
/// Missing registry rows require matching machine/session retirement evidence.
// gate[W-40 watchdog]: Orphaned verification dispatch adoption
pub fn adopt_orphaned_verification_dispatches(
    cas_dir: &Path,
    supervisor_id: &str,
    dead_owners: &[Agent],
    deadline_at: DateTime<Utc>,
) -> Result<usize> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let has_tasks: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks')",
        [],
        |row| row.get(0),
    )?;
    if !has_tasks {
        tx.commit()?;
        return Ok(0);
    }
    let local_machine = Agent::get_or_generate_machine_id();
    let adopter: Option<(String, String)> = tx
        .query_row(
            "SELECT machine_id, factory_session FROM agents
         WHERE id = ?1 AND role = 'supervisor' AND status IN ('active', 'idle')
           AND machine_id = ?2 AND factory_session IS NOT NULL AND trim(factory_session) != ''",
            params![supervisor_id, local_machine],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((machine, session)) = adopter else {
        tx.commit()?;
        return Ok(0);
    };
    let ids = {
        let mut stmt = tx.prepare(
            "SELECT d.id FROM verification_dispatches d JOIN tasks t ON t.id = d.task_id
             WHERE d.state IN ('pending', 'claimed', 'timed_out')
               AND t.status IN ('in_progress', 'awaiting_merge', 'blocked')
               AND d.owner_agent_id != ?1",
        )?;
        stmt.query_map([supervisor_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let now = Utc::now().to_rfc3339();
    let mut adopted = 0;
    for id in ids {
        let dispatch = get_verification_dispatch_with_conn(&tx, &id)?;
        if get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?.is_none_or(|latest| latest.id != id) { continue; }
        let verdict = latest_dispatch_status(&tx, &id)?;
        if verdict.is_some_and(|status| !matches!(status, VerificationStatus::Error | VerificationStatus::Pending | VerificationStatus::SupervisorCall)) { continue; }
        let prior: Option<(String, String, Option<u32>, Option<i64>, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT role, status, pid, pid_starttime, machine_id, factory_session FROM agents WHERE id = ?1",
                [&dispatch.owner_agent_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        let may_adopt = match prior {
            Some((role, status, pid, fingerprint, prior_machine, prior_session)) => {
                role == "supervisor"
                    && prior_machine.as_deref() == Some(machine.as_str())
                    && prior_session.as_deref() == Some(session.as_str())
                    && dead_owners.iter().any(|agent| {
                        agent.id == dispatch.owner_agent_id
                            && agent.machine_id.as_deref() == Some(machine.as_str())
                            && agent.factory_session.as_deref() == Some(session.as_str())
                            && agent.status.to_string() == status
                            && agent.pid == pid
                            && agent.pid_starttime.map(|value| value as i64) == fingerprint
                    })
            }
            None => {
                let metadata: Option<String> = tx.query_row(
                    "SELECT metadata FROM events
                     WHERE event_type = 'agent_shutdown' AND entity_type = 'agent' AND entity_id = ?1
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    [&dispatch.owner_agent_id], |row| row.get::<_, Option<String>>(0),
                ).optional()?.flatten();
                metadata
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .is_some_and(|metadata| {
                        let retired = &metadata["retired_agent"];
                        retired["role"].as_str() == Some("supervisor")
                            && retired["machine_id"].as_str() == Some(machine.as_str())
                            && retired["factory_session"].as_str() == Some(session.as_str())
                    })
            }
        };
        if !may_adopt {
            continue;
        }
        // cas-f9d7: a daemon-owned verifier runs in the factory daemon and
        // survives a supervisor restart. Revoking its claim refused its verdict.
        // cas-8999: its parent is the claim's issuer, which an earlier restart
        // may already have replaced as owner.
        let daemon_verifier_running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1 AND machine_id = ?3
             AND parent_id = (SELECT issuer_agent_id FROM verification_capabilities WHERE id = ?2 AND verifier_agent_id = ?1)
             AND status != 'shutdown' AND json_extract(metadata, '$.automatic_premerge_dispatch') = ?4)",
            params![dispatch.verifier_agent_id, dispatch.capability_id, machine, id],
            |row| row.get(0),
        )?;
        if verdict == Some(VerificationStatus::SupervisorCall) || daemon_verifier_running {
            adopted += tx.execute(
                "UPDATE verification_dispatches SET owner_agent_id = ?2, owner_factory_session = ?3, owner_machine_id = ?4
                 WHERE id = ?1",
                params![id, supervisor_id, session, machine],
            )?;
            continue;
        }
        // Old children and bearer material remain auditable but cannot attest
        // after the new supervisor takes responsibility for this exact proof.
        tx.execute("UPDATE verification_capabilities SET consumed_at = COALESCE(consumed_at, ?2) WHERE dispatch_id = ?1", params![id, now])?;
        tx.execute("UPDATE verification_handoffs SET state = 'consumed', consumed_at = COALESCE(consumed_at, ?2)
                    WHERE capability_id IN (SELECT id FROM verification_capabilities WHERE dispatch_id = ?1) AND state IN ('pending', 'bound')", params![id, now])?;
        adopted += tx.execute(
            "UPDATE verification_dispatches SET owner_agent_id = ?2, state = 'pending', owner_factory_session = ?4,
             owner_machine_id = ?5, verifier_agent_id = NULL, capability_id = NULL, deadline_at = ?3, resolved_at = NULL WHERE id = ?1",
            params![id, supervisor_id, deadline_at.to_rfc3339(), session, machine],
        )?;
    }
    tx.commit()?;
    Ok(adopted)
}

/// Recover one missing owner's exact review through its recorded successor.
/// Unlike same-factory orphan recovery, this crosses factory restarts only
/// when the retired supervisor's latest session-end was claimed by this epoch.
/// The caller supplies a positively dead local verifier snapshot, if present;
/// its exact incarnation is compared again under the transaction lock.
pub fn adopt_retired_verification_dispatch(
    cas_dir: &Path,
    dispatch_id: &str,
    successor: &Agent,
    dead_verifier: Option<&Agent>,
    now: DateTime<Utc>,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let owner_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)",
        [&dispatch.owner_agent_id], |row| row.get(0),
    )?;
    if owner_exists {
        tx.commit()?;
        return Ok(dispatch);
    }
    let machine = Agent::get_or_generate_machine_id();
    let retirement: Option<String> = tx.query_row(
        "SELECT e.id FROM agent_session_ends e JOIN agents a ON a.id=e.claimed_by
         WHERE e.id=(SELECT id FROM agent_session_ends WHERE agent_id=?1 ORDER BY ended_at DESC,rowid DESC LIMIT 1)
           AND e.role='supervisor' AND e.machine_id=?2 AND a.machine_id=?2
           AND a.id=?3 AND a.registered_at=?4 AND e.claimed_epoch=a.registered_at
           AND a.role='supervisor' AND a.status IN ('active','idle')
           AND a.factory_session IS NOT NULL AND trim(a.factory_session)!=''
           AND a.pid IS ?5 AND a.pid_starttime IS ?6 AND a.factory_session=?7",
        params![dispatch.owner_agent_id, machine, successor.id,
            successor.registered_at.to_rfc3339(), successor.pid, successor.pid_starttime.map(|v| v as i64), successor.factory_session],
        |row| row.get(0),
    ).optional()?;
    let Some(retirement) = retirement else {
        return Err(StoreError::Parse("verification_owner_handoff_scope".into()));
    };
    let active_task: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND status IN ('in_progress','awaiting_merge','blocked'))",
        [&dispatch.task_id], |row| row.get(0),
    )?;
    if !active_task
        || !matches!(dispatch.state, VerificationDispatchState::Pending | VerificationDispatchState::Claimed | VerificationDispatchState::TimedOut)
        || get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?.as_ref().map(|d| d.id.as_str()) != Some(dispatch_id)
        || latest_dispatch_status(&tx, dispatch_id)?.is_some_and(|s| !matches!(s, VerificationStatus::Error | VerificationStatus::Pending))
    {
        return Err(StoreError::Parse("verification_owner_handoff_not_current".into()));
    }
    if dispatch.state == VerificationDispatchState::Claimed || dispatch.verifier_agent_id.is_some() {
        if dispatch.deadline_at > now {
            return Err(StoreError::Parse("verification_owner_handoff_claim_active".into()));
        }
        if let Some(verifier) = dispatch.verifier_agent_id.as_deref() {
            let row: Option<(String, String, Option<u32>, Option<i64>, Option<String>)> = tx.query_row(
                "SELECT status,registered_at,pid,pid_starttime,machine_id FROM agents WHERE id=?1",
                [verifier], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
            ).optional()?;
            if let Some((status, epoch, pid, fingerprint, host)) = row
                && !dead_verifier.is_some_and(|dead| dead.id == verifier
                    && host.as_deref() == Some(machine.as_str())
                    && dead.machine_id == host && dead.status.to_string() == status
                    && dead.registered_at.to_rfc3339() == epoch
                    && dead.pid == pid && dead.pid_starttime.map(|v| v as i64) == fingerprint)
            {
                return Err(StoreError::Parse("verification_owner_handoff_verifier_live_or_unknown".into()));
            }
        }
    }
    // Revoke every old bearer in the same transaction as the owner/claim change.
    tx.execute("UPDATE verification_capabilities SET consumed_at=COALESCE(consumed_at,?2) WHERE dispatch_id=?1", params![dispatch_id,now.to_rfc3339()])?;
    tx.execute("UPDATE verification_handoffs SET state='consumed',consumed_at=COALESCE(consumed_at,?2) WHERE capability_id IN (SELECT id FROM verification_capabilities WHERE dispatch_id=?1) AND state IN ('pending','bound')", params![dispatch_id,now.to_rfc3339()])?;
    tx.execute(
        "UPDATE verification_dispatches SET owner_agent_id=?2,state='pending',verifier_agent_id=NULL,capability_id=NULL,resolved_at=NULL,deadline_at=?3,
         owner_factory_session=?4,owner_machine_id=?5 WHERE id=?1",
        params![dispatch_id, successor.id, dispatch.deadline_at.max(now + Duration::minutes(10)).to_rfc3339(),
            successor.factory_session, machine],
    )?;
    record_event_with_conn(&tx, &Event::new(
        EventType::VerificationStarted, EventEntityType::Task, &dispatch.task_id,
        "Verification dispatch adopted through a claimed supervisor retirement",
    ).with_metadata(serde_json::json!({
        "code":"verification_owner_adopted", "dispatch_id":dispatch_id,
        "previous_owner":dispatch.owner_agent_id, "owner":successor.id,
        "previous_verifier":dispatch.verifier_agent_id, "previous_state":dispatch.state,
        "retirement_id":retirement,
    })))?;
    let adopted = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    tx.commit()?;
    Ok(adopted)
}

/// Mark one exact due dispatch timed out. Other tasks are never touched.
pub fn timeout_verification_dispatch(
    cas_dir: &Path,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let Some(dispatch) = get_latest_verification_dispatch_with_conn(&tx, task_id)?
        .filter(|dispatch| matches!(dispatch.state, VerificationDispatchState::Pending | VerificationDispatchState::Claimed)
            && dispatch.deadline_at <= now)
    else {
        tx.commit()?;
        return Ok(None);
    };
    let dispatch_id = dispatch.id;
    let changed = tx.execute(
        "UPDATE verification_dispatches
         SET state = 'timed_out', resolved_at = ?2
         WHERE id = ?1 AND task_id = ?3 AND state IN ('pending', 'claimed')
               AND deadline_at <= ?2",
        params![dispatch_id, now.to_rfc3339(), task_id],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verification dispatch timeout selection raced".to_string(),
        ));
    }
    let timed_out = get_verification_dispatch_with_conn(&tx, &dispatch_id)?;
    tx.commit()?;
    Ok(Some(timed_out))
}

/// cas-d4b7: move one active dispatch's deadline to `extend_to` while its
/// verifier is still progressing. The deadline never passes
/// `requested_at + hard_cap`, never shortens, and a resolved, timed-out or
/// invalidated dispatch is never revived. Returns the extended dispatch.
pub fn extend_verification_dispatch_deadline(
    cas_dir: &Path,
    dispatch_id: &str,
    now: DateTime<Utc>,
    extend_to: DateTime<Utc>,
    hard_cap: Duration,
) -> Result<Option<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let deadline = extend_to.min(dispatch.requested_at + hard_cap);
    if !matches!(
        dispatch.state,
        VerificationDispatchState::Pending | VerificationDispatchState::Claimed
    ) || deadline <= now
        || deadline <= dispatch.deadline_at
    {
        tx.commit()?;
        return Ok(None);
    }
    let changed = tx.execute(
        "UPDATE verification_dispatches SET deadline_at = ?2
         WHERE id = ?1 AND state IN ('pending', 'claimed') AND deadline_at = ?3",
        params![
            dispatch.id,
            deadline.to_rfc3339(),
            dispatch.deadline_at.to_rfc3339()
        ],
    )?;
    let extended = (changed == 1)
        .then(|| get_verification_dispatch_with_conn(&tx, dispatch_id))
        .transpose()?;
    tx.commit()?;
    Ok(extended)
}

/// Release only the exact failed child's current claim for a supported retry.
/// Revocation, claim reset and failure audit share the verdict transaction lock:
/// a late verdict, replacement claim or settled task can never be overwritten.
pub fn release_failed_verifier_dispatch(
    cas_dir: &Path,
    dispatch_id: &str,
    verifier_agent_id: &str,
    reason: &str,
) -> Result<bool> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let latest = get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?;
    let task_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id = ?1 AND status NOT IN ('closed', 'cancelled'))",
        params![dispatch.task_id], |row| row.get(0),
    )?;
    let has_verdict = latest_dispatch_status(&tx, dispatch_id)?
        .is_some_and(|status| !matches!(status, VerificationStatus::Error | VerificationStatus::Pending));
    if dispatch.state != VerificationDispatchState::Claimed
        || dispatch.verifier_agent_id.as_deref() != Some(verifier_agent_id)
        || dispatch.deadline_at <= Utc::now()
        || latest.as_ref().map(|d| d.id.as_str()) != Some(dispatch_id)
        || !task_active
        || has_verdict
    {
        tx.commit()?;
        return Ok(false);
    }
    retire_dispatch_claim(&tx, &dispatch)?;
    tx.execute(
        "UPDATE verification_dispatches SET state = 'pending', verifier_agent_id = NULL, capability_id = NULL
         WHERE id = ?1 AND state = 'claimed' AND verifier_agent_id = ?2",
        params![dispatch_id, verifier_agent_id],
    )?;
    let event = Event::new(
        EventType::VerificationStarted,
        EventEntityType::Task,
        &dispatch.task_id,
        "Automatic verifier failed; the exact dispatch is ready for retry",
    )
    .with_metadata(serde_json::json!({
        "code": "automatic_verifier_retry_ready", "dispatch_id": dispatch_id,
        "verifier_agent_id": verifier_agent_id, "reason": reason,
        "state": "pending", "recovery_action": "worktree_merge",
    }));
    record_event_with_conn(&tx, &event)?;
    tx.commit()?;
    Ok(true)
}

pub const AUTOMATIC_PREMERGE_OWNER_KEY: &str = "automatic_premerge_dispatch";

/// Release one expired Claimed or TimedOut dispatch back to Pending so a
/// replacement verifier can claim it. `dead_child` is the positively dead
/// local verifier snapshot. `None` is a dispatch that never bound a verifier
/// (an expired Pending hold that a close retry persisted as TimedOut): there
/// is no verifier whose ownership could be taken. A recorded verifier that
/// the caller could not read is not `None`; it keeps its claim.
pub fn recover_expired_dead_verifier_dispatch(
    cas_dir: &Path,
    dispatch_id: &str,
    owner: &Agent,
    dead_child: Option<&Agent>,
    now: DateTime<Utc>,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let machine = Agent::get_or_generate_machine_id();
    let owner_matches: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND role='supervisor'
         AND status IN ('active','idle') AND machine_id=?2 AND registered_at=?3
         AND pid IS ?4 AND pid_starttime IS ?5 AND factory_session IS ?6
         AND json_extract(metadata,'$.pid_starttime') IS ?7)",
        params![owner.id, machine, owner.registered_at.to_rfc3339(), owner.pid,
            owner.pid_starttime.map(|v| v as i64), owner.factory_session, owner.metadata.get("pid_starttime")],
        |row| row.get(0),
    )?;
    // cas-f9d7: a restart moves only the owner of a running verifier's claim,
    // so its child's parent may be the owner that bound this dispatch.
    let child_matches: bool = match dead_child {
        Some(dead_child) => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND name='task-verifier'
             AND agent_type='sub_agent' AND role='standard'
             AND (parent_id=?2 OR parent_id IN (SELECT issuer_agent_id FROM verification_capabilities
                  WHERE dispatch_id=?12 AND verifier_agent_id=?1))
             AND machine_id IS ?3 AND registered_at=?4 AND status=?5 AND pid IS ?6
             AND pid_starttime IS ?7 AND factory_session IS ?8
             AND json_extract(metadata,'$.pid_starttime') IS ?9
             AND json_extract(metadata,'$.automatic_premerge_dispatch') IS ?10
             AND last_heartbeat=?11)",
            params![dead_child.id, owner.id, dead_child.machine_id, dead_child.registered_at.to_rfc3339(),
                dead_child.status.to_string(), dead_child.pid, dead_child.pid_starttime.map(|v| v as i64),
                dead_child.factory_session, dead_child.metadata.get("pid_starttime"),
                dead_child.metadata.get(AUTOMATIC_PREMERGE_OWNER_KEY), dead_child.last_heartbeat.to_rfc3339(),
                dispatch_id],
            |row| row.get(0),
        )?,
        None => true,
    };
    let task_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND status IN ('in_progress','awaiting_merge','blocked'))",
        [&dispatch.task_id], |row| row.get(0),
    )?;
    // GH #2405: the child's own unanswered question is not a verdict. It
    // exited after asking, so its expired claim is as dead as an errored one.
    let unanswered_question: bool = match dead_child {
        Some(dead_child) => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM (SELECT status,status_detail,agent_id,provenance FROM verifications
             WHERE dispatch_id=?1 ORDER BY created_at DESC,id DESC LIMIT 1)
             WHERE status='error' AND status_detail='supervisor_call' AND agent_id=?2 AND provenance='task_verifier')",
            params![dispatch_id, dead_child.id], |row| row.get(0),
        )?,
        None => false,
    };
    let verifier_matches = match dead_child {
        Some(dead_child) => {
            (dead_child.machine_id.as_deref() == Some(machine.as_str())
                || (dead_child.machine_id.is_none()
                    && dead_child.metadata.get(AUTOMATIC_PREMERGE_OWNER_KEY).map(String::as_str) == Some(dispatch_id)))
                && dispatch.verifier_agent_id.as_deref() == Some(dead_child.id.as_str())
        }
        None => dispatch.verifier_agent_id.is_none(),
    };
    if !owner_matches || !child_matches || !task_active
        || owner.machine_id.as_deref() != Some(machine.as_str())
        || !verifier_matches
        || dispatch.owner_agent_id != owner.id
        || !matches!(dispatch.state, VerificationDispatchState::Claimed | VerificationDispatchState::TimedOut)
        || dispatch.deadline_at > now
        || get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?.as_ref().map(|d| d.id.as_str()) != Some(dispatch_id)
        || (!unanswered_question
            && latest_dispatch_status(&tx, dispatch_id)?.is_some_and(|s| !matches!(s, VerificationStatus::Error | VerificationStatus::Pending)))
    {
        tx.commit()?;
        return Ok(dispatch);
    }
    retire_dispatch_claim(&tx, &dispatch)?;
    tx.execute(
        "UPDATE verification_dispatches SET state='pending',verifier_agent_id=NULL,
         capability_id=NULL,resolved_at=NULL,deadline_at=?2 WHERE id=?1",
        params![dispatch_id, (now + Duration::minutes(10)).to_rfc3339()],
    )?;
    record_event_with_conn(&tx, &Event::new(
        EventType::VerificationStarted, EventEntityType::Task, &dispatch.task_id,
        "Expired verifier claim released: its local verifier is dead or no longer progressing",
    ).with_metadata(serde_json::json!({
        "code":"expired_verifier_claim_recovered", "dispatch_id":dispatch_id,
        "owner":owner.id, "previous_verifier":dispatch.verifier_agent_id,
        "previous_capability":dispatch.capability_id, "previous_state":dispatch.state,
        "previous_deadline":dispatch.deadline_at,
    })))?;
    let recovered = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    tx.commit()?;
    Ok(recovered)
}

/// Invalidate a reusable resolved proof cycle when task rework begins.
pub fn invalidate_verification_dispatch_for_new_cycle(
    cas_dir: &Path,
    task_id: &str,
) -> Result<Option<VerificationDispatch>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let Some(dispatch) = get_latest_verification_dispatch_with_conn(&tx, task_id)? else {
        tx.commit()?;
        return Ok(None);
    };
    let dispatch = invalidate_verification_dispatch_for_new_cycle_with_conn(&tx, &dispatch.id)?;
    tx.commit()?;
    Ok(Some(dispatch))
}

/// Invalidate one exact legacy repository proof after its reviewed worktree drifts.
///
/// This transition is deliberately task-scoped: it consumes only authority
/// attached to the named dispatch and clears only that task's pending flag.
pub fn invalidate_verification_dispatch_for_repository_drift(
    cas_dir: &Path,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let latest = get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?
        .ok_or_else(|| StoreError::NotFound("latest verification dispatch".to_string()))?;
    if latest.id != dispatch.id
        || matches!(dispatch.receipt().map_err(StoreError::Parse)?, cas_types::VerificationReceipt::TransactionReceipt { .. })
        || dispatch.repository.is_none()
    {
        return Err(StoreError::Parse(
            format!(
                "repository proof invalidation requires the latest task-only repository dispatch (named {} bound head {}; latest {} bound head {})",
                dispatch.id,
                dispatch
                    .repository
                    .as_ref()
                    .map(|proof| proof.head_commit.as_str())
                    .unwrap_or("unbound"),
                latest.id,
                latest
                    .repository
                    .as_ref()
                    .map(|proof| proof.head_commit.as_str())
                    .unwrap_or("unbound")
            ),
        ));
    }
    let invalidated = invalidate_drifted_dispatch(&tx, &dispatch)?;
    tx.commit()?;
    Ok(invalidated)
}

pub fn invalidate_verification_dispatch_for_proof_drift(
    cas_dir: &Path,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let dispatch = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    let latest = get_latest_verification_dispatch_with_conn(&tx, &dispatch.task_id)?
        .ok_or_else(|| StoreError::NotFound("latest verification dispatch".to_string()))?;
    let recorded: bool = tx.query_row(
        "SELECT reviewed_proof IS NOT NULL FROM verification_dispatches WHERE id = ?1",
        params![dispatch_id], |row| row.get(0),
    )?;
    let active = matches!(dispatch.state, VerificationDispatchState::Pending | VerificationDispatchState::Claimed);
    if latest.id != dispatch.id || !(recorded || active) {
        return Err(StoreError::Parse(format!(
            "proof drift invalidation requires the latest dispatch, active or with a recorded proof (named {}; latest {})",
            dispatch.id, latest.id
        )));
    }
    let invalidated = invalidate_drifted_dispatch(&tx, &dispatch)?;
    tx.commit()?;
    Ok(invalidated)
}

pub(crate) fn invalidate_drifted_dispatch(conn: &Connection, dispatch: &VerificationDispatch) -> Result<VerificationDispatch> {
    if dispatch.state == VerificationDispatchState::Invalidated {
        return Ok(dispatch.clone());
    }
    if !matches!(
        dispatch.state,
        VerificationDispatchState::Pending
            | VerificationDispatchState::Claimed
            | VerificationDispatchState::Resolved
            | VerificationDispatchState::TimedOut
    ) {
        return Err(StoreError::Parse(
            "drifted proof dispatch cannot be invalidated from its current state".to_string(),
        ));
    }
    retire_dispatch_claim(conn, dispatch)?;
    let now = Utc::now().to_rfc3339();
    let changed = conn.execute(
        "UPDATE verification_dispatches
         SET state = 'invalidated', resolved_at = ?2
         WHERE id = ?1 AND state IN ('pending', 'claimed', 'resolved', 'timed_out')",
        params![dispatch.id, now],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse("drifted proof invalidation raced".to_string()));
    }
    conn.execute(
        "UPDATE tasks SET pending_verification = 0, updated_at = ?2 WHERE id = ?1",
        params![dispatch.task_id, now],
    )?;
    get_verification_dispatch_with_conn(conn, &dispatch.id)
}

/// Reopen a closed task and invalidate its reusable proof as one durable mutation.
///
/// The full task row, optional parent dependency replacement and task event/recording
/// share the same immediate transaction.
/// Any injected or real failure therefore leaves the prior closed proof cycle intact.
pub fn reopen_closed_task_atomic(
    cas_dir: &Path,
    task: &Task,
    expected_updated_at: DateTime<Utc>,
    parent_dependency: ParentDependencyUpdate,
) -> Result<Option<VerificationDispatch>> {
    reopen_terminal_task_atomic(
        cas_dir,
        task,
        TaskStatus::Closed,
        expected_updated_at,
        parent_dependency,
    )
}

/// Reopen a closed or cancelled task as one optimistic durable mutation.
///
/// `expected_status` keeps the compare-and-swap explicit: callers cannot use
/// this as a generic status rewrite, and a concurrent terminal-state mutation
/// leaves the original row untouched.
pub fn reopen_terminal_task_atomic(
    cas_dir: &Path,
    task: &Task,
    expected_status: TaskStatus,
    expected_updated_at: DateTime<Utc>,
    parent_dependency: ParentDependencyUpdate,
) -> Result<Option<VerificationDispatch>> {
    if !matches!(expected_status, TaskStatus::Closed | TaskStatus::Cancelled) {
        return Err(StoreError::Parse(
            "atomic terminal-task reopen requires closed or cancelled expected status".to_string(),
        ));
    }
    if task.status != TaskStatus::Open || task.closed_at.is_some() {
        return Err(StoreError::Parse(
            "atomic terminal-task reopen requires the complete proposed Open task".to_string(),
        ));
    }

    SqliteEventStore::open(cas_dir)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;

    let dispatch = match get_latest_verification_dispatch_with_conn(&tx, &task.id)? {
        Some(dispatch)
            if matches!(
                dispatch.state,
                VerificationDispatchState::Resolved | VerificationDispatchState::TimedOut
            ) =>
        {
            Some(invalidate_verification_dispatch_for_new_cycle_with_conn(
                &tx,
                &dispatch.id,
            )?)
        }
        _ => None,
    };

    SqliteTaskStore::reopen_exact_with_conn(&tx, task, expected_status, expected_updated_at)?;

    if let ParentDependencyUpdate::Replace(replacement) = parent_dependency {
        if let Some(dep) = replacement.as_ref() {
            if dep.from_id != task.id || dep.dep_type != DependencyType::ParentChild {
                return Err(StoreError::Parse(
                    "atomic reopen parent replacement must be a ParentChild dependency".to_string(),
                ));
            }
            let parent_type: Option<String> = tx
                .query_row(
                    "SELECT task_type FROM tasks WHERE id = ?1",
                    params![dep.to_id],
                    |row| row.get(0),
                )
                .optional()?;
            match parent_type.as_deref() {
                Some("epic") => {}
                Some(other) => {
                    return Err(StoreError::Parse(format!(
                        "Task {} is not an epic (type: {other})",
                        dep.to_id
                    )));
                }
                None => return Err(StoreError::TaskNotFound(dep.to_id.clone())),
            }
        }
        tx.execute(
            "DELETE FROM dependencies WHERE from_id = ?1 AND dep_type = ?2",
            params![task.id, DependencyType::ParentChild.to_string()],
        )?;
        if let Some(dep) = replacement {
            tx.execute(
                "INSERT INTO dependencies (from_id, to_id, dep_type, created_at, created_by)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    dep.from_id,
                    dep.to_id,
                    dep.dep_type.to_string(),
                    dep.created_at.to_rfc3339(),
                    dep.created_by,
                ],
            )?;
        }
    }

    let event = Event::new(
        EventType::TaskCreated,
        EventEntityType::Task,
        &task.id,
        format!("Task reopened: {}", task.title),
    );
    record_event_with_conn(&tx, &event)?;

    tx.commit()?;
    crate::task_store::retire_merge_ci_retry(cas_dir, &task.id);
    Ok(dispatch)
}

/// Atomically invalidate one exact reviewed scope and reopen its task.
///
/// The task compare-and-set is intentionally in the same `BEGIN IMMEDIATE`
/// transaction as the latest-dispatch check. A failed or superseded reopen
/// therefore cannot leave a still-nonterminal task with its close authority
/// silently removed.
pub fn invalidate_verification_dispatch_and_reopen_task_exact(
    cas_dir: &Path,
    dispatch_id: &str,
    task: &Task,
    expected_status: TaskStatus,
) -> Result<VerificationDispatch> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let selected = get_verification_dispatch_with_conn(&tx, dispatch_id)?;
    if selected.task_id != task.id
        || matches!(selected.receipt().map_err(StoreError::Parse)?, cas_types::VerificationReceipt::TransactionReceipt { .. })
        || selected.state != VerificationDispatchState::Resolved
    {
        return Err(StoreError::Parse(
            "fresh-scope recovery requires the exact Resolved task-only dispatch".to_string(),
        ));
    }
    let verdict: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT status, provenance, dispatch_id
             FROM verifications WHERE dispatch_id = ?1
             ORDER BY created_at DESC, id DESC LIMIT 1",
            params![dispatch_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (status, provenance, verdict_dispatch_id) = verdict.ok_or_else(|| {
        StoreError::Parse("fresh-scope recovery requires an exact durable verdict".to_string())
    })?;
    let status = VerificationStatus::from_str(&status)
        .map_err(|error| StoreError::Parse(format!("invalid verification status: {error}")))?;
    let provenance = VerificationProvenance::from_str(&provenance)
        .map_err(|error| StoreError::Parse(format!("invalid verification provenance: {error}")))?;
    if !matches!(
        status,
        VerificationStatus::Approved | VerificationStatus::Skipped
    ) || provenance == VerificationProvenance::Legacy
        || verdict_dispatch_id.as_deref() != Some(dispatch_id)
    {
        return Err(StoreError::Parse(
            "fresh-scope recovery requires an exact nonlegacy Approved/Skipped verdict".to_string(),
        ));
    }
    let dispatch = invalidate_verification_dispatch_for_new_cycle_with_conn(&tx, dispatch_id)?;
    if dispatch.task_id != task.id || dispatch.state != VerificationDispatchState::Invalidated {
        return Err(StoreError::Parse(
            "exact reviewed scope was not invalidated".to_string(),
        ));
    }
    let prior_notes: String = tx.query_row("SELECT notes FROM tasks WHERE id = ?1", params![task.id], |row| row.get(0))?;
    let safe_notes = crate::task_note_markers::neutralize_new_markers(&task.notes, Some(&prior_notes));
    let rows = tx.execute(
        "UPDATE tasks SET status = ?1, notes = ?2, updated_at = ?3
         WHERE id = ?4 AND status = ?5",
        params![
            TaskStatus::Open.to_string(),
            safe_notes.as_ref(),
            task.updated_at.to_rfc3339(),
            task.id,
            expected_status.to_string(),
        ],
    )?;
    if rows != 1 {
        return Err(StoreError::Parse(
            "exact proof-cycle reopen raced with a task status change".to_string(),
        ));
    }

    let event = Event::new(
        EventType::TaskCreated,
        EventEntityType::Task,
        &task.id,
        format!("Task reopened: {}", task.title),
    );
    let _ = record_event_with_conn(&tx, &event);
    tx.commit()?;
    crate::task_store::retire_merge_ci_retry(cas_dir, &task.id);
    Ok(dispatch)
}

/// Which proof boundary the declined delivery presented, if any.
///
/// GH #55 / #82: a parked AwaitingMerge task must have a working exit for a
/// negative review verdict regardless of how much exact proof exists, so the
/// boundary shape is reported rather than used as an admission gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestChangesBoundary {
    /// Latest Resolved dispatch bound to an unmerged awaiting_merge delivery.
    Exact,
    /// A delivery transaction exists, but its dispatch is missing, unbound, or
    /// not yet Resolved (GH #82 steps 4-5: the update lock claimed an active
    /// boundary while request_changes claimed none existed).
    UnboundDelivery,
    /// The declined delivery already merged into the target branch
    /// (GH #55: amendment-required after merge).
    Merged,
    /// The task parked awaiting_merge with no exact delivery record at all.
    Legacy,
}

/// What `request_changes_for_parked_delivery` actually declined.
#[derive(Debug, Clone)]
pub struct RequestChangesOutcome {
    pub boundary: RequestChangesBoundary,
    pub delivery_transaction_id: Option<String>,
    pub dispatch_id: Option<String>,
    /// Human-readable branch handling recorded on the decision note.
    pub branch_handling: String,
}

/// Result of a supervisor correction to delivery-proof scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofScopeCorrectionOutcome {
    pub delivery_transaction_id: Option<String>,
    pub dispatch_id: Option<String>,
    pub status: TaskStatus,
}

/// Reuse the latest original Approved verdict after the caller has persisted
/// and independently validated a clean-merge carry mapping. Neither the
/// verdict nor its immutable repository boundary is rewritten.
pub fn carry_forward_approved_verification(cas_dir: &Path, expected: &Task, dispatch_id: &str, verdict_id: &str) -> Result<()> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let clock: String = tx.query_row("SELECT updated_at FROM tasks WHERE id=?1", [&expected.id], |row| row.get(0))?;
    if DateTime::parse_from_rfc3339(&clock).map_err(|e| StoreError::Parse(e.to_string()))?.with_timezone(&Utc) != expected.updated_at {
        return Err(StoreError::Parse("approval carry raced a task change".into()));
    }
    let active = get_latest_verification_dispatch_with_conn(&tx, &expected.id)?
        .ok_or_else(|| StoreError::NotFound("carry dispatch".into()))?;
    let verdict: Option<(String,String)> = tx.query_row(
        "SELECT id,status FROM verifications WHERE task_id=?1 AND dispatch_id=?2 ORDER BY created_at DESC,id DESC LIMIT 1",
        params![expected.id,dispatch_id], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    let report_retired: bool = tx.query_row(
        "SELECT state='invalidated' AND reviewed_proof IS NOT NULL FROM verification_dispatches WHERE id=?1",
        [dispatch_id], |row| row.get(0),
    )?;
    if active.id != dispatch_id || report_retired
        || !matches!(active.state, VerificationDispatchState::Resolved | VerificationDispatchState::Invalidated)
        || !verdict.is_some_and(|(id,status)| id == verdict_id && status == "approved") {
        return Err(StoreError::Parse("carry does not name the latest approved verdict".into()));
    }
    tx.execute("UPDATE verification_dispatches SET state='resolved' WHERE id=?1 AND state='invalidated'", [dispatch_id])?;
    tx.commit()?;
    Ok(())
}

/// Atomically invalidate a parked task's stale proof after a supervisor fixes
/// its repository/branch scope. Unlike `request_changes`, this is an
/// administrative correction: it records no failed-review verdict and keeps
/// the same-repository parked source available for merge against the new target.
pub fn correct_parked_delivery_proof_scope(
    cas_dir: &Path,
    corrected_task: &Task,
    expected_updated_at: DateTime<Utc>,
    supervisor_agent_id: &str,
    reason: &str,
) -> Result<ProofScopeCorrectionOutcome> {
    correct_parked_delivery_proof_scope_with_parent_move(
        cas_dir, corrected_task, expected_updated_at, supervisor_agent_id, reason, None,
    )
}

/// [`correct_parked_delivery_proof_scope`] that also moves the task's
/// ParentChild edge from `parent_move.0` to `parent_move.1` in the same
/// transaction (cas-cc3a): a failure leaves the target and parent unchanged.
pub fn correct_parked_delivery_proof_scope_with_parent_move(
    cas_dir: &Path,
    corrected_task: &Task,
    expected_updated_at: DateTime<Utc>,
    supervisor_agent_id: &str,
    reason: &str,
    parent_move: Option<(&str, &str)>,
) -> Result<ProofScopeCorrectionOutcome> {
    correct_parked_delivery_proof_scope_inner(
        cas_dir,
        corrected_task,
        expected_updated_at,
        supervisor_agent_id,
        reason,
        false,
        false,
        parent_move,
    )
}

/// Atomically widen the proof-target declaration for a parked task whose
/// delivery has already merged. The merge transaction is an immutable fact,
/// so this administrative correction invalidates only the stale proof cycle
/// and reopens the task; it must not rewrite the merged delivery transaction.
pub fn correct_parked_delivery_proof_targets(
    cas_dir: &Path,
    corrected_task: &Task,
    expected_updated_at: DateTime<Utc>,
    supervisor_agent_id: &str,
    reason: &str,
) -> Result<ProofScopeCorrectionOutcome> {
    correct_parked_delivery_proof_scope_inner(
        cas_dir,
        corrected_task,
        expected_updated_at,
        supervisor_agent_id,
        reason,
        true,
        true,
        None,
    )
}

/// Correct methodology without rewriting an immutable merge fact. Unlike
/// proof-target/risk corrections this also supports an investigation's
/// task-only proof cycle, which has no delivery transaction.
pub fn correct_parked_delivery_execution_note(
    cas_dir: &Path,
    corrected_task: &Task,
    expected_updated_at: DateTime<Utc>,
    supervisor_agent_id: &str,
    reason: &str,
) -> Result<ProofScopeCorrectionOutcome> {
    correct_parked_delivery_proof_scope_inner(
        cas_dir, corrected_task, expected_updated_at, supervisor_agent_id, reason, true, false, None,
    )
}

// gate-audit[allow_merged_delivery]: selector Selects the distinct authorized merged-delivery correction transaction; record ownership/CAS checks remain enforced.
fn correct_parked_delivery_proof_scope_inner(
    cas_dir: &Path,
    corrected_task: &Task,
    expected_updated_at: DateTime<Utc>,
    supervisor_agent_id: &str,
    reason: &str,
    allow_merged_delivery: bool,
    require_merged_delivery: bool,
    parent_move: Option<(&str, &str)>,
) -> Result<ProofScopeCorrectionOutcome> {
    if reason.trim().is_empty() || supervisor_agent_id.trim().is_empty() {
        return Err(StoreError::Parse(
            "proof-scope correction requires an authenticated supervisor and non-empty reason"
                .to_string(),
        ));
    }
    SqliteTaskStore::open(cas_dir)?.init()?;
    SqliteEventStore::open(cas_dir)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    crate::shared_db::lock_connection(&store.conn)?
        .execute_batch(crate::delivery_store::DELIVERY_SCHEMA)?;
    let original = SqliteTaskStore::open(cas_dir)?.get(&corrected_task.id)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;
    let mut deliverables = corrected_task.deliverables.clone();
    let keeps_park = !allow_merged_delivery
        && original.status == TaskStatus::AwaitingMerge
        && original.same_parked_source(corrected_task)
        && original.deliverables.work_target.as_ref().zip(deliverables.work_target.as_ref())
            .is_some_and(|(old, new)| old.repo_selector == new.repo_selector);
    if keeps_park {
        deliverables.clear_target_proof();
        deliverables.record_prior_work_target(original.deliverables.work_target.as_ref());
    }

    let dispatch = get_latest_verification_dispatch_with_conn(&tx, &corrected_task.id)?
        .filter(|dispatch| dispatch.task_id == corrected_task.id);
    let delivery: Option<(String, WorkerDeliveryState)> = tx
        .query_row(
            "SELECT state, id FROM worker_delivery_transactions
             WHERE task_id = ?1 ORDER BY created_at DESC LIMIT 1",
            params![corrected_task.id],
            |row| {
                let state: String = row.get(0)?;
                let id: String = row.get(1)?;
                Ok((id, state))
            },
        )
        .optional()?
        .map(|(id, state)| {
            WorkerDeliveryState::from_str(&state)
                .map(|state| (id, state))
                .map_err(|error| {
                    StoreError::Parse(format!("invalid worker delivery state: {error}"))
                })
        })
        .transpose()?;

    let observed_work_target_merge = if require_merged_delivery
        && !delivery.as_ref().is_some_and(|(_, state)| {
            matches!(*state, WorkerDeliveryState::Merged | WorkerDeliveryState::CloseReady)
        })
    {
        let target_branch = corrected_task
            .deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str());
        match target_branch {
            Some(branch) => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM observed_delivery_merges
                 WHERE task_id = ?1 AND target_branch = ?2
                   AND (?3 IS NULL OR source_commit_sha = ?3))",
                params![corrected_task.id, branch, corrected_task.deliverables.factory_branch_anchor],
                |row| row.get::<_, bool>(0),
            )?,
            None => false,
        }
    } else {
        false
    };

    if require_merged_delivery
        && !delivery.as_ref().is_some_and(|(_, state)| {
            matches!(*state, WorkerDeliveryState::Merged | WorkerDeliveryState::CloseReady)
        })
        && !observed_work_target_merge
    {
        return Err(StoreError::Other(
            "proof correction requires a merged or close-ready delivery transaction or an authenticated merge observation on the task's WorkTarget".to_string(),
        ));
    }

    if !allow_merged_delivery
        && delivery.as_ref().is_some_and(|(_, state)| {
            matches!(*state, WorkerDeliveryState::Merged | WorkerDeliveryState::CloseReady)
        })
    {
        return Err(StoreError::Parse(
            "proof-scope correction cannot rewrite a merged delivery transaction; the merge is an immutable delivery fact"
                .to_string(),
        ));
    }

    // GH #2045: clearing methodology changes no reviewed code. Retain only
    // the resolved approval for this unchanged delivery/scope; close still
    // checks the live source and exact candidate landing independently.
    // cas-ed55: risk on a merged delivery is likewise close-gate evidence,
    // not reviewed code or review tier.
    let execution_note_only = allow_merged_delivery && !require_merged_delivery
        && original.execution_note.is_some() && corrected_task.execution_note.is_none()
        && original.risk == corrected_task.risk;
    let risk_only = require_merged_delivery && original.risk != corrected_task.risk
        && original.execution_note == corrected_task.execution_note;
    let preserves_delivery = (execution_note_only || risk_only)
        && original.assignee == corrected_task.assignee
        && original.external_ref == corrected_task.external_ref
        && original.proof_targets == corrected_task.proof_targets
        && original.deliverables.work_target == corrected_task.deliverables.work_target
        && original.deliverables.factory_branch_start == corrected_task.deliverables.factory_branch_start
        && original.deliverables.factory_branch_anchor == corrected_task.deliverables.factory_branch_anchor
        && original.deliverables.historical_factory_branch_anchors == corrected_task.deliverables.historical_factory_branch_anchors
        && original.deliverables.parked_branch == corrected_task.deliverables.parked_branch
        && original.deliverables.commit_hash == corrected_task.deliverables.commit_hash
        && original.deliverables.files_changed == corrected_task.deliverables.files_changed;
    let preserve_approval = if preserves_delivery
        && let Some(active) = dispatch.as_ref()
        && active.state == VerificationDispatchState::Resolved
        // Synthetic candidates carry source identity in their manifest, not
        // anchor_commits. Retain the binding; close validates that manifest
        // and its source/landing before consuming this existing approval.
        && active.repository.is_some()
    {
        tx.query_row(
            "SELECT status, verification_type FROM verifications WHERE dispatch_id = ?1
             ORDER BY created_at DESC, id DESC LIMIT 1",
            params![active.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()?.is_some_and(|(status, kind)| status == "approved" && kind == "task")
    } else { false };

    if let Some(active) = dispatch.as_ref().filter(|_| !preserve_approval) {
        let invalidated = match active.state {
            VerificationDispatchState::Resolved | VerificationDispatchState::TimedOut => {
                invalidate_verification_dispatch_for_new_cycle_with_conn(&tx, &active.id)?.state
                    == VerificationDispatchState::Invalidated
            }
            VerificationDispatchState::Pending | VerificationDispatchState::Claimed => {
                tx.execute(
                    "UPDATE verification_dispatches SET state = 'invalidated', resolved_at = ?2
                     WHERE id = ?1 AND state IN ('pending', 'claimed')",
                    params![active.id, Utc::now().to_rfc3339()],
                )? == 1
            }
            VerificationDispatchState::Invalidated => true,
        };
        if !invalidated {
            return Err(StoreError::Parse(
                "proof-scope correction could not invalidate the stale dispatch".to_string(),
            ));
        }
    }

    let now = corrected_task.updated_at;
    if let Some((transaction_id, state)) = delivery.as_ref() {
        if *state == WorkerDeliveryState::Delivered {
            return Err(StoreError::Parse(
                "proof-scope correction cannot rewrite a delivered transaction".to_string(),
            ));
        }
        if !preserve_approval && *state != WorkerDeliveryState::Stale
            && !(matches!(*state, WorkerDeliveryState::Merged | WorkerDeliveryState::CloseReady)
                && allow_merged_delivery)
        {
            let changed = tx.execute(
                "UPDATE worker_delivery_transactions
                 SET state = 'stale', supervisor_agent_id = ?2,
                     last_error_code = 'proof_scope_corrected', last_error_detail = ?3,
                     updated_at = ?4 WHERE id = ?1 AND task_id = ?5 AND state = ?6",
                params![
                    transaction_id,
                    supervisor_agent_id,
                    reason.trim(),
                    now.to_rfc3339(),
                    corrected_task.id,
                    state.to_string(),
                ],
            )?;
            if changed != 1 {
                return Err(StoreError::Parse(
                    "proof-scope correction delivery transition raced".to_string(),
                ));
            }
            let event_id = format!("wde-{:032x}", rand::random::<u128>());
            tx.execute(
                "INSERT INTO worker_delivery_events
                 (id, transaction_id, state, actor_agent_id, detail, created_at)
                 VALUES (?1, ?2, 'stale', ?3, ?4, ?5)",
                params![
                    event_id,
                    transaction_id,
                    supervisor_agent_id,
                    format!("proof scope corrected: {}", reason.trim()),
                    now.to_rfc3339(),
                ],
            )?;
            record_delivery_event_reason(&tx, &corrected_task.id, &event_id,
                WorkerDeliveryState::Stale, supervisor_agent_id, now)?;
        }
    }

    let prior_notes: String = tx.query_row("SELECT notes FROM tasks WHERE id = ?1", params![corrected_task.id], |row| row.get(0))?;
    let safe_notes = crate::task_note_markers::neutralize_new_markers(&corrected_task.notes, Some(&prior_notes));
    let cleared_artifact_scope = corrected_task.execution_note.as_deref() == Some("no-code")
        && corrected_task.external_ref.as_deref().is_some_and(|reference| !reference.trim().is_empty())
        && corrected_task.deliverables.work_target.is_none()
        && corrected_task.deliverables.work_target_cleared
        && corrected_task.deliverables.factory_branch_anchor.is_none()
        && corrected_task.deliverables.historical_factory_branch_anchors.is_empty()
        && corrected_task.deliverables.files_changed.is_empty()
        && corrected_task.deliverables.commit_hash.is_none()
        && corrected_task.deliverables.merge_commit.is_none()
        && corrected_task.deliverables.delivery_pr_merge_commit.is_none();
    let status = if keeps_park { TaskStatus::AwaitingMerge } else { TaskStatus::Open };
    let changed = tx.execute(
        "UPDATE tasks SET status = ?11, notes = ?2, deliverables = ?3,
         proof_targets = ?4, risk = ?5, pending_verification = 0, pending_worktree_merge = ?12, updated_at = ?6
         , execution_note = ?8, external_ref = ?9
         WHERE id = ?1 AND updated_at = ?7 AND (
           status IN ('awaiting_merge', 'in_progress', 'blocked') OR (
             status = 'open' AND ?10 AND execution_note = 'no-code'
             AND json_extract(deliverables, '$.work_target') IS NULL
             AND json_extract(deliverables, '$.work_target_cleared') = 1
             AND (json_extract(deliverables, '$.factory_branch_anchor') IS NOT NULL
               OR json_array_length(deliverables, '$.historical_factory_branch_anchors') > 0
               OR json_array_length(deliverables, '$.files_changed') > 0
               OR json_extract(deliverables, '$.commit_hash') IS NOT NULL
               OR json_extract(deliverables, '$.merge_commit') IS NOT NULL
               OR json_extract(deliverables, '$.delivery_pr_merge_commit') IS NOT NULL)))",
        params![
            corrected_task.id,
            safe_notes.as_ref(),
            serde_json::to_string(&deliverables).map_err(|error| {
                StoreError::Parse(format!(
                    "failed to serialize corrected deliverables: {error}"
                ))
            })?,
            cas_types::proof_targets_to_string(&corrected_task.proof_targets),
            if corrected_task.risk.is_empty() {
                None
            } else {
                Some(
                    corrected_task
                        .risk
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                )
            },
            now.to_rfc3339(),
            expected_updated_at.to_rfc3339(),
            corrected_task.execution_note,
            corrected_task.external_ref,
            cleared_artifact_scope,
            status.to_string(),
            keeps_park && original.pending_worktree_merge,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::Other(
            "proof-scope correction requires an unchanged active delivery or previously cleared artifact scope".to_string(),
        ));
    }
    if let Some((old_parent, new_parent)) = parent_move {
        // Only the ParentChild edge moves; any other link is left alone.
        let parent_child = cas_types::DependencyType::ParentChild.to_string();
        tx.execute(
            "DELETE FROM dependencies WHERE from_id = ?1 AND to_id = ?2 AND dep_type = ?3",
            params![corrected_task.id, old_parent, parent_child],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO dependencies (from_id, to_id, dep_type, created_at, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![corrected_task.id, new_parent, parent_child, now.to_rfc3339(), supervisor_agent_id],
        )?;
    }
    let event = Event::new(
        EventType::TaskNoteAdded,
        EventEntityType::Task,
        &corrected_task.id,
        corrected_task.notes.clone(),
    );
    record_event_with_conn(&tx, &event)?;
    tx.commit()?;
    Ok(ProofScopeCorrectionOutcome {
        delivery_transaction_id: delivery.map(|(id, _)| id),
        dispatch_id: dispatch.map(|dispatch| dispatch.id),
        status,
    })
}

/// Record a negative review of a parked AwaitingMerge delivery. Review text
/// never grants import authority, including when it quotes command markers.
///
/// This is deliberately separate from generic task updates: the delivery proof
/// lock must not prevent recording a negative verdict — recording a failed
/// review is exactly when the proof boundary should yield. The worker keeps
/// ownership and its branch history; CAS invalidates the rejected anchor and
/// proof so a new close cycle requires corrective commits rather than reusing
/// the declined proof.
///
/// It works for every parked shape: an exact Resolved delivery proof, a
/// delivery whose dispatch never resolved or never bound (GH #82), a delivery
/// that already merged before review failed (GH #55 amendment case), and a
/// legacy park with no delivery record at all. Only the task status matters as
/// an admission gate.
pub fn request_changes_for_parked_delivery(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
) -> Result<RequestChangesOutcome> {
    request_changes_for_parked_delivery_with_merge_sources(
        cas_dir, task_id, supervisor_agent_id, reason, &[],
    )
}

/// The authenticated supervisor adapter supplies explicit immutable import
/// grants. Other review/rejection callers use the text-inert wrapper above.
/// Never derive authority from `reason`: it can contain quoted findings.
pub fn request_changes_for_parked_delivery_with_merge_sources(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
    source_commits: &[String],
) -> Result<RequestChangesOutcome> {
    request_changes_for_reviewed_delivery(cas_dir, task_id, supervisor_agent_id, reason, source_commits, None)
}

pub fn request_changes_for_reviewed_delivery(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
    source_commits: &[String],
    reviewed_rejection: Option<&str>,
) -> Result<RequestChangesOutcome> {
    request_changes_for_parked_delivery_impl(
        cas_dir, task_id, supervisor_agent_id, reason, source_commits, None, None, reviewed_rejection,
    ).map(|outcome| outcome.expect("manual request-changes has no repair budget"))
}

pub fn request_changes_for_observed_delivery(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
    observed: (&str, &str, &str),
    reviewed_rejection: Option<&str>,
) -> Result<RequestChangesOutcome> {
    request_changes_for_parked_delivery_impl(
        cas_dir, task_id, supervisor_agent_id, reason, &[], None, Some(observed), reviewed_rejection,
    ).map(|outcome| outcome.expect("an observed delivery has no automatic repair budget"))
}

/// Atomically consume one automatic repair with the existing decline transition.
/// A concurrent callback, stale dispatch, or corrective rejection cannot reopen twice.
pub fn auto_return_premerge_rejection(
    cas_dir: &Path,
    task_id: &str,
    owner_id: &str,
    reason: &str,
    dispatch_id: &str,
    rejected_anchor: &str,
) -> Result<Option<RequestChangesOutcome>> {
    request_changes_for_parked_delivery_impl(
        cas_dir, task_id, owner_id, reason, &[], Some((dispatch_id, rejected_anchor)), None, None,
    )
}

pub const REPEAT_REVIEW_REQUIRED: &str = "repeat_review_admission_required";

pub(crate) fn latest_repeated_rejection_with_conn(conn: &Connection, task_id: &str) -> Result<Option<(String, DateTime<Utc>, u64)>> {
    let mut query = conn.prepare_cached(
        "SELECT id, created_at, COUNT(*) OVER () FROM verifications WHERE task_id = ?1 AND status = 'rejected'
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )?;
    let mut rows = query.query([task_id])?;
    let Some(latest) = rows.next()? else { return Ok(None) };
    let id = latest.get(0)?;
    let created_at: String = latest.get(1)?;
    let count = u64::try_from(latest.get::<_, i64>(2)?)
        .map_err(|error| StoreError::Parse(format!("invalid rejection count: {error}")))?;
    if count < 2 { return Ok(None); }
    let created_at = DateTime::parse_from_rfc3339(&created_at)
        .map_err(|error| StoreError::Parse(format!("invalid rejection timestamp: {error}")))?
        .with_timezone(&Utc);
    Ok(Some((id, created_at, count)))
}

fn request_changes_for_parked_delivery_impl(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
    source_commits: &[String],
    automatic_repair: Option<(&str, &str)>,
    observed: Option<(&str, &str, &str)>,
    _reviewed_rejection: Option<&str>,
) -> Result<Option<RequestChangesOutcome>> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(StoreError::Parse(
            "request_changes requires a non-empty supervisor reason".to_string(),
        ));
    }
    if supervisor_agent_id.trim().is_empty() {
        return Err(StoreError::Parse(
            "request_changes requires an authenticated supervisor".to_string(),
        ));
    }

    SqliteTaskStore::open(cas_dir)?.init()?;
    SqliteEventStore::open(cas_dir)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    crate::shared_db::lock_connection(&store.conn)?
        .execute_batch(crate::delivery_store::DELIVERY_SCHEMA)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;

    let dispatch = get_latest_verification_dispatch_with_conn(&tx, task_id)?
        .filter(|dispatch| dispatch.task_id == task_id);

    // Latest delivery transaction for this task, whatever state it is in.
    let delivery: Option<(String, String, WorkerDeliveryState)> = tx
        .query_row(
            "SELECT t.id, t.receipt_id, t.state
             FROM worker_delivery_transactions t
             JOIN worker_completion_receipts r ON t.receipt_id = r.id
             WHERE t.task_id = ?1 ORDER BY r.created_at DESC LIMIT 1",
            params![task_id],
            |row| {
                let id: String = row.get(0)?;
                let receipt_id: String = row.get(1)?;
                let state: String = row.get(2)?;
                Ok((id, receipt_id, state))
            },
        )
        .optional()?
        .map(|(id, receipt_id, state)| {
            WorkerDeliveryState::from_str(&state)
                .map(|state| (id, receipt_id, state))
                .map_err(|error| {
                    StoreError::Parse(format!("invalid worker delivery state: {error}"))
                })
        })
        .transpose()?;

    let boundary = match (&delivery, &dispatch) {
        (None, _) => RequestChangesBoundary::Legacy,
        (Some((_, _, WorkerDeliveryState::Merged)), _) => RequestChangesBoundary::Merged,
        (
            Some((transaction_id, receipt_id, WorkerDeliveryState::AwaitingMerge)),
            Some(dispatch),
        ) if dispatch.state == VerificationDispatchState::Resolved
            && dispatch.receipt().map_err(StoreError::Parse)?.transaction()
                == Some((receipt_id.as_str(), transaction_id.as_str())) =>
        {
            RequestChangesBoundary::Exact
        }
        (Some(_), _) => RequestChangesBoundary::UnboundDelivery,
    };

    let (status, notes, deliverables_json): (String, String, String) = tx
        .query_row(
            "SELECT status, notes, deliverables FROM tasks WHERE id = ?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => StoreError::TaskNotFound(task_id.to_string()),
            other => StoreError::Database(other),
        })?;
    let mut deliverables: TaskDeliverables = serde_json::from_str(&deliverables_json)
        .map_err(|error| StoreError::Parse(format!("invalid task deliverables: {error}")))?;
    if let Some((dispatch_id, anchor)) = automatic_repair {
        let current = crate::delivery_cycle::row_counter(&deliverables);
        if !dispatch.as_ref().is_some_and(|row|
            row.id == dispatch_id && row.owner_agent_id == supervisor_agent_id
                && row.state == VerificationDispatchState::Resolved)
            || deliverables.premerge_repair.as_ref().is_some_and(|receipt|
                receipt.dispatch_id == dispatch_id || receipt.repair_cycle == current)
            || !matches!(status.as_str(), "awaiting_merge" | "blocked")
        {
            return Ok(None);
        }
        // A receipt-path verdict projects Blocked before this continuation.
        // Only its exact failed transaction can return that state; an external
        // hold or a stale receipt must remain held. Its immutable source is
        // authoritative even when the task has no parked anchor.
        let source = if let Some((receipt_id, transaction_id)) = dispatch.as_ref()
            .expect("current resolved dispatch checked above").receipt().map_err(StoreError::Parse)?.transaction()
        {
            if !delivery.as_ref().is_some_and(|(id, receipt, state)|
                id == transaction_id && receipt == receipt_id && *state == WorkerDeliveryState::VerificationFailed)
            { return Ok(None); }
            tx.query_row("SELECT commit_sha FROM worker_completion_receipts WHERE id = ?1 AND task_id = ?2",
                params![receipt_id, task_id], |row| row.get::<_, String>(0)).optional()?
        } else if status == TaskStatus::AwaitingMerge.to_string() {
            deliverables.factory_branch_anchor.clone()
        } else { None };
        if source.as_deref() != Some(anchor) { return Ok(None); }
        let rejected: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM verifications WHERE dispatch_id = ?1 AND status = 'rejected')",
            params![dispatch_id], |row| row.get(0),
        )?;
        if !rejected { return Ok(None); }
    }
    if let Some((branch, target, anchor)) = observed {
        crate::delivery_store::clear_pending_observed_delivery_merge_with_conn(&tx, task_id, branch, target, anchor)?;
    }
    // Typed grants come only from the supervisor adapter, never review prose.
    for source in source_commits {
        if !matches!(source.len(), 40 | 64) || !source.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(StoreError::Parse("merge_source requires a full immutable commit SHA".into()));
        }
        let work_target = deliverables.work_target.clone().ok_or_else(||
            StoreError::Parse("merge_source requires a declared task work target".into()))?;
        let commit = source.to_ascii_lowercase();
        if !deliverables.authorized_merge_sources.iter().any(|known|
            known.commit == commit && known.work_target == work_target)
        {
            deliverables.authorized_merge_sources.push(cas_types::AuthorizedMergeSource {
                commit, supervisor_id: supervisor_agent_id.to_string(), work_target,
            });
        }
    }
    let blocked_parked = status == TaskStatus::Blocked.to_string()
        && (deliverables.parked_branch.is_some()
            || deliverables.factory_branch_anchor.is_some()
            || delivery.is_some());
    if status != TaskStatus::AwaitingMerge.to_string() && !blocked_parked {
        return Err(StoreError::Parse(format!(
            "request_changes requires awaiting_merge or blocked with a recorded parked delivery, found {status}"
        )));
    }
    let rejected_branch = deliverables
        .parked_branch
        .as_deref()
        .unwrap_or("the factory branch")
        .to_string();
    // The active anchor is intentionally invalidated so a new close cycle
    // cannot reuse it as merge authority. Preserve it separately as task
    // identity: the declined delivery is still this task's work, and a later
    // lease must not reclassify its unmerged commit as unrelated lane residue.
    let declined_anchor = deliverables.factory_branch_anchor.clone();
    deliverables.decline_factory_branch_anchor();
    deliverables.parked_branch = None;
    deliverables.merge_conflicted = false;
    // cas-46ea: the declined delivery's merge no longer authorizes a close.
    deliverables.green_merge_commit = None;
    deliverables.merge_ci_admission = None;
    deliverables.review_envelope = None;
    // A corrective close cycle must not keep watching the prior delivery PR;
    // the next parked tip may use the same factory branch with a new PR.
    deliverables.delivery_pr_number = None;
    deliverables.delivery_pr_merge_commit = None;
    deliverables.delivery_pr_merged_at = None;

    let now = Utc::now();
    let branch_handling = if boundary == RequestChangesBoundary::Merged {
        "prior commits are already merged into the target branch; the assigned worker must land corrective commits (including an explicit revert commit when requested) as new work.".to_string()
    } else {
        format!(
            "prior commits remain on {rejected_branch}; the assigned worker must add corrective commits (including an explicit revert commit when requested) before re-delivery."
        )
    };
    let note = request_changes_audit_note(now, reason, &branch_handling);
    let notes = if notes.is_empty() {
        note.clone()
    } else {
        format!("{notes}\n\n{note}")
    };

    // Invalidate whatever proof authorized (or was about to authorize) the
    // declined close, so re-close needs a fresh cycle. A Pending/Claimed
    // dispatch is invalidated directly: the task is going back to the worker,
    // so an in-flight verification for the rejected scope is stale either way.
    if let Some(active) = dispatch.as_ref() {
        let invalidated = match active.state {
            VerificationDispatchState::Resolved | VerificationDispatchState::TimedOut => {
                invalidate_verification_dispatch_for_new_cycle_with_conn(&tx, &active.id)?.state
                    == VerificationDispatchState::Invalidated
            }
            VerificationDispatchState::Pending | VerificationDispatchState::Claimed => {
                tx.execute(
                    "UPDATE verification_dispatches
                     SET state = 'invalidated', resolved_at = ?2
                     WHERE id = ?1 AND state IN ('pending', 'claimed')",
                    params![active.id, now.to_rfc3339()],
                )? == 1
            }
            VerificationDispatchState::Invalidated => true,
        };
        if !invalidated {
            return Err(StoreError::Parse(
                "request_changes could not invalidate the declined delivery proof".to_string(),
            ));
        }
    }

    // A delivery still in flight is declined; an already-merged one keeps its
    // merged state because the merge is a fact the audit trail must retain.
    if let Some((transaction_id, _, state)) = delivery.as_ref()
        && matches!(
            state,
            WorkerDeliveryState::VerificationFailed
                | WorkerDeliveryState::AwaitingVerification
                | WorkerDeliveryState::AwaitingMerge
                | WorkerDeliveryState::MergeAuthorized
                | WorkerDeliveryState::CloseReady
        )
    {
        let delivery_changed = tx.execute(
            "UPDATE worker_delivery_transactions
             SET state = ?2, supervisor_agent_id = ?3,
                 last_error_code = 'changes_requested', last_error_detail = ?4, updated_at = ?5
             WHERE id = ?1 AND task_id = ?6 AND state = ?7",
            params![
                transaction_id,
                WorkerDeliveryState::ChangesRequested.to_string(),
                supervisor_agent_id,
                reason,
                now.to_rfc3339(),
                task_id,
                state.to_string(),
            ],
        )?;
        if delivery_changed != 1 {
            return Err(StoreError::Parse(
                "request_changes delivery transition raced".to_string(),
            ));
        }
        let event_id = format!("wde-{:032x}", rand::random::<u128>());
        tx.execute(
            "INSERT INTO worker_delivery_events
             (id, transaction_id, state, actor_agent_id, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                event_id,
                transaction_id,
                WorkerDeliveryState::ChangesRequested.to_string(),
                supervisor_agent_id,
                reason,
                now.to_rfc3339(),
            ],
        )?;
        record_delivery_event_reason(&tx, task_id, &event_id,
            WorkerDeliveryState::ChangesRequested, supervisor_agent_id, now)?;
    } else if let Some(anchor) = declined_anchor.as_deref() {
        record_delivery_reason_with_conn(&tx, task_id,
            &DeliveryReason::Returned(WorkerDeliveryState::ChangesRequested.to_string()),
            Some(anchor), supervisor_agent_id, now)?;
    }
    let prior_notes: String = tx.query_row("SELECT notes FROM tasks WHERE id = ?1", params![task_id], |row| row.get(0))?;
    let safe_notes = crate::task_note_markers::neutralize_new_markers(&notes, Some(&prior_notes));
    // cas-50b2: request-changes ends the delivery cycle; the corrective
    // delivery's first anchor write mints the next one.
    deliverables.delivery_cycle = crate::delivery_cycle::end_delivery_cycle_with_conn(
        &tx, task_id, deliverables.delivery_cycle, now,
    )?;
    if let Some((dispatch_id, rejected_anchor)) = automatic_repair {
        let criteria: String = tx.query_row("SELECT acceptance_criteria FROM tasks WHERE id = ?1", params![task_id], |row| row.get(0))?;
        deliverables.premerge_repair = Some(cas_types::PremergeRepair {
            dispatch_id: dispatch_id.into(), rejected_anchor: rejected_anchor.into(),
            repair_cycle: deliverables.delivery_cycle,
            acceptance: Some(cas_types::acceptance_digest(&criteria)),
        });
    }
    let task_changed = tx.execute(
        "UPDATE tasks
         SET status = 'open', notes = ?2, deliverables = ?3,
             pending_verification = 0, pending_worktree_merge = 0, updated_at = ?4
         WHERE id = ?1 AND status = ?5",
        params![
            task_id,
            safe_notes.as_ref(),
            serde_json::to_string(&deliverables).map_err(|error| {
                StoreError::Parse(format!("failed to serialize task deliverables: {error}"))
            })?,
            now.to_rfc3339(),
            status,
        ],
    )?;
    if task_changed != 1 {
        return Err(StoreError::Parse(
            "request_changes task transition raced".to_string(),
        ));
    }
    let event = Event::new(EventType::TaskNoteAdded, EventEntityType::Task, task_id, note);
    record_event_with_conn(&tx, &event)?;
    tx.commit()?;
    Ok(Some(RequestChangesOutcome {
        boundary,
        delivery_transaction_id: delivery.map(|(id, _, _)| id),
        dispatch_id: dispatch.map(|dispatch| dispatch.id),
        branch_handling,
    }))
}

fn invalidate_verification_dispatch_for_new_cycle_with_conn(
    conn: &Connection,
    dispatch_id: &str,
) -> Result<VerificationDispatch> {
    let dispatch = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    let latest = get_latest_verification_dispatch_with_conn(conn, &dispatch.task_id)?
        .ok_or_else(|| StoreError::NotFound("latest verification dispatch".to_string()))?;
    if latest.id != dispatch.id {
        return Err(StoreError::Parse(
            "verification proof-cycle invalidation no longer names the latest task dispatch"
                .to_string(),
        ));
    }
    if !matches!(
        dispatch.state,
        VerificationDispatchState::Resolved | VerificationDispatchState::TimedOut
    ) {
        return Ok(dispatch);
    }
    let now = Utc::now();
    let changed = conn.execute(
        "UPDATE verification_dispatches
         SET state = 'invalidated', resolved_at = ?2
         WHERE id = ?1 AND state IN ('resolved', 'timed_out')",
        params![dispatch.id, now.to_rfc3339()],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verification proof-cycle invalidation raced".to_string(),
        ));
    }
    get_verification_dispatch_with_conn(conn, dispatch_id)
}

/// Mint an unbound legacy explicit-bearer verifier capability.
///
/// Retained only for compatibility with already-integrated explicit-token
/// clients and regression coverage. Production hook paths must use
/// [`issue_server_verifier_handoff`] and never release raw bearer material.
pub fn issue_verifier_capability(
    cas_dir: &Path,
    task_id: &str,
    issuer_agent_id: &str,
) -> Result<IssuedVerifierCapability> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let dispatch = get_latest_verification_dispatch_with_conn(&conn, task_id)?
        .filter(|dispatch| {
            dispatch.state == VerificationDispatchState::Pending
                && dispatch.owner_agent_id == issuer_agent_id
                && dispatch.deadline_at > Utc::now()
        })
        .ok_or_else(|| {
            StoreError::Parse(
                "verifier capability requires an active owned unexpired dispatch".to_string(),
            )
        })?;
    let random_id: u128 = rand::random();
    let random_secret: [u8; 32] = rand::random();
    let id = format!("vcap-{random_id:032x}");
    let secret: String = random_secret
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let token = format!("{id}.{secret}");
    let issued_at = Utc::now();
    let capability = VerifierCapability {
        id: id.clone(),
        task_id: task_id.to_string(),
        dispatch_id: Some(dispatch.id),
        issuer_agent_id: issuer_agent_id.to_string(),
        verifier_agent_id: None,
        token_hash: capability_token_hash(&token),
        issued_at,
        expires_at: issued_at + Duration::minutes(VERIFIER_CAPABILITY_TTL_MINUTES),
        bound_at: None,
        consumed_at: None,
    };
    conn.execute(
        "INSERT INTO verification_capabilities
         (id, task_id, dispatch_id, issuer_agent_id, verifier_agent_id, token_hash,
          issued_at, expires_at, bound_at, consumed_at)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, NULL, NULL)",
        params![
            capability.id,
            capability.task_id,
            capability.dispatch_id,
            capability.issuer_agent_id,
            capability.token_hash,
            capability.issued_at.to_rfc3339(),
            capability.expires_at.to_rfc3339(),
        ],
    )?;
    Ok(IssuedVerifierCapability { capability, token })
}

/// Create a one-time verifier handoff that never releases bearer material.
///
/// The random secret exists only long enough to derive a domain-separated
/// digest. SubagentStart later binds the unique server-side row by registered
/// parent and official child identity; no prompt or request value carries
/// authority.
pub fn issue_server_verifier_handoff(
    cas_dir: &Path,
    task_id: &str,
    dispatch_id: &str,
    issuer_agent_id: &str,
    tool_use_id: &str,
) -> Result<VerifierCapability> {
    let secret: [u8; 32] = rand::random();
    issue_server_verifier_handoff_with_secret(
        cas_dir,
        task_id,
        dispatch_id,
        issuer_agent_id,
        tool_use_id,
        &secret,
    )
}

/// Deterministic entropy seam for privacy regressions.
///
/// Production callers must use [`issue_server_verifier_handoff`]. This
/// function still returns only the durable hash-only capability, never
/// `secret`.
#[doc(hidden)]
pub fn issue_server_verifier_handoff_with_secret(
    cas_dir: &Path,
    task_id: &str,
    dispatch_id: &str,
    issuer_agent_id: &str,
    tool_use_id: &str,
    secret: &[u8],
) -> Result<VerifierCapability> {
    if tool_use_id.trim().is_empty() || secret.is_empty() {
        return Err(StoreError::Parse(
            "verifier handoff requires hook-local correlation and entropy".to_string(),
        ));
    }

    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let capability =
        issue_server_verifier_handoff_with_conn(&tx, task_id, dispatch_id, issuer_agent_id, tool_use_id, secret)?;
    tx.commit()?;
    Ok(capability)
}

fn issue_server_verifier_handoff_with_conn(
    tx: &Connection,
    task_id: &str,
    dispatch_id: &str,
    issuer_agent_id: &str,
    tool_use_id: &str,
    secret: &[u8],
) -> Result<VerifierCapability> {
    let now = Utc::now();
    let now_value = now.to_rfc3339();

    // Failed/cancelled spawns that never reached a terminal hook are recoverable
    // after expiry. Bound or consumed rows are immutable audit records.
    let mut expired_stmt = tx.prepare(
        "SELECT h.capability_id
         FROM verification_handoffs h
         JOIN verification_capabilities c ON c.id = h.capability_id
         WHERE h.state = 'pending' AND c.verifier_agent_id IS NULL
               AND c.consumed_at IS NULL AND c.expires_at <= ?1",
    )?;
    let expired_ids: Vec<String> = expired_stmt
        .query_map(params![now_value], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    drop(expired_stmt);
    for id in expired_ids {
        tx.execute(
            "DELETE FROM verification_handoffs WHERE capability_id = ?1 AND state = 'pending'",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM verification_capabilities
             WHERE id = ?1 AND verifier_agent_id IS NULL AND consumed_at IS NULL",
            params![id],
        )?;
    }

    let pending_count: i64 = tx.query_row(
        "SELECT COUNT(*)
         FROM verification_handoffs h
         JOIN verification_capabilities c ON c.id = h.capability_id
         WHERE h.issuer_agent_id = ?1 AND h.state = 'pending'
               AND c.verifier_agent_id IS NULL AND c.consumed_at IS NULL
               AND c.expires_at > ?2",
        params![issuer_agent_id, now_value],
        |row| row.get(0),
    )?;
    if pending_count != 0 {
        return Err(StoreError::VerifierHandoffPending);
    }

    let mut dispatch = get_verification_dispatch_with_conn(tx, dispatch_id)?;
    if dispatch.task_id != task_id
        || dispatch.owner_agent_id != issuer_agent_id
        || dispatch.state != VerificationDispatchState::Pending
    {
        return Err(StoreError::VerifierHandoffNotActive {
            dispatch_id: dispatch.id,
        });
    }
    // A replacement is scheduled against a dispatch whose first verifier never
    // started, so its deadline may already have passed while it is still
    // pending. Refresh it in this transaction so the claim cannot be refused
    // for the very expiry the replacement exists to recover from.
    if dispatch.deadline_at <= now {
        let deadline = now + Duration::minutes(10);
        tx.execute(
            "UPDATE verification_dispatches SET deadline_at = ?2
             WHERE id = ?1 AND state = 'pending' AND verifier_agent_id IS NULL",
            params![dispatch.id, deadline.to_rfc3339()],
        )?;
        dispatch.deadline_at = deadline;
    }

    let issued_at = now;
    // The work deadline can elapse while a bound verifier is still reviewing.
    // Keep credential lifetime separate, with its original hard 30-minute cap.
    let expires_at = issued_at + Duration::minutes(VERIFIER_CAPABILITY_TTL_MINUTES);
    let capability = VerifierCapability {
        id: format!("{SERVER_HANDOFF_ID_PREFIX}{:032x}", rand::random::<u128>()),
        task_id: task_id.to_string(),
        dispatch_id: Some(dispatch.id),
        issuer_agent_id: issuer_agent_id.to_string(),
        verifier_agent_id: None,
        token_hash: verifier_handoff_secret_hash(secret),
        issued_at,
        expires_at,
        bound_at: None,
        consumed_at: None,
    };
    tx.execute(
        "INSERT INTO verification_capabilities
         (id, task_id, dispatch_id, issuer_agent_id, verifier_agent_id, token_hash,
          issued_at, expires_at, bound_at, consumed_at)
         VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, NULL, NULL)",
        params![
            capability.id,
            capability.task_id,
            capability.dispatch_id,
            capability.issuer_agent_id,
            capability.token_hash,
            capability.issued_at.to_rfc3339(),
            capability.expires_at.to_rfc3339(),
        ],
    )?;
    tx.execute(
        "INSERT INTO verification_handoffs
         (capability_id, issuer_agent_id, verifier_agent_id, tool_use_id_hash,
          state, created_at, bound_at, consumed_at)
         VALUES (?1, ?2, NULL, ?3, 'pending', ?4, NULL, NULL)",
        params![
            capability.id,
            capability.issuer_agent_id,
            verifier_handoff_tool_hash(tool_use_id),
            capability.issued_at.to_rfc3339(),
        ],
    )?;
    Ok(capability)
}

/// Bind the sole live server handoff for one registered parent to the exact
/// official child and atomically claim its exact dispatch.
///
/// There is intentionally no ordering fallback: zero or multiple candidates
/// fail closed.
pub fn bind_server_verifier_handoff(
    cas_dir: &Path,
    issuer_agent_id: &str,
    verifier_agent_id: &str,
) -> Result<VerifierCapability> {
    validate_distinct_verifier_child(issuer_agent_id, verifier_agent_id)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let bound = bind_server_verifier_handoff_with_conn(&tx, issuer_agent_id, verifier_agent_id)?;
    tx.commit()?;
    Ok(bound)
}

/// Bind and claim one exact server handoff together with registration of its
/// official verifier child. Agent and verification state share one SQLite
/// connection, so a registry failure rolls back every authority transition.
pub fn bind_server_verifier_handoff_and_register_child(
    cas_dir: &Path,
    issuer_agent_id: &str,
    child: &Agent,
) -> Result<VerifierCapability> {
    validate_distinct_verifier_child(issuer_agent_id, &child.id)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let bound = bind_child_with_conn(&tx, issuer_agent_id, child)?;
    tx.commit()?;
    Ok(bound)
}

fn bind_child_with_conn(tx: &Connection, issuer_agent_id: &str, child: &Agent) -> Result<VerifierCapability> {
    if child.name != "task-verifier"
        || child.agent_type != AgentType::SubAgent
        || child.role != AgentRole::Standard
        || child.parent_id.as_deref() != Some(issuer_agent_id)
        || child.status != AgentStatus::Active
    {
        return Err(StoreError::Parse(
            "verifier handoff requires the exact official task-verifier child identity".to_string(),
        ));
    }

    let issuer_status: Option<String> = tx
        .query_row(
            "SELECT status FROM agents WHERE id = ?1",
            params![issuer_agent_id],
            |row| row.get(0),
        )
        .optional()?;
    if !issuer_status.as_deref().is_some_and(|status| {
        matches!(
            status.parse::<AgentStatus>(),
            Ok(AgentStatus::Active | AgentStatus::Idle)
        )
    }) {
        return Err(StoreError::Parse(
            "verifier handoff issuer is not an active registered parent".to_string(),
        ));
    }

    let existing_identity: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT agent_type, role, parent_id FROM agents WHERE id = ?1",
            params![child.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if existing_identity
        .as_ref()
        .is_some_and(|(agent_type, role, parent_id)| {
            agent_type.parse::<AgentType>().ok() != Some(AgentType::SubAgent)
                || role.parse::<AgentRole>().ok() != Some(AgentRole::Standard)
                || parent_id.as_deref() != Some(issuer_agent_id)
        })
    {
        return Err(StoreError::Parse(
            "verifier child identity conflicts with an existing registered session".to_string(),
        ));
    }

    let bound = bind_server_verifier_handoff_with_conn(tx, issuer_agent_id, &child.id)?;
    register_agent_with_conn(tx, child)?;
    Ok(bound)
}

/// cas-111e: the daemon's own verifier start issues, binds and registers in one
/// transaction. Separate calls let a bind lost to store contention leave a
/// pending handoff that refused every later start for its parent until expiry.
pub fn issue_and_bind_server_verifier_handoff(
    cas_dir: &Path,
    task_id: &str,
    dispatch_id: &str,
    tool_use_id: &str,
    child: &Agent,
) -> Result<VerifierCapability> {
    let issuer_agent_id = child.parent_id.as_deref().unwrap_or_default();
    validate_distinct_verifier_child(issuer_agent_id, &child.id)?;
    let secret: [u8; 32] = rand::random();
    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    issue_server_verifier_handoff_with_conn(&tx, task_id, dispatch_id, issuer_agent_id, tool_use_id, &secret)?;
    let bound = bind_child_with_conn(&tx, issuer_agent_id, child)?;
    tx.commit()?;
    Ok(bound)
}

fn validate_distinct_verifier_child(issuer_agent_id: &str, verifier_agent_id: &str) -> Result<()> {
    if issuer_agent_id.trim().is_empty()
        || verifier_agent_id.trim().is_empty()
        || issuer_agent_id == verifier_agent_id
    {
        return Err(StoreError::Parse(
            "verifier handoff requires a distinct registered child".to_string(),
        ));
    }
    Ok(())
}

fn bind_server_verifier_handoff_with_conn(
    conn: &Connection,
    issuer_agent_id: &str,
    verifier_agent_id: &str,
) -> Result<VerifierCapability> {
    let now = Utc::now();
    let mut stmt = conn.prepare(
        "SELECT h.capability_id
         FROM verification_handoffs h
         JOIN verification_capabilities c ON c.id = h.capability_id
         WHERE h.issuer_agent_id = ?1 AND h.state = 'pending'
               AND c.verifier_agent_id IS NULL AND c.consumed_at IS NULL
               AND c.expires_at > ?2
         ORDER BY h.capability_id",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![issuer_agent_id, now.to_rfc3339()], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    drop(stmt);
    if ids.len() != 1 {
        return Err(StoreError::Parse(
            "verifier handoff is missing or ambiguous for this registered parent".to_string(),
        ));
    }

    let capability = load_capability_with_conn(conn, &ids[0])?;
    if !is_server_handoff(&capability) || capability.issuer_agent_id != issuer_agent_id {
        return Err(StoreError::Parse(
            "verifier handoff type or issuer binding is invalid".to_string(),
        ));
    }
    let dispatch_id = capability.dispatch_id.as_deref().ok_or_else(|| {
        StoreError::Parse("verifier handoff has no exact proof boundary".to_string())
    })?;
    let dispatch = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    if dispatch.task_id != capability.task_id
        || dispatch.owner_agent_id != issuer_agent_id
        || dispatch.state != VerificationDispatchState::Pending
        || dispatch.deadline_at <= now
    {
        return Err(StoreError::VerifierHandoffNotActive {
            dispatch_id: dispatch.id,
        });
    }

    let bound_at = now;
    let changed = conn.execute(
        "UPDATE verification_capabilities
         SET verifier_agent_id = ?2, bound_at = ?3
         WHERE id = ?1 AND verifier_agent_id IS NULL AND consumed_at IS NULL
               AND expires_at > ?3",
        params![capability.id, verifier_agent_id, bound_at.to_rfc3339()],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verifier handoff binding raced or expired".to_string(),
        ));
    }
    let handoff_changed = conn.execute(
        "UPDATE verification_handoffs
         SET verifier_agent_id = ?2, state = 'bound', bound_at = ?3
         WHERE capability_id = ?1 AND issuer_agent_id = ?4 AND state = 'pending'
               AND verifier_agent_id IS NULL",
        params![
            capability.id,
            verifier_agent_id,
            bound_at.to_rfc3339(),
            issuer_agent_id,
        ],
    )?;
    if handoff_changed != 1 {
        return Err(StoreError::Parse(
            "verifier handoff state binding raced".to_string(),
        ));
    }
    let claimed = conn.execute(
        "UPDATE verification_dispatches
         SET verifier_agent_id = ?3, capability_id = ?4, state = 'claimed'
         WHERE id = ?1 AND owner_agent_id = ?2 AND state = 'pending'
               AND deadline_at > ?5",
        params![
            dispatch.id,
            issuer_agent_id,
            verifier_agent_id,
            capability.id,
            now.to_rfc3339(),
        ],
    )?;
    if claimed != 1 {
        return Err(StoreError::Parse(
            "verifier handoff could not claim its exact dispatch".to_string(),
        ));
    }
    record_verifier_running(conn, &dispatch, verifier_agent_id, now)?;
    load_capability_with_conn(conn, &capability.id)
}

fn record_verifier_running(
    conn: &Connection,
    dispatch: &VerificationDispatch,
    verifier_agent_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    if matches!(
        dispatch.receipt(),
        Ok(cas_types::VerificationReceipt::DeliveryCycle(_) | cas_types::VerificationReceipt::TransactionReceipt { .. })
    ) {
        record_delivery_reason_with_conn(
            conn, &dispatch.task_id, &DeliveryReason::VerifierRunning, Some(&dispatch.id),
            verifier_agent_id, now,
        )?;
    }
    Ok(())
}

/// Remove one exact failed/cancelled spawn handoff by hook-local tool-use ID.
///
/// Bound and consumed rows are immutable and are never selected by this
/// cleanup path.
pub fn cancel_unbound_server_verifier_handoff(
    cas_dir: &Path,
    issuer_agent_id: &str,
    tool_use_id: &str,
) -> Result<bool> {
    if issuer_agent_id.trim().is_empty() || tool_use_id.trim().is_empty() {
        return Ok(false);
    }
    let store = SqliteVerificationStore::open(cas_dir)?;
    let mut conn = crate::shared_db::lock_connection(&store.conn)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tool_use_id_hash = verifier_handoff_tool_hash(tool_use_id);
    let mut stmt = tx.prepare(
        "SELECT h.capability_id
         FROM verification_handoffs h
         JOIN verification_capabilities c ON c.id = h.capability_id
         WHERE h.issuer_agent_id = ?1 AND h.state = 'pending'
               AND h.verifier_agent_id IS NULL AND c.verifier_agent_id IS NULL
               AND c.consumed_at IS NULL AND h.tool_use_id_hash = ?2
         ORDER BY h.capability_id",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![issuer_agent_id, tool_use_id_hash], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    drop(stmt);
    match ids.as_slice() {
        [] => {
            tx.commit()?;
            Ok(false)
        }
        [id] => {
            let handoff_changed = tx.execute(
                "DELETE FROM verification_handoffs
                 WHERE capability_id = ?1 AND state = 'pending'
                       AND verifier_agent_id IS NULL",
                params![id],
            )?;
            let changed = if handoff_changed == 1 {
                tx.execute(
                    "DELETE FROM verification_capabilities
                     WHERE id = ?1 AND verifier_agent_id IS NULL AND consumed_at IS NULL",
                    params![id],
                )?
            } else {
                0
            };
            tx.commit()?;
            Ok(changed == 1)
        }
        _ => Err(StoreError::Parse(
            "verifier handoff cleanup is ambiguous".to_string(),
        )),
    }
}

/// Inspect the unique bound server handoff for one authenticated child.
///
/// The result is used only to select the exact dispatch before the verdict
/// transaction. Consumption revalidates every field atomically.
pub fn inspect_bound_server_verifier_handoff(
    cas_dir: &Path,
    task_id: &str,
    verifier_agent_id: &str,
    dispatch_id: Option<&str>,
) -> Result<VerifierCapability> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let mut stmt = conn.prepare(
        "SELECT h.capability_id
         FROM verification_handoffs h
         JOIN verification_capabilities c ON c.id = h.capability_id
         WHERE h.state = 'bound' AND h.verifier_agent_id = ?2
               AND c.task_id = ?1 AND c.verifier_agent_id = ?2
               AND c.consumed_at IS NULL
               AND (?3 IS NULL OR c.dispatch_id = ?3)
         ORDER BY h.capability_id",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![task_id, verifier_agent_id, dispatch_id], |row| {
            row.get(0)
        })?
        .collect::<std::result::Result<_, _>>()?;
    if ids.len() != 1 {
        return Err(StoreError::Parse(
            "bound verifier handoff is missing or ambiguous".to_string(),
        ));
    }
    let capability = load_capability_with_conn(&conn, &ids[0])?;
    if !is_server_handoff(&capability) {
        return Err(StoreError::Parse(
            "bound verifier handoff type is invalid".to_string(),
        ));
    }
    Ok(capability)
}

/// Atomically consume one exact server-side verifier handoff.
pub fn consume_server_verifier_handoff_with_conn(
    conn: &Connection,
    capability_id: &str,
    task_id: &str,
    verifier_agent_id: &str,
) -> Result<VerifierCapability> {
    consume_server_handoff_with_conn(conn, capability_id, task_id, verifier_agent_id, None)
}

/// Consume an already-bound official child after its review deadline. The MCP
/// server must first revalidate the immutable premerge source/tree/plan; this
/// transaction rechecks the exact latest dispatch and proof before consumption.
/// Generic bearer tokens and unbound handoffs never use this exception.
pub fn consume_current_premerge_verifier_handoff_with_conn(
    conn: &Connection,
    capability_id: &str,
    task_id: &str,
    verifier_agent_id: &str,
    expected: &VerificationDispatch,
) -> Result<VerifierCapability> {
    if conn.is_autocommit() {
        return Err(StoreError::Parse(
            "late premerge verdict requires an atomic verdict transaction".into(),
        ));
    }
    consume_server_handoff_with_conn(
        conn,
        capability_id,
        task_id,
        verifier_agent_id,
        Some(expected),
    )
}

fn consume_server_handoff_with_conn(
    conn: &Connection,
    capability_id: &str,
    task_id: &str,
    verifier_agent_id: &str,
    expected: Option<&VerificationDispatch>,
) -> Result<VerifierCapability> {
    let capability = load_capability_with_conn(conn, capability_id)?;
    if !is_server_handoff(&capability) {
        return Err(StoreError::Parse(
            "verifier handoff type is invalid".to_string(),
        ));
    }
    let dispatch_id = capability.dispatch_id.as_deref().ok_or_else(|| {
        StoreError::Parse("verifier handoff has no exact proof boundary".to_string())
    })?;
    let dispatch = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    let now = Utc::now();
    let late_current = expected.is_some_and(|expected| {
        *expected == dispatch
            && dispatch.repository.is_some()
            && matches!(
                dispatch.state,
                VerificationDispatchState::Claimed | VerificationDispatchState::TimedOut
            )
            && capability.bound_at.is_some_and(|bound| {
                capability.issued_at <= bound
                    && bound < capability.expires_at
                    && bound < dispatch.deadline_at
            })
    });
    if expected.is_some()
        && (!late_current
            || get_latest_verification_dispatch_with_conn(conn, task_id)?
                .is_none_or(|current| current.id != dispatch.id))
    {
        return Err(StoreError::Parse(
            "late verifier dispatch was changed or superseded".into(),
        ));
    }
    let handoff_valid: i64 = conn.query_row(
        "SELECT COUNT(*) FROM verification_handoffs
         WHERE capability_id = ?1 AND issuer_agent_id = ?2
               AND verifier_agent_id = ?3 AND state = 'bound'
               AND consumed_at IS NULL",
        params![capability.id, capability.issuer_agent_id, verifier_agent_id],
        |row| row.get(0),
    )?;
    if capability.task_id != task_id
        || capability.verifier_agent_id.as_deref() != Some(verifier_agent_id)
        || capability.consumed_at.is_some()
        || capability.expires_at <= now
        || dispatch.task_id != task_id
        || (!late_current && dispatch.state != VerificationDispatchState::Claimed)
        || dispatch.verifier_agent_id.as_deref() != Some(verifier_agent_id)
        || dispatch.capability_id.as_deref() != Some(capability.id.as_str())
        || (!late_current && dispatch.deadline_at <= now)
        || handoff_valid != 1
    {
        return Err(StoreError::Parse(
            "verifier handoff is invalid, expired, consumed, or bound to another task/session"
                .to_string(),
        ));
    }
    if late_current && dispatch.state == VerificationDispatchState::TimedOut {
        conn.execute(
            "UPDATE verification_dispatches SET state='claimed' WHERE id=?1 AND state='timed_out'",
            [&dispatch.id],
        )?;
    }
    let changed = conn.execute(
        "UPDATE verification_capabilities
         SET consumed_at = ?2
         WHERE id = ?1 AND consumed_at IS NULL AND verifier_agent_id = ?3
               AND task_id = ?4 AND expires_at > ?2",
        params![
            capability.id,
            now.to_rfc3339(),
            verifier_agent_id,
            task_id
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verifier handoff was already consumed".to_string(),
        ));
    }
    let handoff_changed = conn.execute(
        "UPDATE verification_handoffs
         SET state = 'consumed', consumed_at = ?2
         WHERE capability_id = ?1 AND verifier_agent_id = ?3
               AND state = 'bound' AND consumed_at IS NULL",
        params![capability.id, now.to_rfc3339(), verifier_agent_id],
    )?;
    if handoff_changed != 1 {
        return Err(StoreError::Parse(
            "verifier handoff audit consumption raced".to_string(),
        ));
    }
    Ok(VerifierCapability {
        consumed_at: Some(now),
        ..capability
    })
}

/// Bind an issued capability to the distinct registered child session that
/// receives the task-verifier prompt.
pub fn bind_verifier_capability(
    cas_dir: &Path,
    token: &str,
    verifier_agent_id: &str,
) -> Result<VerifierCapability> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    let id = capability_id_from_token(token)?;
    let capability = load_capability_with_conn(&conn, id)?;
    let dispatch_id = capability.dispatch_id.as_deref().ok_or_else(|| {
        StoreError::Parse("legacy verifier capability has no proof boundary".to_string())
    })?;
    let dispatch = get_verification_dispatch_with_conn(&conn, dispatch_id)?;
    if capability.consumed_at.is_some()
        || capability.verifier_agent_id.is_some()
        || capability.expires_at <= Utc::now()
        || dispatch.state != VerificationDispatchState::Pending
        || dispatch.owner_agent_id != capability.issuer_agent_id
        || dispatch.deadline_at <= Utc::now()
        || !constant_time_eq(&capability.token_hash, &capability_token_hash(token))
        || verifier_agent_id == capability.issuer_agent_id
    {
        return Err(StoreError::Parse(
            "verifier capability cannot be bound".to_string(),
        ));
    }
    let bound_at = Utc::now();
    let changed = conn.execute(
        "UPDATE verification_capabilities
         SET verifier_agent_id = ?2, bound_at = ?3
         WHERE id = ?1 AND verifier_agent_id IS NULL AND consumed_at IS NULL
               AND expires_at > ?3",
        params![id, verifier_agent_id, bound_at.to_rfc3339()],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verifier capability binding raced or expired".to_string(),
        ));
    }
    load_capability_with_conn(&conn, id)
}

/// Validate and atomically consume one verifier capability in the caller's
/// verification transaction.
pub fn consume_verifier_capability_with_conn(
    conn: &Connection,
    token: &str,
    task_id: &str,
    verifier_agent_id: &str,
) -> Result<VerifierCapability> {
    let id = capability_id_from_token(token)?;
    let capability = load_capability_with_conn(conn, id)?;
    let dispatch_id = capability.dispatch_id.as_deref().ok_or_else(|| {
        StoreError::Parse("legacy verifier capability has no proof boundary".to_string())
    })?;
    let dispatch = get_verification_dispatch_with_conn(conn, dispatch_id)?;
    if capability.task_id != task_id
        || capability.verifier_agent_id.as_deref() != Some(verifier_agent_id)
        || capability.consumed_at.is_some()
        || capability.expires_at <= Utc::now()
        || dispatch.task_id != task_id
        || dispatch.state != VerificationDispatchState::Claimed
        || dispatch.verifier_agent_id.as_deref() != Some(verifier_agent_id)
        || dispatch.capability_id.as_deref() != Some(capability.id.as_str())
        || dispatch.deadline_at <= Utc::now()
        || !constant_time_eq(&capability.token_hash, &capability_token_hash(token))
    {
        return Err(StoreError::Parse(
            "verifier capability is invalid, expired, consumed, or bound to another task/session"
                .to_string(),
        ));
    }
    let consumed_at = Utc::now();
    let changed = conn.execute(
        "UPDATE verification_capabilities
         SET consumed_at = ?2
         WHERE id = ?1 AND consumed_at IS NULL AND verifier_agent_id = ?3
               AND task_id = ?4 AND expires_at > ?2",
        params![id, consumed_at.to_rfc3339(), verifier_agent_id, task_id],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "verifier capability was already consumed".to_string(),
        ));
    }
    Ok(VerifierCapability {
        consumed_at: Some(consumed_at),
        ..capability
    })
}

impl VerificationStore for SqliteVerificationStore {
    fn init(&self) -> Result<()> {
        // `VERIFICATION_SCHEMA` is a modern baseline. On a database whose
        // `verification_dispatches` table predates m230, its CREATE TABLE IF
        // NOT EXISTS is a no-op and cannot add `repository_proof`, although
        // every dispatch read selects it. Repair the shape before returning
        // from any store open (CLI, MCP, or direct caller), without claiming
        // the numbered migration's ledger row. The normal runner sees m230's
        // detection query succeed and records it. `ensure_column` makes
        // concurrent openers idempotent and race-safe.
        crate::shared_db::with_write_retry(|| {
            let conn = crate::shared_db::lock_connection(&self.conn)?;
            conn.execute_batch(VERIFICATION_SCHEMA)?;
            // Approval stamps use the existing event table in the verdict's
            // transaction, including stores opened without the task/event UI.
            conn.execute_batch(crate::event_store::EVENT_SCHEMA)?;
            crate::shared_db::ensure_column(
                &conn,
                "verification_issues",
                "triage",
                VERIFICATION_ISSUE_TRIAGE_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn, "verification_issues", "impact", VERIFICATION_ISSUE_IMPACT_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn,
                "verifications",
                "status_detail",
                VERIFICATION_STATUS_DETAIL_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn,
                "verifications",
                "duration_source",
                VERIFICATION_DURATION_SOURCE_STATEMENT,
            )?;
            // Repair pre-release rows too; released processes may keep this
            // same database open while this version rolls out.
            conn.execute(VERIFICATION_STATUS_NORMALIZE_STATEMENT, [])?;
            crate::shared_db::ensure_column(
                &conn,
                "verification_dispatches",
                "repository_proof",
                VERIFICATION_DISPATCH_REPOSITORY_PROOF_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn,
                "verification_dispatches",
                "reviewed_proof",
                VERIFICATION_DISPATCH_REVIEWED_PROOF_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn,
                "verification_dispatches",
                "owner_factory_session",
                VERIFICATION_DISPATCH_OWNER_FACTORY_SESSION_STATEMENT,
            )?;
            crate::shared_db::ensure_column(
                &conn,
                "verification_dispatches",
                "owner_machine_id",
                VERIFICATION_DISPATCH_OWNER_MACHINE_STATEMENT,
            )?;

            // Serve-first startup can open current store code against a legacy
            // primary/side table before m213 runs. SQLite cannot conditionally
            // create an index on a missing column, so add these bootstrap indexes
            // only when both additive columns already exist. The migration creates
            // them after upgrading legacy tables.
            let has_exact_boundary_columns = conn.query_row(
                "SELECT CASE WHEN
                    EXISTS (
                        SELECT 1 FROM pragma_table_info('verification_capabilities')
                        WHERE name = 'dispatch_id'
                    )
                    AND EXISTS (
                        SELECT 1 FROM pragma_table_info('verifications')
                        WHERE name = 'dispatch_id'
                    )
                 THEN 1 ELSE 0 END",
                [],
                |row| row.get::<_, i64>(0),
            )? == 1;
            if has_exact_boundary_columns {
                conn.execute_batch(
                    "CREATE INDEX IF NOT EXISTS idx_verification_capabilities_dispatch
                        ON verification_capabilities(dispatch_id);
                     CREATE INDEX IF NOT EXISTS idx_verifications_dispatch
                        ON verifications(dispatch_id, created_at DESC);",
                )?;
            }
            Ok(())
        })
    }

    fn generate_id(&self) -> Result<String> {
        use std::time::{SystemTime, UNIX_EPOCH};

        // The pre-cas-3bd4 implementation used `timestamp_millis & 0xffff`
        // (last 4 hex chars), which collides for any two calls landing
        // in the same millisecond — exactly what happens when a task
        // racks up a dispatch row and a skip row back-to-back during a
        // single close path. The collision triggers
        // `UNIQUE constraint failed: verifications.id` and silently
        // drops the newer row.
        //
        // Mix nanoseconds with a per-process random seed so rapid
        // successive calls produce distinct ids even inside the same
        // millisecond.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let rand: u32 = rand::random();
        // 8 hex chars from nanos + 4 from randomness = 48 bits of
        // collision surface, plenty for in-process use.
        Ok(format!(
            "ver-{:08x}{:04x}",
            (nanos as u64) & 0xffff_ffff,
            rand & 0xffff
        ))
    }

    fn add(&self, verification: &Verification) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let verification = sanitized_verification_for_write(verification);
        validate_verification_authority_with_conn(&conn, &verification, false)?;
        insert_verification_with_conn(&conn, &verification)
    }

    fn get(&self, id: &str) -> Result<Verification> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let mut verification = conn
            .query_row(
                "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                        dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                        duration_ms, created_at, status_detail, duration_source
                 FROM verifications WHERE id = ?1",
                params![id],
                Self::parse_verification,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => StoreError::NotFound(id.to_string()),
                _ => StoreError::Database(e),
            })?;

        verification.issues = SqliteVerificationStore::load_issues(&conn, id)?;

        Ok(verification)
    }

    fn update(&self, verification: &Verification) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let verification = sanitized_verification_for_write(verification);

        let existing = conn
            .query_row(
                "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                        dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                        duration_ms, created_at, status_detail, duration_source
                 FROM verifications WHERE id = ?1",
                params![verification.id],
                Self::parse_verification,
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(verification.id.clone()))?;
        if existing.task_id != verification.task_id
            || existing.agent_id != verification.agent_id
            || existing.verification_type != verification.verification_type
            || existing.provenance != verification.provenance
            || existing.capability_id != verification.capability_id
            || existing.dispatch_id != verification.dispatch_id
            || existing.issuer_agent_id != verification.issuer_agent_id
        {
            return Err(StoreError::Parse(
                "verification authority and identity fields are immutable".to_string(),
            ));
        }
        validate_verification_authority_with_conn(&conn, &verification, true)?;

        let files_reviewed_json = serde_json::to_string(&verification.files_reviewed)
            .unwrap_or_else(|_| "[]".to_string());

        let rows = conn.execute(
            "UPDATE verifications SET
             task_id = ?2, agent_id = ?3, verification_type = ?4, provenance = ?5,
             capability_id = ?6, dispatch_id = ?7, issuer_agent_id = ?8, status = ?9,
             confidence = ?10, summary = ?11, files_reviewed = ?12, duration_ms = ?13,
             created_at = ?14, status_detail = ?15, duration_source = ?16
             WHERE id = ?1",
            params![
                verification.id,
                verification.task_id,
                verification.agent_id,
                verification.verification_type.to_string(),
                verification.provenance.to_string(),
                verification.capability_id,
                verification.dispatch_id,
                verification.issuer_agent_id,
                verification.status.storage_status(),
                verification.confidence,
                verification.summary,
                files_reviewed_json,
                verification.duration_ms.map(|v| v as i64),
                verification.created_at.to_rfc3339(),
                verification.status.storage_detail(),
                verification.duration_source,
            ],
        )?;

        if rows == 0 {
            return Err(StoreError::NotFound(verification.id.clone()));
        }

        // Update issues
        self.save_issues(&conn, &verification)?;

        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        // Issues deleted via CASCADE
        let rows = conn.execute("DELETE FROM verifications WHERE id = ?1", params![id])?;

        if rows == 0 {
            return Err(StoreError::NotFound(id.to_string()));
        }

        Ok(())
    }

    fn get_for_task(&self, task_id: &str) -> Result<Vec<Verification>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let mut stmt = conn.prepare_cached(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications WHERE task_id = ?1
             ORDER BY created_at DESC",
        )?;

        let mut verifications: Vec<Verification> = stmt
            .query_map(params![task_id], Self::parse_verification)?
            .filter_map(|r| r.ok())
            .collect();

        self.attach_issues_batch(&conn, &mut verifications)?;

        Ok(verifications)
    }

    fn get_latest_for_task(&self, task_id: &str) -> Result<Option<Verification>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let verification = conn
            .query_row(
                "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                        dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                        duration_ms, created_at, status_detail, duration_source
                 FROM verifications WHERE task_id = ?1
                 ORDER BY created_at DESC LIMIT 1",
                params![task_id],
                Self::parse_verification,
            )
            .optional()
            .map_err(StoreError::Database)?;

        match verification {
            Some(mut v) => {
                v.issues = SqliteVerificationStore::load_issues(&conn, &v.id)?;
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    fn get_latest_for_task_by_type(
        &self,
        task_id: &str,
        verification_type: VerificationType,
    ) -> Result<Option<Verification>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let verification = conn
            .query_row(
                "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                        dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                        duration_ms, created_at, status_detail, duration_source
                 FROM verifications WHERE task_id = ?1 AND verification_type = ?2
                 ORDER BY created_at DESC LIMIT 1",
                params![task_id, verification_type.to_string()],
                Self::parse_verification,
            )
            .optional()
            .map_err(StoreError::Database)?;

        match verification {
            Some(mut v) => {
                v.issues = SqliteVerificationStore::load_issues(&conn, &v.id)?;
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    fn list_recent(&self, limit: usize) -> Result<Vec<Verification>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let mut stmt = conn.prepare_cached(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications ORDER BY created_at DESC LIMIT ?1",
        )?;

        let mut verifications: Vec<Verification> = stmt
            .query_map(params![limit as i32], Self::parse_verification)?
            .filter_map(|r| r.ok())
            .collect();

        self.attach_issues_batch(&conn, &mut verifications)?;

        Ok(verifications)
    }

    fn list_by_status(&self, status: VerificationStatus) -> Result<Vec<Verification>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;

        let mut stmt = conn.prepare_cached(
            "SELECT id, task_id, agent_id, verification_type, provenance, capability_id,
                    dispatch_id, issuer_agent_id, status, confidence, summary, files_reviewed,
                    duration_ms, created_at, status_detail, duration_source
             FROM verifications WHERE (CASE
                 WHEN status = 'error' AND status_detail IN ('pending', 'supervisor_call') THEN status_detail
                 WHEN status IN ('approved', 'rejected', 'skipped', 'pending', 'supervisor_call') THEN status
                 ELSE 'error' END) = ?1
             ORDER BY created_at DESC",
        )?;

        let mut verifications: Vec<Verification> = stmt
            .query_map(params![status.to_string()], Self::parse_verification)?
            .filter_map(|r| r.ok())
            .collect();

        self.attach_issues_batch(&conn, &mut verifications)?;

        Ok(verifications)
    }

    fn prune(&self, older_than_days: i64) -> Result<usize> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let cutoff = (Utc::now() - chrono::Duration::days(older_than_days)).to_rfc3339();

        // Issues are deleted via CASCADE
        let rows = conn.execute(
            "DELETE FROM verifications WHERE created_at < ?",
            params![cutoff],
        )?;

        Ok(rows)
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }
}

// The bearer exists only in this value on its way to the verifier child; a
// derived Debug would put it in any log line that formats the issue result.
impl fmt::Debug for IssuedVerifierCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedVerifierCapability")
            .field("capability", &self.capability)
            .field("token", &"[redacted]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use crate::verification_store::*;
    use crate::{SqliteTaskStore, TaskStore};
    use tempfile::TempDir;

    fn create_test_store() -> (SqliteVerificationStore, TempDir) {
        let dir = TempDir::new().unwrap();
        let store = SqliteVerificationStore::open(dir.path()).unwrap();
        (store, dir)
    }

    #[test]
    fn automatic_premerge_repair_is_atomic_and_dispatch_bound_cas_ed08() {
        use crate::{AgentStore, SqliteAgentStore};
        let dir = TempDir::new().unwrap();
        let agents = SqliteAgentStore::open(dir.path()).unwrap();
        agents.init().unwrap();
        let owner = Agent::new_with_role("owner".into(), "supervisor".into(), AgentRole::Supervisor);
        agents.register(&owner).unwrap();
        let tasks = SqliteTaskStore::open(dir.path()).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("repair".into(), "Repair".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task.deliverables.parked_branch = Some("factory/worker".into());
        tasks.add(&task).unwrap();
        let dispatch = create_verification_dispatch(dir.path(), &task.id, "worker", "owner",
            Utc::now() + Duration::minutes(10)).unwrap();
        let mut verdict = Verification::new("rejected".into(), task.id.clone());
        verdict.status = VerificationStatus::Rejected;
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some(owner.id.clone());
        verdict.issuer_agent_id = Some(owner.id.clone());
        verdict.dispatch_id = Some(dispatch.id.clone());
        let record = |verdict: &Verification, dispatch: &VerificationDispatch| {
            let mut connection = rusqlite::Connection::open(dir.path().join("cas.db")).unwrap();
            let transaction = connection.transaction().unwrap();
            add_verification_with_conn(&transaction, verdict).unwrap();
            assert!(resolve_verification_dispatch_with_conn(&transaction, &dispatch.id, &owner.id, None, true).unwrap().is_some());
            transaction.commit().unwrap();
        };
        record(&verdict, &dispatch);
        let grant = |owner: &str, id: &str, anchor: &str| auto_return_premerge_rejection(
            dir.path(), &task.id, owner, "evidence repair", id, anchor).unwrap();
        for (owner, id, anchor) in [("foreign", dispatch.id.as_str(), "a".repeat(40)),
            ("owner", "superseded", "a".repeat(40)), ("owner", dispatch.id.as_str(), "b".repeat(40))] {
            assert!(grant(owner, id, &anchor).is_none());
            assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let jobs: Vec<_> = (0..2).map(|_| {
            let barrier = barrier.clone();
            let root = dir.path().to_path_buf();
            let task_id = task.id.clone();
            let dispatch_id = dispatch.id.clone();
            std::thread::spawn(move || {
                barrier.wait();
                auto_return_premerge_rejection(&root, &task_id, "owner", "evidence repair",
                    &dispatch_id, &"a".repeat(40)).unwrap().is_some()
            })
        }).collect();
        assert_eq!(jobs.into_iter().map(|job| job.join().unwrap()).filter(|granted| *granted).count(), 1);
        let mut returned = tasks.get(&task.id).unwrap();
        let receipt = returned.deliverables.premerge_repair.clone().unwrap();
        assert_eq!(returned.status, TaskStatus::Open);
        assert_eq!(returned.assignee, task.assignee);
        assert_eq!(receipt.repair_cycle, returned.deliverables.delivery_cycle);
        assert_eq!(get_verification_dispatch(dir.path(), &dispatch.id).unwrap().state, VerificationDispatchState::Invalidated);
        assert!(grant("owner", &dispatch.id, &"a".repeat(40)).is_none());
        // A new corrected dispatch still has the same consumed budget.
        returned.status = TaskStatus::AwaitingMerge;
        returned.deliverables.factory_branch_anchor = Some("b".repeat(40));
        tasks.update(&returned).unwrap();
        let next = create_verification_dispatch(dir.path(), &task.id, "worker", "owner",
            Utc::now() + Duration::minutes(10)).unwrap();
        let cas_types::ClaimResult::Success(existing) = agents.try_claim(&task.id, &owner.id, 600, None).unwrap() else {
            panic!("expected a lease before the second rejection");
        };
        verdict.id = "next".into();
        verdict.dispatch_id = Some(next.id.clone());
        record(&verdict, &next);
        assert_eq!(agents.preview_task_claim(&task.id, &owner.id).unwrap(), None);
        assert!(matches!(agents.try_claim(&task.id, &owner.id, 600, None).unwrap(),
            cas_types::ClaimResult::AlreadyClaimed { held_by, .. } if held_by == owner.id));
        assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, existing.epoch);
        agents.release_lease(&task.id, &owner.id).unwrap();
        let history = agents.get_lease_history(&task.id, None).unwrap().len();
        assert_eq!(agents.preview_task_claim(&task.id, &owner.id).unwrap(), None);
        assert!(matches!(agents.try_claim(&task.id, &owner.id, 600, None).unwrap(),
            cas_types::ClaimResult::Success(_)));
        assert!(agents.get_lease_history(&task.id, None).unwrap().len() > history);
        assert!(agents.get_lease(&task.id).unwrap().is_some());
        assert!(grant("owner", &next.id, &"b".repeat(40)).is_none());
        assert_eq!(tasks.get(&task.id).unwrap().deliverables.premerge_repair, Some(receipt));
        request_changes_for_parked_delivery(dir.path(), &task.id, "owner", "new scope").unwrap();
        let current = tasks.get(&task.id).unwrap();
        assert!(current.deliverables.delivery_cycle > current.deliverables.premerge_repair.unwrap().repair_cycle);
    }

    #[test]
    fn retired_owner_adoption_fences_handoff_and_verifier_incarnations_cas_32c2() {
        use crate::{AgentStore, SqliteAgentStore};
        for case in ["pending", "unclaimed", "foreign", "stale-epoch", "revived", "raced-successor-session",
            "live-child", "dead-child", "missing-child", "raced-child", "unexpired-child",
            "timedout-live-child", "timedout-dead-child", "terminal-task", "superseded"]
        {
            let (_store, dir) = create_test_store();
            let agents = SqliteAgentStore::open(dir.path()).unwrap();
            agents.init().unwrap();
            let tasks = SqliteTaskStore::open(dir.path()).unwrap();
            tasks.init().unwrap();
            let mut task = Task::new("cas-32c2-scope".into(), "Retired verifier owner".into());
            task.status = TaskStatus::AwaitingMerge;
            tasks.add(&task).unwrap();
            let mut old = Agent::new_with_role("owner-a".into(), "old".into(), AgentRole::Supervisor);
            old.machine_id = Some(Agent::get_or_generate_machine_id());
            old.factory_session = Some("old-factory".into());
            agents.register(&old).unwrap();
            let start = Utc::now();
            let dispatch = create_verification_dispatch_bound(dir.path(), &task.id, &old.id, &old.id,
                &VerificationProofBoundary::task(), start + Duration::minutes(10), false).unwrap();
            let claimed = case.ends_with("child");
            let mut child = Agent::new_sub_agent("old-child".into(), "task-verifier".into(), old.id.clone());
            child.machine_id = old.machine_id.clone();
            child.pid = Some(std::process::id());
            if claimed {
                issue_server_verifier_handoff(dir.path(), &task.id, &dispatch.id, &old.id, "old-attempt").unwrap();
                bind_server_verifier_handoff_and_register_child(dir.path(), &old.id, &child).unwrap();
            }
            agents.unregister(&old.id).unwrap();
            let mut next = Agent::new_with_role("owner-b".into(), "new".into(), AgentRole::Supervisor);
            next.machine_id = if case == "foreign" { Some("another-host".into()) } else { old.machine_id.clone() };
            next.factory_session = Some("new-factory".into());
            agents.register(&next).unwrap();
            if case != "unclaimed" { agents.claim_supervisor_handoffs(&next).unwrap(); }
            if case == "stale-epoch" {
                next.registered_at += Duration::seconds(1);
                agents.update(&next).unwrap();
            }
            if case == "revived" { agents.register(&old).unwrap(); }
            if case == "raced-successor-session" {
                let mut raced = next.clone();
                raced.factory_session = Some("raced-factory".into());
                agents.update(&raced).unwrap();
            }
            let dead = if matches!(case, "dead-child" | "raced-child" | "timedout-dead-child") {
                child.status = AgentStatus::Shutdown;
                agents.update(&child).unwrap();
                let snapshot = child.clone();
                if case == "raced-child" {
                    child.pid_starttime = Some(123);
                    agents.update(&child).unwrap();
                }
                Some(snapshot)
            } else { None };
            if case == "missing-child" { agents.unregister(&child.id).unwrap(); }
            if case.starts_with("timedout-") {
                timeout_verification_dispatch(dir.path(), &task.id, start + Duration::minutes(11)).unwrap().unwrap();
            }
            if case == "terminal-task" { task.status = TaskStatus::Closed; tasks.update(&task).unwrap(); }
            if case == "superseded" {
                // A newer dispatch can only exist once the old one has expired.
                timeout_verification_dispatch(dir.path(), &task.id, start + Duration::minutes(11)).unwrap();
                create_verification_dispatch_bound(dir.path(), &task.id, &next.id, &next.id,
                    &VerificationProofBoundary::task(), start + Duration::minutes(10), true).unwrap();
            }
            let before = get_verification_dispatch(dir.path(), &dispatch.id).unwrap();
            let now = if case == "unexpired-child" { start } else { start + Duration::minutes(11) };
            let result = adopt_retired_verification_dispatch(dir.path(), &dispatch.id, &next, dead.as_ref(), now);
            if matches!(case, "pending" | "dead-child" | "missing-child" | "timedout-dead-child") {
                let after = result.unwrap_or_else(|e| panic!("{case}: {e}"));
                assert_eq!(after.owner_agent_id, next.id, "{case}");
                assert_eq!((before.owner_factory_session.as_deref(), after.owner_factory_session.as_deref(), &after.owner_machine_id),
                    (Some("old-factory"), Some("new-factory"), &next.machine_id), "{case}: adoption rebinds the recorded owner");
                assert_eq!(after.requester_agent_id, old.id, "{case}");
                assert_eq!(after.repository, before.repository, "{case}");
                assert_eq!(after.state, VerificationDispatchState::Pending, "{case}");
                assert!(after.verifier_agent_id.is_none() && after.capability_id.is_none());
                assert!(after.deadline_at > now);
                if let Some(capability) = before.capability_id {
                    let conn = Connection::open(dir.path().join("cas.db")).unwrap();
                    let consumed: Option<String> = conn.query_row(
                        "SELECT consumed_at FROM verification_capabilities WHERE id=?1", [&capability], |r| r.get(0)).unwrap();
                    assert!(consumed.is_some());
                }
            } else {
                assert!(result.is_err() || case == "revived", "{case}");
                assert_eq!(serde_json::to_value(get_verification_dispatch(dir.path(), &dispatch.id).unwrap()).unwrap(),
                    serde_json::to_value(before).unwrap(), "{case}");
            }
        }
    }

    #[test]
    fn open_artifact_scope_repair_keeps_status_and_revision_guards_cas_3ff6() {
        for (reviewed, raced) in [(true, false), (false, false), (true, true)] {
            let dir = TempDir::new().unwrap();
            let store = SqliteTaskStore::open(dir.path()).unwrap();
            store.init().unwrap();
            let mut task = Task::new("cas-8156".into(), "Artifact design".into());
            task.execution_note = Some("no-code".into());
            task.external_ref = Some("artifact:art-current-design".into());
            task.deliverables.work_target_cleared = reviewed;
            task.deliverables.factory_branch_anchor = Some("a".repeat(40));
            store.add(&task).unwrap();
            let mut corrected = store.get(&task.id).unwrap();
            let expected = corrected.updated_at;
            corrected.deliverables.factory_branch_anchor = None;
            corrected.deliverables.work_target_cleared = true;
            corrected.updated_at = Utc::now();
            if raced {
                let mut newer = store.get(&task.id).unwrap();
                newer.title = "Concurrent update".into();
                store.update(&newer).unwrap();
            }
            let result = correct_parked_delivery_proof_scope(
                dir.path(), &corrected, expected, "supervisor", "Retire measured documentation source",
            );
            assert_eq!(result.is_ok(), reviewed && !raced, "{result:?}");
            let saved = store.get(&task.id).unwrap();
            assert_eq!(saved.status, TaskStatus::Open);
            assert_eq!(saved.deliverables.factory_branch_anchor.is_none(), reviewed && !raced);
        }
    }

    #[test]
    fn exact_sha_observation_allows_proof_targets_correction_with_unmerged_delivery() {
        let dir = TempDir::new().unwrap();
        let task_store = SqliteTaskStore::open(dir.path()).unwrap();
        task_store.init().unwrap();
        let mut task = Task::new("cas-exact-merge".into(), "Exact SHA merge".into());
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:example".into(),
            target_branch: "epic/target".into(),
        });
        task_store.add(&task).unwrap();
        let expected_updated_at = task.updated_at;
        task.status = TaskStatus::Open;
        task.proof_targets.push("cas --lib close_ops".into());
        task.updated_at = Utc::now();

        assert!(correct_parked_delivery_proof_targets(
            dir.path(), &task, expected_updated_at, "supervisor", "widen proof"
        ).is_err());
        let receipt = crate::build_worker_completion_receipt(
            &cas_types::WorkerCompletionReceiptInput {
                task_id: task.id.clone(),
                worker_agent_id: "worker".into(),
                repo_selector: "project:example".into(),
                source_branch: "factory/worker".into(),
                commit_sha: "1111111111111111111111111111111111111111".into(),
                merge_base_sha: "0000000000000000000000000000000000000000".into(),
                target_branch: "epic/target".into(),
                target_sha: "2222222222222222222222222222222222222222".into(),
                proof_reference: "worker proof".into(),
                scope_summary: "exact SHA merge".into(),
                artifact_path: None,
            },
            "worker",
            Utc::now(),
        );
        crate::create_worker_delivery(
            dir.path(), &receipt, WorkerDeliveryState::AwaitingMerge, "worker"
        ).unwrap();
        crate::record_observed_delivery_merge(
            dir.path(), &task.id, "commit:1111111111111111111111111111111111111111",
            "epic/other", "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222", "supervisor",
        ).unwrap();
        assert!(correct_parked_delivery_proof_targets(
            dir.path(), &task, expected_updated_at, "supervisor", "widen proof"
        ).is_err(), "an observation on a different WorkTarget cannot authorize correction");
        crate::record_observed_delivery_merge(
            dir.path(),
            &task.id,
            "commit:1111111111111111111111111111111111111111",
            "epic/target",
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222",
            "supervisor",
        ).unwrap();
        correct_parked_delivery_proof_targets(
            dir.path(), &task, expected_updated_at, "supervisor", "widen proof"
        ).expect("authenticated exact-SHA observation must permit correction");
        assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::Open);
    }

    mod fixtures;
    use fixtures::create_pre_m230_dispatch_store;

    #[test]
    fn open_self_heals_pre_m230_dispatches_before_the_first_dispatch_query() {
        let dir = TempDir::new().unwrap();
        create_pre_m230_dispatch_store(dir.path());

        // This reproduces the close/verification failure shape: the first
        // typed dispatch read selects repository_proof from a pre-m230 table.
        let dispatch = get_latest_verification_dispatch(dir.path(), "cas-pre-m230")
            .expect("store open must repair the m230 column before querying")
            .expect("legacy dispatch remains readable");
        assert_eq!(dispatch.id, "vdispatch-pre-m230");
        assert_eq!(dispatch.repository, None);

        // A second open is the idempotency check; m230's normal migration
        // runner remains responsible for recording its ledger row later.
        let reopened = SqliteVerificationStore::open(dir.path())
            .expect("reopening an already repaired store must be a no-op");
        drop(reopened);
        let conn = Connection::open(dir.path().join("cas.db")).expect("upgraded fixture db");
        assert!(crate::shared_db::column_exists(
            &conn,
            "verification_dispatches",
            "repository_proof"
        ));
    }

    #[test]
    fn test_add_and_get_verification() {
        let (store, _dir) = create_test_store();

        let verification = Verification::approved(
            "ver-test".to_string(),
            "cas-1234".to_string(),
            "All checks passed".to_string(),
        );

        store.add(&verification).unwrap();

        let retrieved = store.get("ver-test").unwrap();
        assert_eq!(retrieved.id, "ver-test");
        assert_eq!(retrieved.task_id, "cas-1234");
        assert!(retrieved.is_approved());
        assert_eq!(retrieved.summary, "All checks passed");
    }

    #[test]
    fn test_verification_with_issues() {
        let (store, _dir) = create_test_store();

        let mut issues = vec![
            VerificationIssue::blocking(
                "src/main.rs".to_string(),
                Some(42),
                "todo_comment".to_string(),
                "// TODO: implement".to_string(),
                "TODO comment found".to_string(),
                Some("Implement the function".to_string()),
            ),
            VerificationIssue::warning(
                "src/lib.rs".to_string(),
                "hardcoded_value".to_string(),
                "Magic number detected".to_string(),
            ),
        ];

        issues[0].triage = cas_types::FindingTriage {
            severity: cas_types::FindingSeverity::Money,
            reach: cas_types::FindingReach::Main,
            journey: Some("save".into()),
            repro: Some("Saving an idea charged twice".into()),
            ..Default::default()
        };
        let expected = issues[0].triage.clone();
        issues[0].impact = Some(cas_types::ReviewImpact::Correctness);
        issues[1].impact = Some(cas_types::ReviewImpact::Improvement);
        let verification = Verification::rejected(
            "ver-test".to_string(),
            "cas-1234".to_string(),
            "Found incomplete work".to_string(),
            issues,
        );

        store.add(&verification).unwrap();

        let retrieved = store.get("ver-test").unwrap();
        assert!(retrieved.is_rejected());
        assert_eq!(retrieved.issues.len(), 2);
        assert_eq!(retrieved.blocking_count(), 1);
        assert_eq!(retrieved.warning_count(), 1);

        let first_issue = &retrieved.issues[0];
        assert_eq!(first_issue.file, "src/main.rs");
        assert_eq!(first_issue.line, Some(42));
        assert!(first_issue.is_blocking());
        assert_eq!(first_issue.triage, expected, "single reads retain finding reach");
        assert_eq!(first_issue.impact, Some(cas_types::ReviewImpact::Correctness));
        let batch = store.get_for_task("cas-1234").unwrap();
        assert_eq!(batch[0].issues[0].triage, expected, "batch reads retain finding reach");
        assert_eq!(batch[0].issues[1].impact, Some(cas_types::ReviewImpact::Improvement));
        store.update(&retrieved).unwrap();
        assert_eq!(store.get("ver-test").unwrap().issues[1].impact, Some(cas_types::ReviewImpact::Improvement));
    }

    #[test]
    fn test_update_verification() {
        let (store, _dir) = create_test_store();

        let mut verification = Verification::new("ver-test".to_string(), "cas-1234".to_string());
        store.add(&verification).unwrap();

        // Update with new status and issues
        verification.status = VerificationStatus::Rejected;
        verification.set_duration(1500);
        verification.duration_source = Some("explicit".into());
        verification.summary = "Found issues".to_string();
        verification.issues.push(VerificationIssue::new(
            "src/api.rs".to_string(),
            "stub".to_string(),
            "Stub implementation".to_string(),
        ));

        store.update(&verification).unwrap();

        let retrieved = store.get("ver-test").unwrap();
        assert!(retrieved.is_rejected());
        assert_eq!(retrieved.issues.len(), 1);
        assert_eq!(retrieved.duration_ms, Some(1500));
        assert_eq!(retrieved.duration_source.as_deref(), Some("explicit"));
    }

    #[test]
    fn test_get_for_task() {
        let (store, _dir) = create_test_store();

        // Add multiple verifications for same task
        for i in 0..3 {
            let verification = Verification::approved(
                format!("ver-{i}"),
                "cas-1234".to_string(),
                format!("Attempt {i}"),
            );
            store.add(&verification).unwrap();
        }

        // Add one for different task
        let other = Verification::approved(
            "ver-other".to_string(),
            "cas-5678".to_string(),
            "Other task".to_string(),
        );
        store.add(&other).unwrap();

        let task_verifications = store.get_for_task("cas-1234").unwrap();
        assert_eq!(task_verifications.len(), 3);
    }

    #[test]
    fn test_get_latest_for_task() {
        let (store, _dir) = create_test_store();

        // No verifications initially
        let latest = store.get_latest_for_task("cas-1234").unwrap();
        assert!(latest.is_none());

        // Add verifications
        let v1 = Verification::rejected(
            "ver-1".to_string(),
            "cas-1234".to_string(),
            "First attempt".to_string(),
            vec![],
        );
        store.add(&v1).unwrap();

        let v2 = Verification::approved(
            "ver-2".to_string(),
            "cas-1234".to_string(),
            "Second attempt".to_string(),
        );
        store.add(&v2).unwrap();

        let latest = store.get_latest_for_task("cas-1234").unwrap();
        assert!(latest.is_some());
        assert_eq!(latest.unwrap().id, "ver-2");
    }

    #[test]
    fn test_get_latest_for_task_by_type() {
        let (store, _dir) = create_test_store();

        // No verifications initially
        let latest = store
            .get_latest_for_task_by_type("cas-1234", VerificationType::Task)
            .unwrap();
        assert!(latest.is_none());

        let latest = store
            .get_latest_for_task_by_type("cas-1234", VerificationType::Epic)
            .unwrap();
        assert!(latest.is_none());

        // Add a task-type verification
        let mut v1 = Verification::approved(
            "ver-task-1".to_string(),
            "cas-1234".to_string(),
            "Task verification".to_string(),
        );
        v1.verification_type = VerificationType::Task;
        store.add(&v1).unwrap();

        // Add an epic-type verification
        let mut v2 = Verification::rejected(
            "ver-epic-1".to_string(),
            "cas-1234".to_string(),
            "Epic verification".to_string(),
            vec![],
        );
        v2.verification_type = VerificationType::Epic;
        store.add(&v2).unwrap();

        // Add another task-type verification (newer)
        let mut v3 = Verification::approved(
            "ver-task-2".to_string(),
            "cas-1234".to_string(),
            "Second task verification".to_string(),
        );
        v3.verification_type = VerificationType::Task;
        store.add(&v3).unwrap();

        // Get latest task verification - should be v3
        let latest_task = store
            .get_latest_for_task_by_type("cas-1234", VerificationType::Task)
            .unwrap();
        assert!(latest_task.is_some());
        assert_eq!(latest_task.unwrap().id, "ver-task-2");

        // Get latest epic verification - should be v2
        let latest_epic = store
            .get_latest_for_task_by_type("cas-1234", VerificationType::Epic)
            .unwrap();
        assert!(latest_epic.is_some());
        assert_eq!(latest_epic.unwrap().id, "ver-epic-1");

        // Different task has no verifications
        let latest_other = store
            .get_latest_for_task_by_type("cas-5678", VerificationType::Task)
            .unwrap();
        assert!(latest_other.is_none());
    }

    #[test]
    fn rollout_statuses_keep_legacy_storage_and_round_trip() {
        let (store, dir) = create_test_store();
        let conn = Connection::open(dir.path().join("cas.db")).unwrap();
        for status in [
            VerificationStatus::Pending,
            VerificationStatus::SupervisorCall,
        ] {
            let mut verification = Verification::error(
                format!("ver-{status}"),
                "cas-rollout".into(),
                "Waiting for a decision".into(),
            );
            verification.status = status;
            store.add(&verification).unwrap();
            // The persisted and synced legacy status is a safe non-approval.
            let stored: String = conn
                .query_row(
                    "SELECT status FROM verifications WHERE id=?1",
                    [&verification.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                stored, "error",
                "released binaries must never see a new enum value"
            );
            let wire = serde_json::to_value(&verification).unwrap();
            assert_eq!(wire["status"], "error");
            assert_eq!(
                serde_json::from_value::<Verification>(wire).unwrap().status,
                status
            );
            assert_eq!(store.get(&verification.id).unwrap().status, status);
            assert_eq!(store.list_by_status(status).unwrap().len(), 1);
            assert!(
                store
                    .list_by_status(VerificationStatus::Error)
                    .unwrap()
                    .is_empty()
            );

            // A terminal result from an old writer must supersede stale detail.
            conn.execute(
                "UPDATE verifications SET status='approved' WHERE id=?1",
                [&verification.id],
            )
            .unwrap();
            assert_eq!(
                store.get(&verification.id).unwrap().status,
                VerificationStatus::Approved
            );
            verification.status = VerificationStatus::Rejected;
            store.update(&verification).unwrap();
            assert_eq!(
                store.get(&verification.id).unwrap().status,
                VerificationStatus::Rejected
            );

            // Upgrade rows already written by the pre-release implementation.
            conn.execute(
                "UPDATE verifications SET status=?2 WHERE id=?1",
                params![verification.id, status.to_string()],
            )
            .unwrap();
        }
        conn.execute_batch("ALTER TABLE verifications DROP COLUMN status_detail")
            .unwrap();
        let reopened = SqliteVerificationStore::open(dir.path()).unwrap();
        for status in [
            VerificationStatus::Pending,
            VerificationStatus::SupervisorCall,
        ] {
            let id = format!("ver-{status}");
            assert_eq!(reopened.get(&id).unwrap().status, status);
            assert_eq!(
                conn.query_row(
                    "SELECT status FROM verifications WHERE id=?1",
                    [id],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
                "error"
            );
        }
    }

    #[test]
    fn test_list_by_status() {
        let (store, _dir) = create_test_store();

        let approved = Verification::approved(
            "ver-approved".to_string(),
            "cas-1".to_string(),
            "Good".to_string(),
        );
        store.add(&approved).unwrap();

        let rejected = Verification::rejected(
            "ver-rejected".to_string(),
            "cas-2".to_string(),
            "Bad".to_string(),
            vec![],
        );
        store.add(&rejected).unwrap();

        let approved_list = store.list_by_status(VerificationStatus::Approved).unwrap();
        assert_eq!(approved_list.len(), 1);
        assert_eq!(approved_list[0].id, "ver-approved");

        let rejected_list = store.list_by_status(VerificationStatus::Rejected).unwrap();
        assert_eq!(rejected_list.len(), 1);
        assert_eq!(rejected_list[0].id, "ver-rejected");
    }

    #[test]
    fn test_delete_verification() {
        let (store, _dir) = create_test_store();

        let verification = Verification::approved(
            "ver-test".to_string(),
            "cas-1234".to_string(),
            "Good".to_string(),
        );
        store.add(&verification).unwrap();

        store.delete("ver-test").unwrap();

        let result = store.get("ver-test");
        assert!(result.is_err());
    }

    #[test]
    fn test_generate_id() {
        let (store, _dir) = create_test_store();

        let id = store.generate_id().unwrap();
        assert!(id.starts_with("ver-"));
        assert!(id.len() > 4);
    }

    #[test]
    fn test_list_recent() {
        let (store, _dir) = create_test_store();

        for i in 0..5 {
            let verification =
                Verification::approved(format!("ver-{i}"), format!("cas-{i}"), format!("Task {i}"));
            store.add(&verification).unwrap();
        }

        let recent = store.list_recent(3).unwrap();
        assert_eq!(recent.len(), 3);
    }

    #[test]
    fn test_files_reviewed_persistence() {
        let (store, _dir) = create_test_store();

        let mut verification = Verification::approved(
            "ver-test".to_string(),
            "cas-1234".to_string(),
            "Done".to_string(),
        );
        verification.add_file_reviewed("src/main.rs".to_string());
        verification.add_file_reviewed("src/lib.rs".to_string());
        verification.add_file_reviewed("tests/test.rs".to_string());

        store.add(&verification).unwrap();

        let retrieved = store.get("ver-test").unwrap();
        assert_eq!(retrieved.files_reviewed.len(), 3);
        assert!(
            retrieved
                .files_reviewed
                .contains(&"src/main.rs".to_string())
        );
    }

    #[test]
    fn test_verification_with_confidence() {
        let (store, _dir) = create_test_store();

        let mut verification = Verification::approved(
            "ver-test".to_string(),
            "cas-1234".to_string(),
            "High confidence".to_string(),
        );
        verification.set_confidence(0.95);

        store.add(&verification).unwrap();

        let retrieved = store.get("ver-test").unwrap();
        assert_eq!(retrieved.confidence, Some(0.95));
    }

    #[test]
    fn verifier_capability_is_hashed_scoped_bound_expiring_and_one_time() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-cap-a",
            "owner-agent",
            "owner-agent",
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        let issued =
            issue_verifier_capability(dir.path(), "cas-cap-a", "owner-agent").expect("issue");

        assert!(
            bind_verifier_capability(dir.path(), &issued.token, "owner-agent").is_err(),
            "issuer/owner must never bind its own capability"
        );
        let bound =
            bind_verifier_capability(dir.path(), &issued.token, "verifier-child").expect("bind");
        assert_eq!(bound.verifier_agent_id.as_deref(), Some("verifier-child"));
        claim_verification_dispatch_bound(
            dir.path(),
            &dispatch.id,
            "owner-agent",
            "verifier-child",
            &issued.capability.id,
        )
        .expect("claim exact dispatch");

        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        assert!(
            consume_verifier_capability_with_conn(
                &conn,
                &issued.token,
                "cas-cap-b",
                "verifier-child"
            )
            .is_err(),
            "wrong-task capability use must fail"
        );
        assert!(
            consume_verifier_capability_with_conn(&conn, &issued.token, "cas-cap-a", "owner-agent")
                .is_err(),
            "stolen-token use from the owner session must fail"
        );
        consume_verifier_capability_with_conn(&conn, &issued.token, "cas-cap-a", "verifier-child")
            .expect("first correct consumption");
        assert!(
            consume_verifier_capability_with_conn(
                &conn,
                &issued.token,
                "cas-cap-a",
                "verifier-child"
            )
            .is_err(),
            "replayed capability must fail"
        );

        let persisted: String = conn
            .query_row(
                "SELECT id || task_id || issuer_agent_id ||
                        COALESCE(verifier_agent_id, '') || token_hash ||
                        issued_at || expires_at || COALESCE(bound_at, '') ||
                        COALESCE(consumed_at, '')
                 FROM verification_capabilities WHERE id = ?1",
                params![issued.capability.id],
                |row| row.get(0),
            )
            .expect("persisted capability");
        assert!(
            !persisted.contains(&issued.token),
            "raw verifier bearer must never be persisted"
        );
        assert!(
            persisted.contains(&capability_token_hash(&issued.token)),
            "only the domain-separated capability digest should persist"
        );
        resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "verifier-child",
            Some(&issued.capability.id),
            false,
        )
        .expect("resolve consumed capability dispatch");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .expect("checkpoint capability writes");
        for suffix in ["", "-wal", "-shm"] {
            let path = dir.path().join(format!("cas.db{suffix}"));
            if let Ok(bytes) = std::fs::read(path) {
                assert!(
                    !bytes
                        .windows(issued.token.len())
                        .any(|window| window == issued.token.as_bytes()),
                    "raw capability must not appear in any SQLite payload"
                );
            }
        }

        create_verification_dispatch(
            dir.path(),
            "cas-cap-expired",
            "owner-agent",
            "owner-agent",
            Utc::now() + Duration::minutes(10),
        )
        .expect("expired test dispatch");
        let expired =
            issue_verifier_capability(dir.path(), "cas-cap-expired", "owner-agent").expect("issue");
        conn.execute(
            "UPDATE verification_capabilities SET expires_at = ?2 WHERE id = ?1",
            params![
                expired.capability.id,
                (Utc::now() - Duration::minutes(1)).to_rfc3339()
            ],
        )
        .expect("expire capability");
        assert!(
            bind_verifier_capability(dir.path(), &expired.token, "expired-child").is_err(),
            "expired capability must fail before binding"
        );
    }

    #[test]
    fn server_handoff_is_unique_parent_bound_exact_and_secret_free() {
        let (_store, dir) = create_test_store();
        let sentinel = b"CAS_SENTINEL_RAW_VERIFIER_CREDENTIAL_6939";
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-handoff-a",
            "parent-agent",
            "parent-agent",
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        let handoff = issue_server_verifier_handoff_with_secret(
            dir.path(),
            "cas-handoff-a",
            &dispatch.id,
            "parent-agent",
            "tool-use-a",
            sentinel,
        )
        .expect("sealed handoff");
        assert!(handoff.id.starts_with(SERVER_HANDOFF_ID_PREFIX));
        assert!(handoff.expires_at > dispatch.deadline_at,
            "official credential TTL must outlive the shorter dispatch work deadline");
        assert_eq!(handoff.expires_at, handoff.issued_at + Duration::minutes(VERIFIER_CAPABILITY_TTL_MINUTES));
        assert!(
            !serde_json::to_string(&handoff)
                .expect("serialize")
                .contains(std::str::from_utf8(sentinel).unwrap()),
            "typed handoff must never serialize raw entropy"
        );
        assert!(
            issue_server_verifier_handoff_with_secret(
                dir.path(),
                "cas-handoff-a",
                &dispatch.id,
                "parent-agent",
                "tool-use-b",
                b"other-secret",
            )
            .unwrap_err()
            .to_string()
            .contains("already awaiting SubagentStart"),
            "one parent cannot mint a second concurrent unbound handoff"
        );
        assert!(
            bind_server_verifier_handoff(dir.path(), "wrong-parent", "verifier-child").is_err(),
            "a different parent cannot bind the pending handoff"
        );

        let bound = bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child")
            .expect("bind exact official child");
        assert_eq!(bound.id, handoff.id);
        assert_eq!(bound.verifier_agent_id.as_deref(), Some("verifier-child"));
        assert!(
            !cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-a")
                .expect("bound cleanup no-op"),
            "cleanup must never remove a bound audit row"
        );
        assert!(
            inspect_bound_server_verifier_handoff(
                dir.path(),
                "cas-handoff-a",
                "wrong-child",
                Some(&dispatch.id),
            )
            .is_err(),
            "a different child cannot inspect the bound handoff"
        );
        assert!(
            inspect_bound_server_verifier_handoff(
                dir.path(),
                "cas-handoff-other",
                "verifier-child",
                Some(&dispatch.id),
            )
            .is_err(),
            "the bound handoff cannot cross task scope"
        );
        assert!(
            inspect_bound_server_verifier_handoff(
                dir.path(),
                "cas-handoff-a",
                "verifier-child",
                Some("vdisp-wrong"),
            )
            .is_err(),
            "the bound handoff cannot cross dispatch scope"
        );

        let inspected = inspect_bound_server_verifier_handoff(
            dir.path(),
            "cas-handoff-a",
            "verifier-child",
            Some(&dispatch.id),
        )
        .expect("inspect exact bound handoff");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        consume_server_verifier_handoff_with_conn(
            &conn,
            &inspected.id,
            "cas-handoff-a",
            "verifier-child",
        )
        .expect("consume once");
        assert!(
            consume_server_verifier_handoff_with_conn(
                &conn,
                &inspected.id,
                "cas-handoff-a",
                "verifier-child",
            )
            .is_err(),
            "server handoff replay must fail"
        );
        drop(conn);

        let sentinel_text = std::str::from_utf8(sentinel).unwrap();
        for name in ["cas.db", "cas.db-wal", "cas.db-shm"] {
            let path = dir.path().join(name);
            if let Ok(bytes) = std::fs::read(&path) {
                assert!(
                    !bytes
                        .windows(sentinel_text.len())
                        .any(|window| window == sentinel_text.as_bytes()),
                    "raw sentinel leaked into {}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn replacement_handoff_claims_a_pending_dispatch_past_its_deadline_gh_2135() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-handoff-expired",
            "owner",
            "owner",
            Utc::now() - Duration::minutes(5),
        )
        .expect("dispatch");
        issue_server_verifier_handoff(dir.path(), "cas-handoff-expired", &dispatch.id, "owner", "replacement")
            .expect("replacement handoff on an expired pending dispatch");
        let bound = bind_server_verifier_handoff(dir.path(), "owner", "replacement-child")
            .expect("replacement claims the exact dispatch");
        assert_eq!(bound.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        let claimed = get_verification_dispatch(dir.path(), &dispatch.id).unwrap();
        assert_eq!(claimed.state, VerificationDispatchState::Claimed);
        assert!(claimed.deadline_at > Utc::now());
    }

    #[test]
    fn refused_replacement_handoff_is_typed_not_a_parse_error_gh_2135() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-handoff-foreign",
            "owner",
            "owner",
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        let child = Agent::new_sub_agent("child".into(), "task-verifier".into(), "not-the-owner".into());
        let error = issue_and_bind_server_verifier_handoff(
            dir.path(),
            "cas-handoff-foreign",
            &dispatch.id,
            "daemon:foreign",
            &child,
        )
        .unwrap_err();
        assert!(
            matches!(&error, StoreError::VerifierHandoffNotActive { dispatch_id } if *dispatch_id == dispatch.id),
            "{error:?}"
        );
        // A valid handoff can lose its active proof cycle before a child binds.
        issue_server_verifier_handoff(dir.path(), "cas-handoff-foreign", &dispatch.id, "owner", "late-bind").unwrap();
        let conn = Connection::open(dir.path().join("cas.db")).unwrap();
        conn.execute("UPDATE verification_dispatches SET owner_agent_id = 'new-owner' WHERE id = ?1", [&dispatch.id]).unwrap();
        let error = bind_server_verifier_handoff(dir.path(), "owner", "late-child").unwrap_err();
        assert!(matches!(error, StoreError::VerifierHandoffNotActive { dispatch_id } if dispatch_id == dispatch.id));

    }

    #[test]
    fn server_handoff_cleanup_matches_only_exact_unbound_tool_use() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-handoff-cleanup",
            "parent-agent",
            "parent-agent",
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        issue_server_verifier_handoff_with_secret(
            dir.path(),
            "cas-handoff-cleanup",
            &dispatch.id,
            "parent-agent",
            "tool-use-exact",
            b"cleanup-secret",
        )
        .expect("handoff");
        assert!(
            !cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-wrong")
                .expect("wrong cleanup")
        );
        assert!(
            cancel_unbound_server_verifier_handoff(dir.path(), "parent-agent", "tool-use-exact")
                .expect("exact cleanup")
        );
        assert!(
            bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child").is_err(),
            "cleaned handoff cannot bind later"
        );
        let conn = Connection::open(dir.path().join("cas.db")).expect("db after cleanup");
        let pending_after_cleanup: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM verification_handoffs WHERE state = 'pending'",
                [],
                |row| row.get(0),
            )
            .expect("pending after cleanup");
        assert_eq!(
            pending_after_cleanup, 0,
            "exact failure cleanup must not leave an orphan pending handoff"
        );
        drop(conn);

        let expired = issue_server_verifier_handoff_with_secret(
            dir.path(),
            "cas-handoff-cleanup",
            &dispatch.id,
            "parent-agent",
            "tool-use-expired",
            b"expired-secret",
        )
        .expect("expiring handoff");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        conn.execute(
            "UPDATE verification_capabilities SET expires_at = ?2 WHERE id = ?1",
            params![expired.id, (Utc::now() - Duration::seconds(1)).to_rfc3339()],
        )
        .expect("expire handoff");
        drop(conn);
        assert!(
            bind_server_verifier_handoff(dir.path(), "parent-agent", "verifier-child").is_err(),
            "expired handoff cannot bind"
        );
        let replacement = issue_server_verifier_handoff_with_secret(
            dir.path(),
            "cas-handoff-cleanup",
            &dispatch.id,
            "parent-agent",
            "tool-use-after-expiry",
            b"restart-secret",
        )
        .expect("expired unbound handoff is reaped before restart-safe issuance");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db after restart");
        let (expired_rows, live_pending): (i64, i64) = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM verification_handoffs
                     WHERE capability_id = ?1),
                    (SELECT COUNT(*) FROM verification_handoffs
                     WHERE capability_id = ?2 AND state = 'pending')",
                params![expired.id, replacement.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("restart handoff state");
        assert_eq!(
            expired_rows, 0,
            "restart/expiry recovery must reap the orphaned pending row"
        );
        assert_eq!(
            live_pending, 1,
            "restart/expiry recovery must leave exactly the replacement pending"
        );
    }

    #[test]
    fn failed_verifier_release_fences_claims_and_preserves_audit_cas_4271() {
        use crate::EventStore;
        use VerificationDispatchState::*;
        let mut cases = Vec::new();
        for state in [Pending, Claimed, Resolved, TimedOut, Invalidated] {
            for caller in ["failed-child", "other-child"] {
                cases.push((state, caller, false, false));
            }
        }
        cases.extend([
            (Claimed, "failed-child", true, false),
            (Claimed, "failed-child", false, true),
        ]);
        for (state, caller, expired, terminal) in cases {
            let (_store, dir) = create_test_store();
            let tasks = SqliteTaskStore::open(dir.path()).unwrap();
            tasks.init().unwrap();
            let mut task = Task::new("cas-retry".into(), "Verifier retry".into());
            task.status = if terminal {
                TaskStatus::Closed
            } else {
                TaskStatus::AwaitingMerge
            };
            tasks.add(&task).unwrap();
            let events = SqliteEventStore::open(dir.path()).unwrap();
            let dispatch = create_verification_dispatch(
                dir.path(),
                &task.id,
                "owner",
                "owner",
                Utc::now() + Duration::minutes(10),
            )
            .unwrap();
            let capability = issue_server_verifier_handoff(
                dir.path(),
                &task.id,
                &dispatch.id,
                "owner",
                "first-attempt",
            )
            .unwrap();
            bind_server_verifier_handoff(dir.path(), "owner", "failed-child").unwrap();
            let conn = Connection::open(dir.path().join("cas.db")).unwrap();
            conn.execute(
                "UPDATE verification_dispatches SET state=?2, deadline_at=?3 WHERE id=?1",
                params![
                    dispatch.id,
                    state.to_string(),
                    if expired {
                        Utc::now() - Duration::seconds(1)
                    } else {
                        dispatch.deadline_at
                    }
                    .to_rfc3339(),
                ],
            )
            .unwrap();
            let expected = state == Claimed && caller == "failed-child" && !expired && !terminal;
            let released = release_failed_verifier_dispatch(
                dir.path(),
                &dispatch.id,
                caller,
                "synthetic stderr: exit 1",
            )
            .unwrap();
            assert_eq!(
                released, expected,
                "{state:?}/{caller}/{expired}/{terminal}"
            );
            let current = get_verification_dispatch(dir.path(), &dispatch.id).unwrap();
            let audit = events.list_by_type(EventType::VerificationStarted, 10).unwrap();
            assert_eq!(audit.len(), usize::from(expected));
            if !expected {
                assert_eq!(current.state, state);
                assert_eq!(current.verifier_agent_id.as_deref(), Some("failed-child"));
                continue;
            }
            assert_eq!(current.state, Pending);
            assert_eq!(current.repository, dispatch.repository);
            assert_eq!(current.deadline_at, dispatch.deadline_at);
            assert!(current.verifier_agent_id.is_none() && current.capability_id.is_none());
            let metadata = audit[0].metadata.as_ref().unwrap();
            assert_eq!(metadata["code"], "automatic_verifier_retry_ready");
            assert_eq!(metadata["dispatch_id"], dispatch.id);
            assert_eq!(metadata["reason"], "synthetic stderr: exit 1");
            assert!(
                consume_server_verifier_handoff_with_conn(
                    &conn,
                    &capability.id,
                    &task.id,
                    "failed-child"
                )
                .is_err()
            );
            assert!(
                !release_failed_verifier_dispatch(
                    dir.path(),
                    &dispatch.id,
                    "failed-child",
                    "duplicate callback"
                )
                .unwrap()
            );
            issue_server_verifier_handoff(dir.path(), &task.id, &dispatch.id, "owner", "retry-attempt")
                .unwrap();
            let replacement =
                bind_server_verifier_handoff(dir.path(), "owner", "replacement-child").unwrap();
            assert!(bind_server_verifier_handoff(dir.path(), "owner", "competing-child").is_err());
            assert!(
                !release_failed_verifier_dispatch(
                    dir.path(),
                    &dispatch.id,
                    "failed-child",
                    "late callback"
                )
                .unwrap()
            );
            assert!(
                resolve_verification_dispatch_with_conn(
                    &conn,
                    &dispatch.id,
                    "failed-child",
                    Some(&capability.id),
                    false
                )
                .is_err()
            );
            consume_server_verifier_handoff_with_conn(
                &conn,
                &replacement.id,
                &task.id,
                "replacement-child",
            )
            .unwrap();
            resolve_verification_dispatch_with_conn(
                &conn,
                &dispatch.id,
                "replacement-child",
                Some(&replacement.id),
                false,
            )
            .unwrap();
            assert_eq!(events.list_by_type(EventType::VerificationStarted, 10).unwrap().len(), 1);
        }
    }

    #[test]
    fn verification_dispatch_is_durable_claimed_and_resolved_by_exact_authority() {
        let (_store, dir) = create_test_store();
        let deadline = Utc::now() + Duration::minutes(10);
        let tasks = SqliteTaskStore::open(dir.path()).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("cas-dispatch-a".into(), "delivery".into());
        task.pending_verification = true;
        tasks.add(&task).unwrap();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-dispatch-a",
            "worker-a",
            "supervisor-a",
            deadline,
        )
        .expect("create dispatch");
        assert_eq!(get_latest_verification_dispatch(dir.path(), &task.id).unwrap().unwrap().id, dispatch.id);
        assert!(has_active_verification_dispatch(dir.path(), &task.id).unwrap());
        assert_eq!(dispatch.state, VerificationDispatchState::Pending);
        assert_eq!(dispatch.owner_agent_id, "supervisor-a");
        assert_eq!(
            dispatch.recovery_action,
            VerificationRecoveryAction::SupervisorRedispatchOrDirect
        );

        assert!(
            create_verification_dispatch(
                dir.path(),
                "cas-dispatch-a",
                "worker-a",
                "other-owner",
                deadline,
            )
            .is_err(),
            "an active proof cycle cannot be rebound to a different owner"
        );
        assert!(
            claim_verification_dispatch(
                dir.path(),
                "cas-dispatch-a",
                "other-owner",
                "verifier-a",
                "vcap-a"
            )
            .is_err(),
            "a non-owner must not claim the dispatch"
        );

        let claimed = claim_verification_dispatch(
            dir.path(),
            "cas-dispatch-a",
            "supervisor-a",
            "verifier-a",
            "vcap-a",
        )
        .expect("claim dispatch");
        assert_eq!(claimed.state, VerificationDispatchState::Claimed);
        assert_eq!(claimed.verifier_agent_id.as_deref(), Some("verifier-a"));
        assert_eq!(claimed.capability_id.as_deref(), Some("vcap-a"));

        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        assert!(
            resolve_verification_dispatch_with_conn(
                &conn,
                &dispatch.id,
                "wrong-verifier",
                Some("vcap-a"),
                false,
            )
            .is_err()
        );
        let resolved = resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "verifier-a",
            Some("vcap-a"),
            false,
        )
        .expect("resolve")
        .expect("dispatch");
        assert_eq!(resolved.state, VerificationDispatchState::Resolved);
        assert!(resolved.resolved_at.is_some());
    }

    #[test]
    fn concurrent_identical_dispatch_creation_is_cross_connection_idempotent() {
        use std::sync::{Arc, Barrier};

        let (_store, dir) = create_test_store();
        let event_schema = Connection::open(dir.path().join("cas.db")).expect("event schema db");
        event_schema
            .execute_batch(crate::event_store::EVENT_SCHEMA)
            .expect("event schema");
        drop(event_schema);
        let task_id = "cas-dispatch-concurrent";
        let boundary = VerificationProofBoundary::delivery(
            "wcr-dispatch-concurrent".to_string(),
            "wdt-dispatch-concurrent".to_string(),
        );
        let deadline = Utc::now() + Duration::minutes(10);
        let barrier = Arc::new(Barrier::new(16));

        let outcomes = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..16 {
                let db_path = dir.path().join("cas.db");
                let barrier = Arc::clone(&barrier);
                let boundary = boundary.clone();
                handles.push(scope.spawn(move || {
                    let conn = Connection::open(db_path).expect("independent sqlite connection");
                    conn.busy_timeout(std::time::Duration::from_secs(10))
                        .expect("busy timeout");
                    barrier.wait();
                    create_verification_dispatch_bound_with_conn(
                        &conn,
                        task_id,
                        "worker-a",
                        "supervisor-a",
                        &boundary,
                        deadline,
                        false,
                    )
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("dispatch thread must not panic"))
                .collect::<Vec<_>>()
        });

        let dispatches = outcomes
            .into_iter()
            .map(|outcome| outcome.expect("identical concurrent retry must converge"))
            .collect::<Vec<_>>();
        let dispatch_id = dispatches[0].id.clone();
        assert!(
            dispatches.iter().all(|dispatch| dispatch.id == dispatch_id),
            "all identical callers must receive the same durable dispatch"
        );

        let conn = Connection::open(dir.path().join("cas.db")).expect("inspect db");
        let counts = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM verification_dispatches WHERE task_id = ?1),
                    (SELECT COUNT(*) FROM verification_capabilities WHERE task_id = ?1),
                    (SELECT COUNT(*) FROM events WHERE entity_id = ?1)",
                params![task_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .expect("durable dispatch boundary counts");
        assert_eq!(counts, (1, 0, 0));

        let conflicting = create_verification_dispatch_bound_with_conn(
            &conn,
            task_id,
            "worker-a",
            "other-supervisor",
            &boundary,
            deadline,
            false,
        )
        .expect_err("conflicting owner must remain rejected");
        assert!(matches!(
            conflicting,
            StoreError::VerificationDispatchConflict { dispatch } if dispatch.id == dispatch_id
        ));
        let counts_after = conn
            .query_row(
                "SELECT
                    (SELECT COUNT(*) FROM verification_dispatches WHERE task_id = ?1),
                    (SELECT COUNT(*) FROM verification_capabilities WHERE task_id = ?1),
                    (SELECT COUNT(*) FROM events WHERE entity_id = ?1)",
                params![task_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .expect("post-conflict boundary counts");
        assert_eq!(counts_after, counts);
    }

    #[test]
    fn superseded_task_dispatch_resolves_to_current_cycle_when_proof_is_unchanged() {
        for receipt_id in [None, Some("dc-cycle"), Some("wcr-receipt")] {
        let (_store, dir) = create_test_store();
        let repository = cas_types::RepositoryProofBoundary {
        peer_premerge: None,
            repository_root: "/repo".to_string(),
            worktree_root: "/repo-worker".to_string(),
            head_commit: "head-a".to_string(),
            state_digest: "digest-a".to_string(),
            target_branch: None,
            anchor_commits: vec!["delivered-a".to_string()],
        };
        let mut boundary = cas_types::VerificationProofBoundary::task_at(repository);
        boundary.receipt_id = receipt_id.map(str::to_string);
        boundary.delivery_transaction_id = (receipt_id==Some("wcr-receipt")).then(|| "wdt-receipt".to_string());
        let first = create_verification_dispatch_bound(
            dir.path(),
            "cas-superseded-add",
            "worker",
            "supervisor",
            &boundary,
            Utc::now() + Duration::minutes(10),
            false,
        )
        .expect("first dispatch");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        resolve_verification_dispatch_with_conn(&conn, &first.id, "supervisor", None, true)
            .expect("resolve first dispatch");
        drop(conn);
        invalidate_verification_dispatch_for_new_cycle(dir.path(), "cas-superseded-add")
            .expect("invalidate first dispatch")
            .expect("invalidated dispatch");
        let replacement = create_verification_dispatch_bound(
            dir.path(),
            "cas-superseded-add",
            "worker",
            "supervisor",
            &boundary,
            Utc::now() + Duration::minutes(10),
            false,
        )
        .expect("replacement dispatch");

        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        let effective = resolve_verification_dispatch_for_add_with_conn(&conn, &first.id)
            .expect("superseded dispatch should resolve");
        assert_eq!(effective.id, if receipt_id==Some("wcr-receipt") { first.id } else { replacement.id });
        }

    }

    #[test]
    fn exact_proof_cycle_invalidation_cannot_touch_a_superseded_dispatch() {
        let (_store, dir) = create_test_store();
        let resolved = create_verification_dispatch(
            dir.path(),
            "cas-invalidate-race",
            "worker",
            "supervisor",
            Utc::now() + Duration::minutes(10),
        )
        .expect("resolved cycle");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        resolve_verification_dispatch_with_conn(&conn, &resolved.id, "supervisor", None, true)
            .expect("resolve cycle");
        drop(conn);
        let replacement = create_verification_dispatch(
            dir.path(),
            "cas-invalidate-race",
            "worker",
            "supervisor",
            Utc::now() + Duration::minutes(10),
        )
        .expect("newer pending cycle");

        let task_store = SqliteTaskStore::open(dir.path()).expect("task store");
        task_store.init().expect("task schema");
        let mut task = Task::new(
            "cas-invalidate-race".to_string(),
            "atomic scope recovery".to_string(),
        );
        task.status = TaskStatus::InProgress;
        task_store.add(&task).expect("task");
        let expected_task = task.clone();
        task.status = TaskStatus::Open;

        assert!(
            invalidate_verification_dispatch_and_reopen_task_exact(
                dir.path(),
                &resolved.id,
                &task,
                TaskStatus::InProgress,
            )
            .is_err(),
            "recovery naming an older proof must not invalidate or reopen through a newer cycle"
        );
        assert_eq!(
            task_store.get(&task.id).unwrap().status,
            expected_task.status,
            "failed exact invalidation must roll back the task transition"
        );
        assert_eq!(
            get_verification_dispatch(dir.path(), &resolved.id)
                .unwrap()
                .state,
            VerificationDispatchState::Resolved
        );
        assert_eq!(
            get_verification_dispatch(dir.path(), &replacement.id)
                .unwrap()
                .state,
            VerificationDispatchState::Pending
        );
    }

    #[test]
    fn fresh_scope_reopen_retires_the_parked_merge_retry_cas_dc01() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-fresh-reopen",
            "worker",
            "supervisor",
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        resolve_verification_dispatch_with_conn(&conn, &dispatch.id, "supervisor", None, true)
            .expect("resolve dispatch");
        let mut verdict = Verification::new("ver-fresh-reopen".into(), "cas-fresh-reopen".into());
        verdict.provenance = VerificationProvenance::SupervisorDirect;
        verdict.dispatch_id = Some(dispatch.id.clone());
        insert_verification_with_conn(&conn, &verdict).expect("approved verdict");
        drop(conn);

        let task_store = SqliteTaskStore::open(dir.path()).expect("task store");
        task_store.init().expect("task schema");
        let mut task = Task::new("cas-fresh-reopen".to_string(), "parked delivery".to_string());
        task.status = TaskStatus::AwaitingMerge;
        task_store.add(&task).expect("task");
        task.status = TaskStatus::Open;
        let retry = dir.path().join(crate::task_store::MERGE_CI_RETRY_DIR).join("cas-fresh-reopen.json");
        std::fs::create_dir_all(retry.parent().unwrap()).unwrap();
        std::fs::write(&retry, "{}").unwrap();

        invalidate_verification_dispatch_and_reopen_task_exact(
            dir.path(),
            &dispatch.id,
            &task,
            TaskStatus::AwaitingMerge,
        )
        .expect("fresh-scope reopen");

        assert_eq!(task_store.get(&task.id).unwrap().status, TaskStatus::Open);
        assert!(!retry.exists(), "a reopened task must not keep its merge retry armed");
    }

    #[test]
    fn verification_dispatch_corruption_fails_loudly() {
        let (_store, dir) = create_test_store();
        let deadline = Utc::now() + Duration::minutes(10);
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-corrupt",
            "worker",
            "supervisor",
            deadline,
        )
        .expect("create");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        conn.execute(
            "UPDATE verification_dispatches SET state = 'mystery' WHERE id = ?1",
            params![dispatch.id],
        )
        .expect("corrupt state");
        assert!(
            get_latest_verification_dispatch(dir.path(), "cas-corrupt").is_err(),
            "invalid durable state must not default to pending"
        );

        conn.execute(
            "UPDATE verification_dispatches
             SET state = 'pending', recovery_action = 'trust_caller'
             WHERE id = ?1",
            params![dispatch.id],
        )
        .expect("corrupt recovery");
        assert!(
            get_latest_verification_dispatch(dir.path(), "cas-corrupt").is_err(),
            "invalid durable recovery metadata must not default to an authorized path"
        );
    }

    #[test]
    fn registered_supervisor_override_is_explicit_and_worker_cannot_steal_dispatch() {
        let (_store, dir) = create_test_store();
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-recovery",
            "worker",
            "unavailable-owner",
            Utc::now() - Duration::minutes(1),
        )
        .expect("create");
        timeout_verification_dispatch(dir.path(), "cas-recovery", Utc::now())
            .expect("persist exact timeout");
        let conn = Connection::open(dir.path().join("cas.db")).expect("db");
        assert!(
            resolve_verification_dispatch_with_conn(
                &conn,
                &dispatch.id,
                "unavailable-owner",
                None,
                false,
            )
            .is_err(),
            "the original owner has no capability-free authority unless the server derives registered-supervisor-direct"
        );
        assert!(
            resolve_verification_dispatch_with_conn(&conn, &dispatch.id, "worker", None, false)
                .is_err(),
            "ordinary workers cannot steal a dispatch by omitting a capability"
        );
        let recovered = resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            "registered-supervisor",
            None,
            true,
        )
        .expect("supervisor recovery")
        .expect("dispatch");
        assert_eq!(recovered.state, VerificationDispatchState::Resolved);
    }

    #[test]
    fn verification_dispatch_timeout_is_exact_task_only() {
        let (_store, dir) = create_test_store();
        let past = Utc::now() - Duration::minutes(1);
        let future = Utc::now() + Duration::minutes(10);
        create_verification_dispatch(
            dir.path(),
            "cas-timeout-a",
            "worker-a",
            "supervisor-a",
            past,
        )
        .expect("create due dispatch");
        create_verification_dispatch(
            dir.path(),
            "cas-timeout-b",
            "worker-b",
            "supervisor-b",
            future,
        )
        .expect("create live dispatch");

        assert!(has_active_verification_dispatch(dir.path(), "cas-timeout-a").unwrap());

        let timed_out = timeout_verification_dispatch(dir.path(), "cas-timeout-a", Utc::now())
            .expect("timeout")
            .expect("due dispatch");
        assert_eq!(timed_out.state, VerificationDispatchState::TimedOut);
        let expired = expired_verification_dispatches(
            dir.path(), past - Duration::seconds(1), Utc::now(), 10,
        ).expect("due dispatches include a close-persisted timeout");
        assert_eq!(expired.iter().map(|dispatch| dispatch.id.as_str()).collect::<Vec<_>>(),
            vec![timed_out.id.as_str()], "a close retry must not hide the dispatch from its expiry relay");
        assert!(!has_active_verification_dispatch(dir.path(), "cas-timeout-a").unwrap());
        assert!(has_active_verification_dispatch(dir.path(), "cas-timeout-b").unwrap());
        assert!(
            timeout_verification_dispatch(dir.path(), "cas-timeout-b", Utc::now())
                .expect("not due")
                .is_none()
        );
        assert_eq!(
            get_latest_verification_dispatch(dir.path(), "cas-timeout-b")
                .expect("load")
                .expect("dispatch")
                .state,
            VerificationDispatchState::Pending
        );
        // Task-only expiry must never become a route around receipt-bound
        // recovery, including an inconsistent partial boundary on either side.
        for (receipt, transaction) in [(true, false), (false, true), (true, true)] {
            let boundary = VerificationProofBoundary {
                receipt_id: receipt.then(|| "receipt-bound".into()),
                delivery_transaction_id: transaction.then(|| "transaction-bound".into()),
                repository: None,
            };
            assert!(create_verification_dispatch_bound(
                dir.path(), "cas-timeout-a", "worker-a", "supervisor-a",
                &boundary, future, false,
            ).is_err());
            let id = format!("cas-bound-{receipt}-{transaction}");
            create_verification_dispatch_bound(
                dir.path(), &id, "worker-a", "supervisor-a", &boundary, past, false,
            ).unwrap();
            timeout_verification_dispatch(dir.path(), &id, Utc::now()).unwrap().unwrap();
            assert!(create_verification_dispatch_bound(
                dir.path(), &id, "worker-a", "supervisor-a",
                &VerificationProofBoundary::task(), future, false,
            ).is_err());
        }
        let renewed = create_verification_dispatch_bound(
            dir.path(), "cas-timeout-a", "worker-a", "supervisor-a",
            &VerificationProofBoundary::default(), future, false,
        ).expect("a task-only timeout starts a fresh pending cycle without approval");
        assert_ne!(renewed.id, timed_out.id);
        assert_eq!(renewed.state, VerificationDispatchState::Pending);
        assert!(expired_verification_dispatches(
            dir.path(), past - Duration::seconds(1), Utc::now(), 10,
        ).unwrap().iter().all(|dispatch| dispatch.task_id != "cas-timeout-a"),
            "a superseded timeout must not page for the new cycle");
    }

    #[test]
    fn verifier_authored_payload_is_sanitized_at_every_write_boundary() {
        let (store, dir) = create_test_store();
        let supervisor_id = "supervisor-private";
        {
            let conn = store.conn.lock().expect("db");
            conn.execute_batch(crate::agent_store::AGENT_SCHEMA)
                .expect("agent schema");
            let mut supervisor = Agent::new(supervisor_id.to_string(), supervisor_id.to_string());
            supervisor.role = AgentRole::Supervisor;
            register_agent_with_conn(&conn, &supervisor).expect("register supervisor");
        }
        let dispatch = create_verification_dispatch(
            dir.path(),
            "cas-private",
            "worker-private",
            supervisor_id,
            Utc::now() + Duration::minutes(10),
        )
        .expect("dispatch");
        let raw_capability =
            "vcap-fedcba9876543210fedcba9876543210.abcdef0123456789abcdef0123456789";
        let raw_path = "/home/verifier/private-proof.json";
        let raw_secret = "ghp_verifier-authored-secret";
        let raw_control = "\u{1b}[31mverifier-control";
        let mut verification = Verification::rejected(
            "ver-private".to_string(),
            "cas-private".to_string(),
            format!("Approved using {raw_capability}"),
            vec![VerificationIssue::blocking(
                raw_path.to_string(),
                Some(12),
                "security".to_string(),
                raw_secret.to_string(),
                raw_control.to_string(),
                Some("password=verifier-secret".to_string()),
            )],
        );
        verification.provenance = VerificationProvenance::SupervisorDirect;
        verification.agent_id = Some(supervisor_id.to_string());
        verification.issuer_agent_id = Some(supervisor_id.to_string());
        verification.dispatch_id = Some(dispatch.id);
        verification.files_reviewed = vec![raw_path.to_string(), "src/lib.rs".to_string()];

        store.add(&verification).expect("add unsafe verification");

        let row = store.get("ver-private").expect("read sanitized row");
        let serialized = serde_json::to_string(&row).expect("serialize row");
        assert!(serialized.contains("[REDACTED_SECRET]"));
        assert!(serialized.contains("[REDACTED_PATH]"));
        assert!(serialized.contains("[REDACTED_CONTROL]"));
        assert!(serialized.contains("src/lib.rs"));

        let conn = store.conn.lock().expect("db");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .expect("checkpoint");
        drop(conn);
        for suffix in ["", "-wal", "-shm"] {
            let path = dir.path().join(format!("cas.db{suffix}"));
            if let Ok(bytes) = std::fs::read(path) {
                for unsafe_value in [
                    raw_capability,
                    raw_path,
                    raw_secret,
                    raw_control,
                    "verifier-secret",
                ] {
                    assert!(
                        !bytes
                            .windows(unsafe_value.len())
                            .any(|window| window == unsafe_value.as_bytes()),
                        "unsafe verifier content reached SQLite {suffix}: {unsafe_value:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn legacy_verification_rows_remain_readable_without_new_authority() {
        let (store, _dir) = create_test_store();
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO verifications
             (id, task_id, agent_id, verification_type, status, confidence, summary,
              files_reviewed, duration_ms, created_at)
             VALUES (?1, ?2, NULL, 'task', 'approved', NULL, ?3, '[]', NULL, ?4)",
            params![
                "ver-legacy",
                "cas-legacy",
                "pre-provenance row",
                Utc::now().to_rfc3339()
            ],
        )
        .expect("insert legacy-shaped row");
        drop(conn);

        let row = store.get("ver-legacy").expect("legacy row readable");
        assert_eq!(row.provenance, VerificationProvenance::Legacy);
        assert!(row.capability_id.is_none());
        assert!(row.issuer_agent_id.is_none());

        for provenance in [VerificationProvenance::System, VerificationProvenance::PeerAttested,
            VerificationProvenance::SupervisorDirect, VerificationProvenance::TaskVerifier] {
            let mut forged = Verification::new(format!("ver-forged-{provenance}"), "cas-legacy".into());
            forged.provenance = provenance;
            let error = store.add(&forged).expect_err("generic writes cannot mint typed authority");

            assert!(store.get(&forged.id).is_err());
        }
    }
}

#[cfg(test)]
mod credential_redaction_tests;

/// Prefix emitted by the authorized parked-delivery request_changes writer.
pub const REQUEST_CHANGES_AUDIT_PREFIX: &str = "Decision: changes requested by supervisor. ";

/// Format the replicated decision exactly as the transactional writer does.
pub fn request_changes_audit_note(at: chrono::DateTime<chrono::Utc>, reason: &str, branch_handling: &str) -> String {
    format!("[{}] {REQUEST_CHANGES_AUDIT_PREFIX}{reason}\n\nBranch handling: {branch_handling}", at.format("%Y-%m-%d %H:%M"))
}
