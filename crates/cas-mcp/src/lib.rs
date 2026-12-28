#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Shared MCP schemas, action names, daemon status and errors.
//! Tool handlers and the live server belong to `cas-mcp-server`.
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-core`, `cas-store` and
//! `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-mcp --lib -E 'test(=types::tests::test_spec_request_create)'`.
//!
//! # Modules
//!
//! - `actions`: Accepted `action` values per tool (published as schema enums)
//! - `types`: Request/response types for MCP tools
//! - `daemon`: Embedded daemon types for background maintenance
//! - `error`: MCP-specific error types

pub mod actions;
pub mod daemon;
pub mod error;
pub mod types;

// Re-exports
pub use daemon::{ActivityTracker, EmbeddedDaemonConfig, EmbeddedDaemonStatus, MaintenanceResult};
pub use types::{
    AgentRequest, ArtifactRequest, CoordinationRequest, ExecuteRequest, FactoryRequest,
    GuideRequest, KnowledgeRequest, MemoryRequest, PatternRequest, RuleRequest, SearchContextRequest,
    SkillRequest, SpecRequest, SystemRequest, TaskRequest, TeamRequest, ThemeRequest,
    VerificationRequest,
};
