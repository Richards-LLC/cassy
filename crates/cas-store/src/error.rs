//! Error types for CAS store

use thiserror::Error;

pub const REPEAT_REVIEW_RULE_ID: &str = "repeat_review_required";

#[derive(Error, Debug)]
pub enum StoreError {
    #[error("not initialized")]
    NotInitialized,

    #[error("not found: {0}")]
    NotFound(String),

    #[error("entry not found: {0}")]
    EntryNotFound(String),

    #[error("rule not found: {0}")]
    RuleNotFound(String),

    #[error("task not found: {0}")]
    TaskNotFound(String),

    #[error("skill not found: {0}")]
    SkillNotFound(String),

    #[error("entity not found: {0}")]
    EntityNotFound(String),

    #[error("relationship not found: {0}")]
    RelationshipNotFound(String),

    #[error("entry already exists: {0}")]
    EntryExists(String),

    #[error("cyclic dependency would be created: {0} -> {1}")]
    CyclicDependency(String, String),

    #[error("circular dependency would be created: {0} -> {1}")]
    CircularDependency(String, String),

    #[error("database error: {0}")]
    Database(#[source] rusqlite::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("memory revision conflicts with the accepted history (head: {current_revision:?})")]
    MemoryRevisionConflict { current_revision: Option<i64> },

    /// Another close already owns the exact active proof cycle. Preserve its
    /// transactional snapshot so callers can report it without a racy re-read.
    #[error(
        "verification dispatch {} is already active for this task with a different requester, owner or proof boundary",
        .dispatch.id
    )]
    VerificationDispatchConflict {
        dispatch: Box<cas_types::VerificationDispatch>,
    },

    #[error("premerge_repair_requires_new_commit: automatic repair for {dispatch_id} needs a new provable source commit")]
    PremergeRepairRequiresNewCommit { dispatch_id: String },

    #[error("Whole-flow review required for {task_id}: {count} all-time verifier rejections [G-172]")]
    RepeatReviewRequired {
        task_id: String,
        rejection_id: String,
        rejected_at: chrono::DateTime<chrono::Utc>,
        count: u64,
    },

    /// A verifier handoff was refused because its dispatch is not the exact
    /// pending dispatch owned by the issuer. Not a parse failure.
    #[error("verifier_handoff_not_active: dispatch {dispatch_id} is not the exact pending dispatch owned by this issuer")]
    VerifierHandoffNotActive { dispatch_id: String },

    /// Another verifier handoff for the same parent is still waiting to bind.
    /// It clears on its own, so a launch queues behind it instead of failing.
    #[error("another task-verifier spawn is already awaiting SubagentStart for this parent; wait for it to bind or for exact failure cleanup/expiry")]
    VerifierHandoffPending,

    #[error(
        "local {entity_type} {operation} committed, but cloud sync is degraded; durable retry intent retained for {entity_id}: {reason}"
    )]
    SyncDegradedAfterCommit {
        entity_type: String,
        entity_id: String,
        operation: String,
        reason: String,
    },

    /// A guard run inside a guarded task write's transaction refused it.
    /// Nothing was written.
    #[error("{0}")]
    WriteGuardRefused(String),

    /// The cloud push of this row could not be queued, so the row's own write
    /// was rolled back with it. Opening the queue rebuilds a missing table or
    /// column, which is what the command does.
    #[error("Nothing was saved: {entity_type} {entity_id} could not be added to the cloud push queue ({reason}). Run `cas cloud queue` to repair the queue, then save again.")]
    PushNotQueued { entity_type: String, entity_id: String, reason: String },

    #[error("{0}")]
    Other(String),
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        crate::wait_budget::note_sqlite_error(&error);
        Self::Database(error)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;
