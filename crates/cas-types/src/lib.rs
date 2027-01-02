#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Core data types for CAS (Coding Agent System)
//!
//! Foundation (layer 1). No workspace dependencies are allowed.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-types --lib -E 'test(=task::tests::test_task_new)'`.
//!
//! This module contains the fundamental data structures used throughout CAS:
//!
//! - [`Entry`] - Memory entries that store learnings, preferences, and observations
//! - [`Rule`] - Codified patterns that sync to Claude Code rules
//! - [`Task`] - Work items with dependencies for project tracking
//! - [`Skill`] - Agent capabilities that sync to Claude Code skills
//! - [`Dependency`] - Relationships between tasks (blocking, parent-child, etc.)
//!
//! # Memory Tiers
//!
//! Entries are organized into memory tiers (inspired by MemGPT):
//! - **InContext** - Always injected into sessions (pinned)
//! - **Working** - Active, readily accessible memories
//! - **Cold** - Less frequently accessed, may be compressed
//! - **Archive** - Archived for reference, not actively used
//!
//! # Example
//!
//! ```rust,ignore
//! use cas_types::{Entry, EntryType, MemoryTier};
//!
//! let entry = Entry {
//!     id: "2024-01-15-001".to_string(),
//!     entry_type: EntryType::Learning,
//!     content: "Always use table-driven tests in Go".to_string(),
//!     memory_tier: MemoryTier::Working,
//!     ..Default::default()
//! };
//! ```

/// The single synchronized product-version anchor for internal workspace crates.
pub const CAS_VERSION: &str = env!("CARGO_PKG_VERSION");

mod unit_test_process;
pub use unit_test_process::{in_unit_test_process, mark_unit_test_process, set_test_wait, test_wait};

pub mod error;
pub mod fs_stamp;
pub mod violet_compatibility;

mod agent;
mod assignee;
mod artifact;
mod commit_link;
mod delivery;
mod dependency;
mod entity;
mod entry;
mod event;
mod file_change;
mod lease;
mod lifecycle;
mod loop_state;
mod preview;
pub mod factory_scratch;
pub mod factory_worker_policy;
pub mod factory_claude;
pub mod harness_transport;
pub mod factory_gateway;
pub mod tool_contract;
mod prompt;
pub mod provenance;
mod public_identifier;
mod qa_pass;
mod recording;
mod rule;
mod scope;
mod search_manifest;
mod session;
mod skill;
mod sort;
mod spec;
mod task;
mod task_baseline;
mod theme_config;
mod verification;
mod worktree;

pub use assignee::task_assignee_matches;
pub use agent::{
    Agent, AgentCapability, AgentRole, AgentStatus, AgentType, DEFAULT_HEARTBEAT_INTERVAL_SECS,
    DEFAULT_HEARTBEAT_TIMEOUT_SECS, DEFAULT_LEASE_DURATION_SECS,
};
pub use artifact::{ARTIFACT_MAX_BYTES, ArtifactRef};
pub use commit_link::{CommitLink, LINK_METHOD_HOOK_OBSERVED};
pub use delivery::{
    WorkerCompletionReceipt, WorkerCompletionReceiptInput, WorkerDeliveryEvent,
    WorkerDeliveryState, WorkerDeliveryTransaction,
};
pub use dependency::{Dependency, DependencyType};
pub use entity::{Entity, EntityMention, EntityType, RelationType, Relationship};
pub use entry::{BeliefType, Entry, EntryType, MemoryTier, ObservationType};
pub use event::{Event, EventEntityType, EventType};
pub use file_change::{ChangeType, FileChange};
pub use lease::{
    ClaimResult, LeaseStatus, TaskLease, WorktreeClaimResult, WorktreeLease, task_is_claimable_by,
};
pub use lifecycle::{
    CI_PENDING_RETRY_ARMED, CiRedRunEnvelope, LifecycleEnvelope, SUPERVISOR_WAKE_ATTENTION_KINDS,
    VerificationDispatchEnvelope, WorkerAttentionEnvelope, is_supervisor_wake_attention_kind,
    parse_ci_red_run_envelope, parse_lifecycle_envelope, parse_verification_dispatch_envelope,
    parse_worker_attention_envelope,
};
pub use loop_state::{Loop, LoopStatus};
pub use prompt::{AgentInfo, Message, MessageRole, Prompt};
pub use provenance::merge_source_ids;
pub use public_identifier::{
    PublicUpstreamIdResolution, is_generated_public_upstream_id, public_tool_id, public_tool_ids,
    public_upstream_id, public_upstream_ids, resolve_public_upstream_id,
};
pub use qa_pass::{QA_PASS_WITHDRAWN_PREFIX, QaPass, QaPassState, QaVerdict};
pub use recording::{
    Recording, RecordingAgent, RecordingEvent, RecordingEventType,
};
pub use rule::{
    OperatorRuleAuthority, Rule, RuleApprovalReceipt, RuleCategory, RuleStatus, StakeholderAttribution,
};
pub use scope::{Scope, ScopeFilter, ShareScope};
pub use search_manifest::{
    SearchManifest, SearchManifestEntry, parse_search_manifest, search_manifest_shape_hint,
    zero_hit_entries,
};
pub use session::{Session, SessionOutcome};
pub use skill::{Skill, SkillHookConfig, SkillHookEntry, SkillHooks, SkillStatus, SkillType};
pub use sort::{
    EntrySortField, EntrySortOptions, SortOrder, TaskSortField,
    TaskSortOptions,
};
pub use spec::{Spec, SpecStatus, SpecType};
pub use task::{
    DeliveryBoundary, PublishedDelivery, MergeCiAdmission, NoDeliveryCloseIntent, PremergeRepair, acceptance_digest, PortablePremergeApproval, PortableTestReceipt,
    AuthorizedMergeSource, DeliveryMode, EpicBranchOrigin, FactoryBranchStart, IntegrationBatchEvidence, EvidenceOnlyEvidence, NegativeResultEvidence, PreCloseHookEvidence, Priority, QaWalkCadence,
    TASK_EXECUTION_STATE_MAX_BYTES, TRACKING_ONLY_EPIC_LABEL, SourceClaimOverride, SplitTakeoverAuthorization, Task, TaskAnsweredBlocker, TaskBlockedHold, TaskCloseRefusal, TaskMergeHold, TaskDeliverables, TaskDepth, TaskDoor, TaskRisk,
    TaskStatus, TaskTerminalOutcome, TaskType, WorkTarget, merge_task_execution_state_patch,
    normalize_proof_targets, parse_proof_targets, proof_targets_to_string,
    validate_task_execution_state,
};
pub use task_baseline::TaskBaseline;
pub use theme_config::{ThemeConfig, ThemeMode, ThemeVariant};
pub use verification::{
    FindingLikelihood, FindingReach, FindingSeverity, FindingTriage, IssueSeverity, ReviewImpact, PeerPremergeAttestation, PeerPremergeReceipt, RepositoryProofBoundary, Verification, VerificationDispatch,
    VerificationDispatchState, VerificationIssue, VerificationProofBoundary,
    VerificationProvenance, VerificationReceipt, VerificationRecoveryAction, VerificationStatus, VerificationType,
    VerifierCapability, review_issue_blocks_today, review_issue_is_known_limit,
};
pub use worktree::{GitContext, Worktree, WorktreeStatus};

// Re-export error types
pub use error::{Result, TypeError};

#[cfg(test)]
mod tests {
    use super::CAS_VERSION;

    #[test]
    fn cas_version_matches_package_version_and_is_semver() {
        // Cargo validates the manifest version as SemVer before exporting it.
        assert_eq!(CAS_VERSION, env!("CARGO_PKG_VERSION"));
        assert_ne!(CAS_VERSION, "");
    }
}
