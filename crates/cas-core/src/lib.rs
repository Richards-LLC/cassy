#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Core business logic for CAS (Coding Agent System)
//!
//! This crate provides the core business logic layer for CAS, independent of
//! CLI or MCP concerns. It can be used as a library by external tools.
//!
//! # Architecture
//!
//! `cas-core` sits between the storage/embedding layers and the application layers:
//!
//! ```text
//! ┌─────────────────────────────────────────┐
//! │  Applications (CLI, MCP, Web)           │
//! └─────────────────────────────────────────┘
//!                     │
//!                     ▼
//! ┌─────────────────────────────────────────┐
//! │  cas-core (business logic)              │ <-- This crate
//! └─────────────────────────────────────────┘
//!                     │
//!             ┌───────┴───────┐
//!             ▼               ▼
//!       ┌───────────┐   ┌───────────┐
//!       │ cas-store │   │ cas-types │
//!       └───────────┘   └───────────┘
//! ```
//!
//! # Features
//!
//! - Unified error handling across all CAS subsystems
//! - Business logic for memory, task, rule, and skill management
//! - No CLI or MCP dependencies - usable as a library
//!
//! # Example
//!
//! ```rust,ignore
//! use cas_core::{CoreError, Result};
//!
//! fn process_entry() -> Result<()> {
//!     // Business logic here
//!     Ok(())
//! }
//! ```

pub mod dedup;
pub mod env_overlay;
pub mod error;
pub mod extraction;
pub mod hooks;
pub mod memory;
pub mod project_files;
pub mod search;
pub mod secrets;
pub mod sync;

// Re-export error types for convenience
pub use error::{CoreError, Result};

// Re-export dedup types for convenience
pub use dedup::{
    DedupAction, DedupResult, Deduplicator, SearchHit, SearchIndexTrait, SimilarityResult,
    check_dedup,
};

// Re-export sync types for convenience
pub use sync::{
    AgentsMdFileReport, AgentsMdSyncMode, AgentsMdSyncReport, GENERATED_HEADER, SkillSyncReport,
    SkillSyncer, SpecSyncReport, SpecSyncer, SyncReport, Syncer, sync_agents_md,
    transform_agents_md,
};

// Re-export the temporal search and durable artifact types that are shared by
// the live cas-cli search implementation. The old Tantivy index/scoring and
// metrics implementation was removed from cas-core; cas-cli owns that surface.
pub use search::{
    ArtifactDocument, EntityHistory, EntitySnapshot, HistoryEventType, RelationshipEvent,
    TemporalEntryResult, TemporalParseError, TemporalQuery, TemporalRelation, TemporalRetriever,
    TimePeriod, artifact_document_id, filter_entities_by_time, filter_entries_by_time,
    filter_relationships_by_time, parse_artifact_document_id, parse_date_flexible,
};

// Re-export extraction types for convenience
pub use extraction::{
    // Core extraction
    AIExtractor,
    AIExtractorConfig,
    DeferredExtractor,
    // Entity extraction
    EntityExtractionResult,
    EntityExtractor,
    EntityExtractorConfig,
    ExtractedDecision,
    ExtractedEntity,
    // Summary generation
    ExtractedFact,
    ExtractedItem,
    ExtractedLearning,
    ExtractedRelationship,
    ExtractionResult,
    Extractor,
    PatternEntityExtractor,
    SuggestedRule,
    SummaryConfig,
    SummaryGenerator,
    TaskExtractionResult,
    ai_extractor,
    // Task extraction
    build_task_extraction_prompt,
    default_extractor,
    extract_from_task,
    learnings_to_entries,
    update_entity_summaries,
};

// Re-export hooks types for convenience
pub use hooks::{
    ContextItem, ContextItemType, ContextStats, ContextStores, DefaultHooksConfig, HookInput,
    HookOutput, HookSpecificOutput, HooksConfig, PlanModeConfig, SurfacedItemCallback,
    build_context_with_stores, build_plan_context_with_stores, check_promise_in_transcript,
    estimate_tokens, get_last_assistant_text, get_recent_assistant_messages, rule_matches_path,
    token_display, truncate,
};

// Re-export types from dependency crates for convenience
pub use cas_store;
pub use cas_types;

#[cfg(test)]
mod test_child;
