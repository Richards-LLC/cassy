//! Error types for Cassy
//!
//! Provides detailed error messages with suggestions for resolution.

// Dead code check enabled - all variants should be used

use thiserror::Error;

#[derive(Error, Debug)]
pub enum CasError {
    #[error("no Cassy store here; run `cas init`")]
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

    #[error("entry already exists: {0}")]
    EntryExists(String),

    #[error("cyclic dependency would be created: {0} -> {1}")]
    CyclicDependency(String, String),

    #[error("entity not found: {0}")]
    EntityNotFound(String),

    #[error("relationship not found: {0}")]
    RelationshipNotFound(String),

    #[error("invalid entry type: {0}")]
    InvalidEntryType(String),

    #[error("invalid rule status: {0}")]
    InvalidRuleStatus(String),

    #[error("invalid task status: {0}")]
    InvalidTaskStatus(String),

    #[error("invalid rule category: {0}")]
    InvalidRuleCategory(String),

    #[error("invalid transaction state: {0}")]
    InvalidState(String),

    #[error("rollback failed: {0}")]
    RollbackFailed(String),

    #[error("similar entry exists: {id} (similarity: {similarity:.0}%)")]
    SimilarEntryExists { id: String, similarity: f64 },

    #[error("circular dependency would be created: {0} -> {1}")]
    CircularDependency(String, String),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("search error: {0}")]
    Search(#[from] tantivy::TantivyError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("type error: {0}")]
    Type(#[from] cas_types::TypeError),

    #[error("store error: {0}")]
    StoreErr(#[from] cas_store::StoreError),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("embedding error: {0}")]
    Embedding(String),

    #[error("vector store error: {0}")]
    VectorStore(String),

    #[error("model loading error: {0}")]
    ModelLoad(String),

    #[error("rerank error: {0}")]
    Rerank(String),

    #[error(
        "embedding dimension mismatch: stored dimension is {stored_dimension} (model: {stored_model}), but configured model '{configured_model}' has dimension {configured_dimension}"
    )]
    EmbeddingMigrationNeeded {
        stored_model: String,
        stored_dimension: usize,
        configured_model: String,
        configured_dimension: usize,
    },

    #[error("migration failed: {name} - {reason}")]
    MigrationFailed { name: String, reason: String },

    #[error(
        "binary {binary} requires schema v{required} — run `cas update --schema-only` \
         (current schema v{current}; pending migration {pending_migration})"
    )]
    SchemaOutdated {
        binary: String,
        current: u32,
        required: u32,
        pending_migration: String,
    },

    #[error("{0}")]
    Other(String),

    #[error("core error: {0}")]
    Core(#[from] cas_core::CoreError),
}

impl CasError {
    /// Get a helpful suggestion for how to resolve this error
    pub fn suggestion(&self) -> Option<&'static str> {
        match self {
            CasError::NotInitialized => Some(
                "Run 'cas init' to initialize Cassy in this directory.\n\
                 This creates a .cas/ directory with the SQLite database.",
            ),
            CasError::EntryNotFound(_) => Some(
                "Use `mcp__cas__memory action=list` to see all entries, or `mcp__cas__search action=search query=<text>` to find entries.\n\
                 Entry IDs are in the format 'cas-XXXX' (8 hex characters).",
            ),
            CasError::RuleNotFound(_) => Some(
                "Use `mcp__cas__rule action=list` to see all rules.\n\
                 Rule IDs are in the format 'rule-NNN'.",
            ),
            CasError::TaskNotFound(_) => Some(
                "Use `mcp__cas__task action=list` to see all tasks.\n\
                 Task IDs are in the format 'cas-XXXX' (8 hex characters).",
            ),
            CasError::SkillNotFound(_) => Some(
                "Use `mcp__cas__skill action=list_all` to see all skills, including disabled ones.\n\
                 Skill IDs are in the format 'cas-skXX'.",
            ),
            CasError::EntityNotFound(_) => Some(
                "Use `mcp__cas__search action=entity_list` to see all entities.\n\
                 Entity IDs are in the format 'ent-XXXX'.",
            ),
            CasError::InvalidEntryType(_) => Some(
                "Valid entry types: observation, decision, pattern, context, insight, error\n\
                 Use --type <type> to specify the entry type.",
            ),
            CasError::InvalidRuleStatus(_) => Some(
                "Valid rule statuses: draft, proven, stale, retired\n\
                 Rules are promoted to 'proven' when marked helpful.",
            ),
            CasError::InvalidTaskStatus(_) => Some(
                "Valid task statuses: open, in_progress, blocked, closed\n\
                 Use `mcp__cas__task action=start id=<id>` to set to in_progress.",
            ),
            CasError::InvalidRuleCategory(_) => Some(
                "Valid rule categories: general, convention, security, performance, architecture, error-handling\n\
                 Use --category <cat> to categorize rules for better filtering.",
            ),
            CasError::SimilarEntryExists { .. } => Some(
                "A similar entry already exists. Options:\n\
                 - Use `mcp__cas__memory action=get id=<id>` to view the existing entry\n\
                 - Use `mcp__cas__memory action=update id=<id>` to update the existing entry",
            ),
            CasError::CircularDependency(_, _) => Some(
                "Task dependencies cannot form cycles.\n\
                 Use `mcp__cas__task action=dep_list id=<id>` to view the dependency graph.",
            ),
            CasError::Database(_) => Some(
                "Database error occurred. Try:\n\
                 - Run 'cas doctor' to check database health\n\
                 - Check disk space and permissions on .cas/ directory",
            ),
            CasError::Search(_) => Some(
                "Search index error. Try:\n\
                 - run the reindex maintenance action (`mcp__cas__system action=reindex bm25=true`) from an agent session",
            ),
            CasError::Embedding(_) | CasError::ModelLoad(_) => Some(
                "Embedding model error. Try:\n\
                 - Use '--no-semantic' for BM25-only search\n\
                 - Check disk space for model cache (~1GB)\n\
                 - Models are cached in .cas/models/",
            ),
            CasError::VectorStore(_) => Some(
                "Vector store error. Try:\n\
                 - Check .cas/vectors.hnsw file permissions\n\
                 - Delete vectors.hnsw to reset the vector store",
            ),
            CasError::EmbeddingMigrationNeeded { .. } => Some(
                "The embedding model dimension has changed.\n\
                 Delete vectors.hnsw and vectors.meta.json files to reset.",
            ),
            CasError::Parse(message)
                if message.starts_with("hub.transport_mode must be one of:") => None,
            CasError::Parse(_) => Some(
                "Could not parse the input. Check the format and try again.\n\
                 Use '--help' to see valid options for the command.",
            ),
            CasError::MigrationFailed { .. } => Some(
                "A database migration failed. Options:\n\
                 - Check disk space and permissions on .cas/ directory\n\
                 - Run 'cas doctor' to diagnose issues\n\
                 - Restore from backup if needed",
            ),
            CasError::SchemaOutdated { .. } => Some(
                "The database schema needs to be updated.\n\
                 Run 'cas update --schema-only' to apply pending migrations.\n\
                 Use 'cas update --check' to preview changes first.",
            ),
            _ => None,
        }
    }

    /// Whether another connection held the write lock past the busy wait
    /// (`database is locked`). The same write can succeed a moment later.
    pub fn is_busy(&self) -> bool {
        match self {
            CasError::Database(error)
            | CasError::StoreErr(cas_store::StoreError::Database(error)) => {
                cas_store::shared_db::is_busy_error(error)
            }
            _ => false,
        }
    }

    /// Whether a local write failed because of the database, disk or lock
    /// rather than the row being written, so the same row can apply later.
    pub fn is_storage_fault(&self) -> bool {
        use rusqlite::{Error, ErrorCode};
        match self {
            CasError::Io(_) | CasError::StoreErr(cas_store::StoreError::Io(_)) => true,
            // The stores report an exhausted write-lock wait and a poisoned
            // connection this way ("database busy for ...").
            CasError::StoreErr(cas_store::StoreError::Other(_)) => true,
            CasError::Database(error)
            | CasError::StoreErr(cas_store::StoreError::Database(error)) => match error {
                Error::SqliteFailure(failure, _) => !matches!(
                    failure.code,
                    ErrorCode::ConstraintViolation
                        | ErrorCode::TypeMismatch
                        | ErrorCode::TooBig
                        | ErrorCode::ParameterOutOfRange
                ),
                Error::SqlInputError { .. } => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// Format the error with suggestion for display
    pub fn with_suggestion(&self) -> String {
        let mut msg = format!("Error: {self}");
        if let Some(suggestion) = self.suggestion() {
            msg.push_str("\n\nSuggestion:\n");
            msg.push_str(suggestion);
        }
        msg
    }
}

pub type Result<T> = std::result::Result<T, CasError>;

/// Backwards compatibility alias
pub type MemError = CasError;

#[cfg(test)]
mod tests {
    use super::CasError;

    #[test]
    fn search_recovery_guidance_names_a_registered_request_cas_a957() {
        let error = CasError::Search(tantivy::TantivyError::InvalidArgument(
            "index unavailable".into(),
        ));
        let suggestion = error.suggestion().unwrap();
        let invocation = suggestion
            .split('`')
            .nth(1)
            .expect("agent maintenance invocation");
        let mut words = invocation.split_whitespace();
        assert_eq!(words.next(), Some("mcp__cas__system"));
        let mut args = serde_json::Map::new();
        for word in words {
            let (key, value) = word.split_once('=').expect("request field");
            args.insert(
                key.into(),
                serde_json::from_str(value)
                    .unwrap_or_else(|_| serde_json::Value::String(value.into())),
            );
        }
        let request: cas_mcp::types::SystemRequest =
            serde_json::from_value(args.into()).expect("valid maintenance request");
        assert!(cas_mcp::actions::system_actions().contains(&request.action.as_str()));
        assert_eq!(request.bm25, Some(true));
    }

    #[test]
    fn skill_not_found_guidance_names_a_registered_skill_action() {
        let suggestion = CasError::SkillNotFound("cas-sk01".into())
            .suggestion()
            .unwrap();
        let invocation = suggestion.split('`').nth(1).expect("skill invocation");
        let action = invocation
            .split_whitespace()
            .find_map(|word| word.strip_prefix("action="))
            .expect("action field");
        assert!(cas_mcp::actions::SKILL_ACTIONS.contains(&action));
        assert_eq!(action, "list_all");
    }

    /// cas-4b3a2: the stores report an exhausted write-lock wait as `Other`.
    /// Reading it as the row's fault would let a pull skip every row.
    #[test]
    fn a_lock_wait_is_a_storage_fault_and_a_refused_row_is_not() {
        let busy = cas_store::StoreError::Other("database busy for 30.0s".into());
        assert!(CasError::from(busy).is_storage_fault());
        let refused = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
            None,
        );
        assert!(!CasError::Database(refused).is_storage_fault());
    }
}
