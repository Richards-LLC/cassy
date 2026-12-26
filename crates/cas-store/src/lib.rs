#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Storage abstraction for CAS
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-code` and `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-store --lib -E 'test(=task_store::tests::test_task_crud)'`.
//!
//! This crate provides a unified storage interface for all CAS data types:
//!
//! - [`Store`] - Entry (memory) storage operations
//! - [`RuleStore`] - Rule storage operations
//! - [`TaskStore`] - Task and dependency storage operations
//! - [`SkillStore`] - Skill storage operations
//! - [`CodeStore`] - Code file and symbol storage operations
//!
//! # Implementations
//!
//! - **SQLite** (`SqliteStore`, `SqliteRuleStore`, etc.) - Primary backend,
//!   uses WAL mode for good read concurrency
//! - **Markdown** (`MarkdownStore`, `MarkdownRuleStore`) - Legacy file-based
//!   storage with YAML frontmatter
//!
//! # Concurrency
//!
//! All SQLite stores share a process-level connection pool (`shared_db`) to
//! minimize connection count. A 5-second busy timeout plus application-level
//! retry with exponential backoff handles concurrent access from multiple
//! agents in factory mode.

use chrono::{DateTime, Utc};
use std::time::Duration;

/// Busy timeout for SQLite connections to handle concurrent access.
/// When multiple agents try to write simultaneously, SQLite will wait
/// up to this duration before returning SQLITE_BUSY.
///
/// Reduced from 30s to 5s — application-level retry with exponential
/// backoff (in `shared_db::with_write_retry`) handles longer contention.
pub const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

cas_types::mark_unit_test_process!();

pub mod lane_guard;
pub mod project_hold;
pub mod release_reconcile_store;
pub mod shared_db;
pub mod task_note_markers;
pub mod wait_budget;
pub mod worker_task_queue_store;

mod accepted_proposal_store;
mod agent_identity;
mod agent_store;
mod artifact_store;
mod code_index_purge;
mod code_store;
mod code_vector_store;
mod commit_link_store;
pub mod communication_slo;
mod delegation_receipt_store;
mod delivery_cycle;
mod delivery_reasons;
mod delivery_store;
mod entity_store;
mod epic_split_store;
pub mod error;
mod event_store;
mod external_task_dependency_store;
mod external_verification_gate;
mod file_change_store;
mod fts_query;
mod hash_id;
mod history_provenance;
mod history_store;
mod knowledge_store;
mod loop_store;
pub mod markdown;
mod prompt_queue_store;
mod prompt_store;
mod qa_batch_store;
mod qa_pass_store;
mod quality_event_store;
mod reminder_store;
pub mod retention;
mod retrieval_store;
mod rule_candidate_store;
mod skill_store;
mod spawn_queue_store;
mod spec_store;
mod sqlite;
mod sqlite_code_store;
mod supervisor_queue_store;
mod surfaced_artifact_store;
mod task_store;
pub mod trace_archive;
pub mod tracing;
mod repair_limit;
mod verification_hold;
mod verification_store;
mod version_store;
mod worktree_store;

// Mock stores for testing
#[cfg(test)]
pub mod mock;

// Worktree lease tests (TDD)
#[cfg(test)]
mod worktree_lease_test;

// Re-export error types
pub use error::{REPEAT_REVIEW_RULE_ID, Result, StoreError};

pub use trace_archive::{
    ArchivedTrace, ArchivedTraceRecord, DEFAULT_TRACE_ARCHIVE_MAX_BYTES, RecordingArchive,
    RecordingFtsEntry, TraceArchiveEviction, TraceArchiveStats, enforce_trace_archive_size,
    list_archived_traces, prune_trace_archives, sample_archived_traces, trace_archive_stats,
    write_jsonl_archive,
};

// Agent store for multi-agent coordination
pub use agent_identity::{resolve_agent_identity, task_assignee_matches_agent};
pub use agent_store::{
    AGENT_SCHEMA, AGENT_SESSION_END_SCHEMA, AgentStore, LeaseHistoryEntry, SqliteAgentStore,
    factory_name_extends,
    continuity::{
        InheritedOpenAsk, SessionEnd as SupervisorLaneSnapshot, match_inherited_asks_in_reply,
        match_inherited_terminal_prompt, same_registration, strip_cas_reply_prefix,
    },
};

// Event store for activity tracking (sidecar)
pub use event_store::{
    EVENT_PRUNE_MAX_BATCH, EVENT_SCHEMA, EventPruneReport, EventStore, SqliteEventStore,
    TELEMETRY_EVENT_TYPES, prune_telemetry_events, record_event_with_conn,
};

// Code store for indexed source code
pub use accepted_proposal_store::{
    ACCEPTED_PROPOSAL_SCHEMA_STATEMENTS, accepted_proposal_target, accepted_proposal_targets,
    record_accepted_proposal_target,
};
pub use artifact_store::{
    ARTIFACT_PREVIEW_SOURCE_SCHEMA, ARTIFACT_REVOCATION_SCHEMA_STATEMENTS, ARTIFACT_SCHEMA,
    ARTIFACT_SCHEMA_STATEMENTS, ARTIFACT_SESSION_PUBLICATION_SCHEMA, ArtifactRevocation,
    ArtifactSessionPublisher, NewArtifact, PublishedArtifact, SqliteArtifactStore,
    list_task_artifacts_with_conn, looks_like_signed_upload_url,
};
pub use code_index_purge::{
    BatchedWrites, CODE_WRITE_DEFAULT_BATCH, CODE_WRITE_MAX_BATCH, CodeIndexPurgeStats,
    PurgeSymbol, RepositoryScope, ScanReceiptScope, SqliteCodeIndexPurge, WriteBatching,
};
pub use code_store::CodeStore;
pub use code_vector_store::{
    CODE_VECTOR_SCHEMA, CODE_VECTOR_SCHEMA_STATEMENTS, CodeIndexState, CodeVectorCoverage,
    CodeVectorReconcile, CodeVectorStats, CodeVectorWork, SqliteCodeVectorStore,
    is_retryable_vector_failure,
};
pub use delegation_receipt_store::{
    DELEGATION_RECEIPT_SCHEMA, DelegationBudget, DelegationReceipt, DelegationReceiptState,
    DelegationReserveOutcome, DelegationReserveRequest, DelegationVerdict,
    SqliteDelegationReceiptStore,
};
pub use delivery_cycle::{
    DELIVERY_CYCLE_SCHEMA, DeliveryCycle, current_delivery_cycle, current_delivery_cycle_with_conn,
    delivery_cycle_id, delivery_cycles, delivery_cycles_with_conn, first_park_at, backfill_delivery_cycles,
};
pub use delivery_reasons::{
    DELIVERY_REASON_SCHEMA, DeliveryReason, DeliveryReasonRow, ReasonSpan, delivery_reasons_for_task,
    delivery_reasons_in_window, format_delivery_timeline, note_delivery_reason,
    note_delivery_reason_with_conn, reason_spans, record_delivery_reason_with_conn,
    unnamed_delivery_transitions,
};
pub use delivery_store::{
    DELIVERY_SCHEMA, build_worker_completion_receipt, build_worker_completion_receipt_in_cycle,
    clear_pending_observed_delivery_merge,
    create_worker_delivery, create_worker_delivery_with_dispatch,
    create_worker_delivery_with_dispatch_for_lease, create_worker_delivery_with_dispatch_for_lease_at_repository, get_latest_worker_delivery,
    get_worker_delivery_by_receipt, has_pending_observed_delivery_merge,
    list_worker_delivery_events, observed_delivery_merges, observed_delivery_merges_into, observed_delivery_merges_with_conn, record_observed_delivery_merge,
    ObservedDeliveryMerge,
    record_pending_observed_delivery_merge, transition_worker_delivery,
    transition_worker_delivery_verification_with_conn, worker_delivery_transaction_id,
};
pub use epic_split_store::{
    EPIC_SPLIT_DECISION_SCHEMA_STATEMENTS, EPIC_SPLIT_RELEASE_SCHEMA_STATEMENTS,
    EPIC_SPLIT_SCHEMA_STATEMENTS, EpicSplit, SplitDirection, SplitState, decide_epic_split,
    decide_epic_split_by, finish_epic_split_work, get_epic_split, insert_epic_split,
    list_epic_split_child_releases, list_epic_splits, mark_epic_split_child_released,
    open_epic_splits, pending_epic_split_work,
};
pub use external_verification_gate::{
    EXTERNAL_PRODUCTION_VERIFICATION_GATE, ExternalVerificationOutcome,
    ExternalVerificationRequest, GateAssessment, RequiredCheck, assess_response,
    assessment_for_outcome, authorize_request, record_assessment,
};
pub use qa_batch_store::{
    BRANCH_RECOVERY_COMPLETED, BRANCH_RECOVERY_INCOMPLETE, BranchRecovery, branch_recovery,
    ProductionCandidate, ProductionCarry, QA_BATCH_RECEIPT_SCHEMA, QA_BATCH_SCHEMA_STATEMENTS, QaBatchReceipt,
    RELEASE_TAG_VERDICT_SCHEMA, RELEASE_VERDICT_SCHEMA,
    defer_qa_batch_evidence, get_qa_batch_receipt,
    has_qa_batch_deferral, import_qa_batch_receipt,
    list_qa_batch_receipts, pending_qa_batch_deferrals, production_qa_batch_deferrals, qa_batch_receipts_for_task,
    qa_task_implementation_actors,
    record_qa_batch_receipt, release_verdicts_for_task,
};
pub use qa_pass_store::{
    import_qa_pass, NewQaPass, QA_PASS_SCHEMA_STATEMENTS, QaPassOpen, assert_may_review_qa_task, carry_qa_pass,
    claim_qa_pass, latest_failed_qa_reviewers, latest_qa_pass, list_qa_passes, open_qa_pass,
    open_qa_pass_reporting_superseded, release_qa_claim_for_reviewer, release_qa_claim_for_task,
    resolve_qa_pass, satisfying_qa_pass_for_head, satisfying_qa_passes, set_qa_task, waive_qa_pass,
    withdraw_open_qa_pass, withdraw_qa_pass_for_qa_task, waive_qa_pass_reporting_superseded,
    obsolete_qa_task_passes, qa_task_has_current_round, qa_walk_open_on_head,
};
pub use quality_event_store::{
    CheckOutcome, CheckStage, FeedbackSource, FeedbackVerdict, InterventionKind, NewQualityEvent,
    QUALITY_EVENT_BATCH_LIMIT, QUALITY_EVENT_SCHEMA_STATEMENTS, QualityEvent, QualityEventWire,
    EstimateReference, ReviewEvidence, TurnSpend, is_slug, QualityPayload, WakeChannel, TurnAction, TurnFailure, QUALITY_EVENT_TURN_UPGRADE_STATEMENTS, QUALITY_EVENT_FRICTION_UPGRADE_STATEMENTS, QUALITY_EVENT_ESTIMATE_UPGRADE_STATEMENTS, FrictionSource, ensure_quality_event_schema, import_quality_events,
    normalize_release_version, quality_event_by_id, quality_events_after, quality_events_between, quality_report_history,
    quality_open_estimates, quality_check_samples, quality_check_samples_since, quality_checks_between, quality_events_for_task, quality_interventions_since, quality_release_events,
    record_quality_event, quality_event_recorded, sanitize_quality_link, sanitize_quality_title,
};
pub use rule_candidate_store::{
    RULE_CANDIDATE_MATCH, RULE_CANDIDATE_SCHEMA_STATEMENTS, RuleCandidate, RuleCandidateOccurrence,
    list_rule_candidates, observe_rule_candidate, rule_candidate_similarity,
    similar_rule_candidates,
};
pub use sqlite_code_store::{CODE_SCHEMA, SqliteCodeStore};

// Entity store for knowledge graph feature
pub use entity_store::{ENTITY_SCHEMA, SqliteEntityStore};
pub use external_task_dependency_store::{
    EXTERNAL_TASK_DEPENDENCY_SCHEMA, ExternalTaskDependencyProjection, ExternalTaskDependencyStore,
};

// Structural git-history index (EPIC cas-6212 / cas-7a21): commits, their
// touched files, and the walker watermark.
pub use history_store::{
    CoChangedFile, DOC_KIND_CHANGELOG, DOC_KIND_COMMENT, DOC_KIND_ISSUE, DOC_KIND_PR,
    EPOCH_KIND_BINARY_INSTALL, EPOCH_KIND_DAEMON_LAST_HEARTBEAT, EPOCH_KIND_DAEMON_START,
    EpochBackfill, HISTORY_DOCS_SCHEMA, HISTORY_DOCS_SCHEMA_STATEMENTS, HISTORY_EPOCHS_SCHEMA,
    HISTORY_EPOCHS_SCHEMA_STATEMENTS, HISTORY_FTS_STATEMENTS, HISTORY_SCHEMA,
    HISTORY_SCHEMA_STATEMENTS, HISTORY_SYMBOL_UNCERTAIN_LIMIT, HistoryCommit, HistoryCommitFile,
    HistoryCommitHit, HistoryCommitSymbol, HistoryDoc, HistoryEpoch, HistoryIndexState,
    HistoryQuery, HistoryStore, ObservationCounts, ProvenanceCoverage, SOURCE_CHANGELOG,
    SOURCE_EMBEDDINGS, SOURCE_GIT, SOURCE_GITHUB, SqliteHistoryStore, SymbolMapping, SymbolRange,
};

// Commit → task / session provenance resolution (EPIC cas-6212 / cas-519f,
// spec §5): the link_method vocabulary, the confidence ladder, and the
// variable-width prefix matcher §5.2 requires.
pub use history_provenance::{
    CandidateClass, CommitProvenance, EdgeHealth, FULL_SHA_LEN, HEAD_SHA_STUB,
    LINK_METHOD_FACTORY_ANCHOR, LINK_METHOD_HOOK_OBSERVED, LINK_METHOD_INDEXER_WORKER_EVENT,
    LINK_METHOD_TASK_NOTE, LINK_METHOD_WORKER_EVENT_EXACT, LINK_METHOD_WORKER_EVENT_PREFIX,
    LinkConfidence, MIN_PREFIX_LEN, ProvenanceLink, candidate_matches, classify_candidate,
};

// Knowledge store for LLM-distilled repo prose (EPIC cas-7d31 / cas-cbf1):
// markdown bodies on disk, index + content-hash source ledger in cas.db.
pub use knowledge_store::{
    DiskSource, IngestBatch, IngestReason, IngestReport, KNOWLEDGE_DIR_NAME,
    KNOWLEDGE_PAGE_ATTRIBUTION_STATEMENTS, KNOWLEDGE_PAGE_TOMBSTONE_STATEMENTS, KNOWLEDGE_SCHEMA,
    KNOWLEDGE_SCHEMA_STATEMENTS, KnowledgeHit, KnowledgePage, KnowledgePageOrigin,
    KnowledgePageTombstone, KnowledgeSource, KnowledgeStore, PageWrite, PendingSource,
    SourceClassification, SourceOutcome, SourceStatus, SqliteKnowledgeStore, TombstoneApplyOutcome,
    blake3_hex, canonical_rel_path, classify_sources, hash_source_file, slugify,
};

// Loop store for iteration loops
pub use loop_store::{LOOP_SCHEMA, LoopStore, SqliteLoopStore};

// Verification store for task quality gates
pub use verification_store::{
    IssuedVerifierCapability, ParentDependencyUpdate, ProofScopeCorrectionOutcome,
    REQUEST_CHANGES_AUDIT_PREFIX, ReopenedChangesOutcome,
    RequestChangesBoundary, RequestChangesOutcome,
    SqliteVerificationStore,
    VERIFICATION_DISPATCH_OWNER_FACTORY_SESSION_STATEMENT, VERIFICATION_DISPATCH_OWNER_MACHINE_STATEMENT,
    VERIFICATION_DISPATCH_REPOSITORY_PROOF_STATEMENT, VERIFICATION_DISPATCH_REVIEWED_PROOF_STATEMENT,
    VERIFICATION_DURATION_SOURCE_STATEMENT,
    VERIFICATION_SCHEMA, VERIFICATION_ISSUE_TRIAGE_STATEMENT, VERIFICATION_ISSUE_IMPACT_STATEMENT,
    VERIFICATION_STATUS_DETAIL_STATEMENT, VERIFICATION_STATUS_NORMALIZE_STATEMENT, VERIFIER_CAPABILITY_TTL_MINUTES,
    VerificationStore, add_system_verification, add_verification_with_conn,
    adopt_orphaned_verification_dispatches, adopt_retired_verification_dispatch, bind_server_verifier_handoff,
    create_verification_dispatch_reviewing_with_conn, verification_dispatch_reviewed_proof_with_conn,
    bind_server_verifier_handoff_and_register_child, bind_verifier_capability, issue_and_bind_server_verifier_handoff,
    cancel_unbound_server_verifier_handoff, claim_verification_dispatch,
    claim_verification_dispatch_bound, consume_server_verifier_handoff_with_conn,
    consume_verifier_capability_with_conn, consume_current_premerge_verifier_handoff_with_conn, correct_parked_delivery_execution_note,
    correct_parked_delivery_proof_scope, correct_parked_delivery_proof_scope_with_parent_move,
    correct_parked_delivery_proof_targets, carry_forward_approved_verification,
    create_verification_dispatch, create_verification_dispatch_bound,
    create_verification_dispatch_bound_with_conn, expired_verification_dispatches,
    unlaunched_pending_verification_dispatches,
    extend_verification_dispatch_deadline,
    current_verification, get_latest_verification_dispatch, get_latest_verification_dispatch_with_conn,
    get_verification_dispatch, get_verification_dispatch_with_conn, get_verification_for_dispatch,
    get_verification_for_dispatch_with_conn,
    has_active_verification_dispatch, import_peer_premerge_verification, is_already_reopened_delivery,
    latest_verification_dispatch_states, premerge_repair_amended_with_conn,
    premerge_repair_criteria_amended, premerge_repair_named_artifacts,
    record_changes_for_reopened_task,
    verification_dispatch_is_stale, inspect_bound_server_verifier_handoff,
    inspect_verifier_capability, invalidate_verification_dispatch_and_reopen_task_exact,
    invalidate_verification_dispatch_for_new_cycle, invalidate_verification_dispatch_for_proof_drift,
    release_failed_verifier_dispatch,
    AUTOMATIC_PREMERGE_OWNER_KEY, recover_expired_dead_verifier_dispatch,
    invalidate_verification_dispatch_for_repository_drift, issue_server_verifier_handoff,
    issue_server_verifier_handoff_with_secret, issue_verifier_capability,
    reopen_closed_task_atomic, reopen_terminal_task_atomic, request_changes_audit_note,
    request_changes_for_parked_delivery, request_changes_for_parked_delivery_with_merge_sources,
    request_changes_for_observed_delivery, request_changes_for_reviewed_delivery,
    auto_return_premerge_rejection,
    resolve_verification_dispatch_for_add,
    resolve_verification_dispatch_for_add_with_conn, resolve_verification_dispatch_with_conn,
    retry_verification_dispatch_after_error_with_conn, recover_errored_verification_dispatch_with_conn,
    save_verification_issues_with_conn, timeout_verification_dispatch, update_system_verification,
};
pub use repair_limit::{MAX_FAILED_ROUNDS, RepairLimit, repair_limit};
pub use verification_hold::{
    ReviewPrerequisite, end_held_verification_dispatch_with_conn, record_review_prerequisite_with_conn, review_prerequisite,
};

// Worktree store for git worktree tracking
pub use worktree_store::{SqliteWorktreeStore, WORKTREE_SCHEMA, WorktreeStore};

mod known_repo_store;
pub use known_repo_store::{KnownRepo, KnownRepoBinding, KnownRepoStore, SqliteKnownRepoStore};

// Supervisor queue store for factory sessions
pub use supervisor_queue_store::{
    AlarmClass, NotificationPriority, NotifyIdempotentResult, SqliteSupervisorQueueStore,
    SupervisorNotification, SupervisorQueueStore,
};

pub use surfaced_artifact_store::{
    NewSkillInvocation, SKILL_IMPACT_OBSERVATIONAL_CAVEAT, SKILL_INVOCATIONS_SCHEMA_STATEMENTS,
    SURFACED_ARTIFACT_SCHEMA, SURFACED_ARTIFACT_SCHEMA_STATEMENTS, SkillCatalogMember,
    SkillCohortMetrics, SkillImpactCoverage, SkillImpactStratum, SkillImpactV2Entry,
    SkillImpactV2Report, SkillSourceKind, SkillTriggerChannel, SqliteSurfacedArtifactStore,
    SurfacedArtifact, SurfacedArtifactImpact, VerifiedSkillRead, agy_shell_hook_call_id,
    agy_shell_transcript_call_id, canonical_shell_call_id, estimate_bytes_tokens,
    extract_shell_skill_reads, normalize_skill_resource_path, parse_verified_skill_path,
    shell_command_sha256, skill_invocation_event_key,
};

// Prompt queue store for supervisor → worker communication
// (includes enqueue outcomes for message dedup and cas-ecff lifecycle outbox)
pub use prompt_queue_store::{
    DeliveryClass, delivery_class, is_state_kind, state_kind_name, AdmissionOutcome, RecipientDelivery, BudgetedSurface, ClaimToken, ConfirmationSource, DeliveryRetryState, DeliveryStage,
    EnqueueIdempotentResult, EnqueueOutcome, HOOK_SURFACE_BUDGET_CHARS,
    CommanderReceipt, HOOK_SURFACE_ROW_OVERHEAD_CHARS, HookDrain, InboxHandoffState, MessageDeliveryReport,
    MessageStatus, NOTICE_DIGEST_KIND, OPERATOR_CLOUD_SCHEMA_STATEMENTS,
    PANE_DELIVERY_DETAIL_PREFIX, COMMANDER_TURN_SCHEMA_STATEMENTS, OPERATOR_DELIVERY_SCHEMA_STATEMENTS, OPERATOR_REPLY_RECEIPTS_SCHEMA_STATEMENTS,
    ObservationStatus, OperatorCloudBacklog, OperatorCloudClaim, OperatorCloudSettlement,
    OperatorCommandAdmission, OperatorDeliveryClaim, OperatorDeliveryEvent,
    OperatorDeliveryTransport, OperatorDrainLimits, OperatorDrainReport, OperatorFeedBinding,
    OperatorRelayReceipt, OperatorSealedBytes, OperatorStamp, OperatorTurn, OperatorTurnMetadata,
    PEER_COPY_KIND, POLL_NAMED_BODY_RENDERED, POLL_REDELIVERY_BODY_RENDERED,
    PROMPT_QUEUE_DEDUPE_SCHEMA_DETECT, PROMPT_QUEUE_HEALTH_SCHEMA_DETECT, PROMPT_QUEUE_STALE_TTL_SECS,
    PROMPT_RETRY_MAX_AGE_SECS, PendingReason, PromptQueueStore, PromptRetentionSweep,
    PromptRetryDisposition, QUIET_MESSAGE_MARKER, QueueOrigin, QueuedPrompt,
    RELAY_OPERATOR_ESCALATION_DEDUPE_PREFIX, RelayAlertState, RetriedPrompt,
    SqlitePromptQueueStore, SurfacingSource, secret_request_key, UndeliveredLifecycleRelay,
    WORKER_PEER_MESSAGE_BURST_LIMIT, WakeAttempt, WorkerPeerMessageEnqueue, fits_hook_surface,
    hook_surface_cost, inbox_signal_file_name, is_routing_id, migrate_prompt_queue_dedupe,
    missing_prompt_queue_columns,
    read_inbox_signal, repair_legacy_prompt_queue_schema, reply_confirms_delivered_message,
    session_routing_id,
};

// Reminder store for supervisor "Remind Me" feature
pub use reminder_store::{
    Reminder, ReminderExpiryOutcome, ReminderStatus, ReminderStore, ReminderTriggerType,
    SqliteReminderStore, expire_stale_bounded, format_cross_session_reminder_delivery,
    format_reminder_delivery, format_reminder_delivery_with_provenance, parse_reminder_delivery_id,
};

// Retrieval provenance and explicit outcome feedback
pub use retrieval_store::{
    DEFAULT_RETRIEVAL_POLICY, RETRIEVAL_ATTRIBUTION_AUTOMATIC, RETRIEVAL_ATTRIBUTION_EXPLICIT,
    RETRIEVAL_ATTRIBUTION_JUDGE, RETRIEVAL_SCHEMA, RETRIEVAL_SCHEMA_STATEMENTS,
    RelevanceSamplingReport, RetrievalAggregate, RetrievalEvidenceFunnel, RetrievalHitIdentity,
    RetrievalOutcome, RetrievalOutcomeEvent, RetrievalQuery, RetrievalSample, RetrievalStore,
    RollingInjectedPrecision, SqliteRetrievalStore,
};

// Spawn queue store for worker lifecycle commands
pub use spawn_queue_store::{
    SPAWN_QUEUE_SCHEMA, SpawnAction, SpawnLifecycle, SpawnLifecycleState, SpawnQueueStore,
    SpawnRequest, SqliteSpawnQueueStore, USAGE_LIMIT_EPISODE_SCHEMA,
};

// Prompt store for tracking user prompts (code attribution)
pub use prompt_store::{
    PROMPT_SCHEMA, PromptStore, SqlitePromptStore, add_prompt_with_conn,
    get_current_prompt_for_session,
};

// File change store for tracking AI-generated code changes (code attribution)
pub use file_change_store::{
    FILE_CHANGE_SCHEMA, FileChangeStore, SqliteFileChangeStore, add_file_change_with_conn,
};

// Commit link store for associating git commits with AI sessions (code attribution)
pub use commit_link_store::{
    COMMIT_LINK_LINK_METHOD_STATEMENTS, COMMIT_LINK_SCHEMA, CommitLinkStore, SqliteCommitLinkStore,
    add_commit_link_with_conn,
};

// Core stores
pub use markdown::{MarkdownRuleStore, MarkdownStore};
pub use skill_store::{SKILL_SCHEMA, SqliteSkillStore};
pub use spec_store::{SpecStore, SqliteSpecStore};
pub use sqlite::{ENTRIES_RULES_SCHEMA, SqliteRuleStore, SqliteStore};
pub use sqlite::memory_recall::{MEMORY_RECALL_SCHEMA, MemoryRecallScope, RecalledMemory};
pub use sqlite::memory_sync::{
    MEMORY_SYNC_SCHEMA, MemoryPageRecord, MemorySyncDraft, MemorySyncScope, MemorySyncState,
};
pub use sqlite::memory_revisions::{
    MEMORY_REVISION_SCHEMA, MemoryIdentity, MemoryRevision, StoredMemoryRevision,
};
pub use task_store::{
    FIXY_DRAFT_HOLD, MERGE_CI_RETRY_DIR, SqliteTaskStore, TASK_SCHEMA, clear_pending_verification_with_conn,
    retire_merge_ci_retry,
};
pub use version_store::{
    RULE_AND_SKILL_VERSIONS_SCHEMA_STATEMENTS, RULE_VERSIONS_SCHEMA_STATEMENTS, RuleVersion,
    SKILL_VERSIONS_SCHEMA_STATEMENTS, SkillVersion,
};

use cas_types::{
    Dependency, DependencyType, Entity, EntityMention, EntityType, Entry, RelationType,
    Relationship, Rule, Scope, Skill, SkillStatus, Task, TaskStatus, TaskType,
};
use serde_json::Value;

/// Runs on the transaction that writes entry, rule, skill or task `id`. `Err`
/// rolls the row back, so both are written or neither is.
pub type CommitStep = std::sync::Arc<dyn Fn(&rusqlite::Connection, &str) -> Result<()> + Send + Sync>;

/// Trait for entry storage operations
pub trait Store: Send + Sync {
    /// Initialize the store (create tables, etc.)
    fn init(&self) -> Result<()>;

    /// Generate a new unique entry ID
    fn generate_id(&self) -> Result<String>;

    /// Add a new entry
    fn add(&self, entry: &Entry) -> Result<()>;

    /// Get an entry by ID
    fn get(&self, id: &str) -> Result<Entry>;

    /// Get an archived entry by ID
    fn get_archived(&self, id: &str) -> Result<Entry>;

    /// Update an existing entry
    fn update(&self, entry: &Entry) -> Result<()>;

    /// Reinforce a memory read without treating it as a content edit.
    fn record_recall_access(&self, id: &str, promote: bool) -> Result<()> {
        let mut entry = self.get(id)?;
        entry.reinforce();
        if promote {
            entry.promote_tier();
        }
        self.update(&entry)
    }

    /// Update an entry only if its current lifecycle timestamp still equals
    /// `expected_updated_at`. On success, returns the new revision with the
    /// row as written; `None` is an optimistic-concurrency conflict. SQLite
    /// overrides this with a single conditional write; the legacy fallback
    /// preserves the precondition for backends without update metadata.
    fn update_if_unmodified(
        &self,
        entry: &Entry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<Option<(DateTime<Utc>, Entry)>> {
        if self.recent_timestamp(entry)? != expected_updated_at {
            return Ok(None);
        }
        self.update(entry)?;
        Ok(Some((self.recent_timestamp(entry)?, entry.clone())))
    }

    /// Delete an entry
    fn delete(&self, id: &str) -> Result<()>;

    /// List all active (non-archived) entries
    fn list(&self) -> Result<Vec<Entry>>;

    /// List active entries matching a scope and tag.
    ///
    /// Default falls back to list() + filter for non-SQLite stores; SQLite
    /// overrides with a query-layer filter for SessionStart hot paths.
    fn list_by_scope_and_tag(&self, scope: Scope, tag: &str) -> Result<Vec<Entry>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| e.scope == scope)
            .filter(|e| e.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(tag)))
            .collect())
    }

    /// List entries eligible for memory decay (not InContext or Archive tier).
    /// Default falls back to list() + filter; SQLite overrides with a filtered query.
    fn list_decayable(&self) -> Result<Vec<Entry>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| {
                e.memory_tier != cas_types::MemoryTier::InContext
                    && e.memory_tier != cas_types::MemoryTier::Archive
            })
            .collect())
    }

    /// List entries eligible for auto-pruning (low stability, not archived).
    /// Default falls back to list() + filter; SQLite overrides with a filtered query.
    fn list_prunable(&self, stability_threshold: f32) -> Result<Vec<Entry>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| e.stability < stability_threshold)
            .collect())
    }

    /// The N most recent entries, each with the timestamp it was ranked by.
    /// Both come from one read, so a concurrent edit cannot pair an entry's
    /// position with a later timestamp.
    fn recent_ranked(&self, n: usize) -> Result<Vec<(DateTime<Utc>, Entry)>>;

    /// Get the N most recent entries
    fn recent(&self, n: usize) -> Result<Vec<Entry>> {
        Ok(self.recent_ranked(n)?.into_iter().map(|(_, entry)| entry).collect())
    }

    /// Timestamp used to rank an entry returned by [`Store::recent`].
    ///
    /// Stores that do not track updates fall back to the creation time.
    fn recent_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        Ok(entry.created)
    }

    /// The clock cloud conflict resolution compares with a remote snapshot.
    /// Unlike [`Store::recent_timestamp`], every local write advances it,
    /// including feedback, review and tier changes.
    fn conflict_timestamp(&self, entry: &Entry) -> Result<DateTime<Utc>> {
        self.recent_timestamp(entry)
    }

    /// Archive an entry
    fn archive(&self, id: &str) -> Result<()>;

    /// Unarchive an entry
    fn unarchive(&self, id: &str) -> Result<()>;

    /// List all archived entries
    fn list_archived(&self) -> Result<Vec<Entry>>;

    /// List entries matching a specific branch (for worktree scoping)
    fn list_by_branch(&self, branch: &str) -> Result<Vec<Entry>>;

    /// List entries pending AI extraction
    fn list_pending(&self, limit: usize) -> Result<Vec<Entry>>;

    /// Mark an entry as extracted (no longer pending)
    fn mark_extracted(&self, id: &str) -> Result<()>;

    /// List entries in the in-context tier (always injected)
    fn list_pinned(&self) -> Result<Vec<Entry>>;

    /// List entries with positive feedback score, ordered by score descending
    fn list_helpful(&self, limit: usize) -> Result<Vec<Entry>>;

    /// List entries for a specific session
    fn list_by_session(&self, session_id: &str) -> Result<Vec<Entry>>;

    /// List learning entries that haven't been reviewed yet
    /// Used by the learning review hook to find entries needing analysis
    fn list_unreviewed_learnings(&self, limit: usize) -> Result<Vec<Entry>>;

    /// Mark an entry as reviewed (sets last_reviewed timestamp)
    fn mark_reviewed(&self, id: &str) -> Result<()>;

    /// List entries pending BM25/vector indexing (updated_at > indexed_at or indexed_at IS NULL)
    fn list_pending_index(&self, limit: usize) -> Result<Vec<Entry>>;

    /// Mark an entry as indexed (sets indexed_at to current timestamp)
    fn mark_indexed(&self, id: &str) -> Result<()>;

    /// Mark multiple entries as indexed in a single transaction
    fn mark_indexed_batch(&self, ids: &[&str]) -> Result<()>;

    /// Acknowledge entries from [`Store::list_pending_index`] as indexed in
    /// the form they were read. SQLite leaves a row edited since then pending.
    fn mark_entries_indexed(&self, indexed: &[Entry]) -> Result<()> {
        let ids: Vec<&str> = indexed.iter().map(|entry| entry.id.as_str()).collect();
        self.mark_indexed_batch(&ids)
    }

    /// Re-queue multiple entries for indexing by clearing their indexed time.
    fn mark_index_pending_batch(&self, ids: &[&str]) -> Result<()>;

    /// Get the .cas directory path
    fn cas_dir(&self) -> &std::path::Path;

    /// A handle on this store whose own writes run `step`, or `None` when its
    /// entries are not rows of the SQLite database `db`. Writes made through
    /// any other handle never run it.
    fn with_commit_step(&self, _db: &std::path::Path, _step: CommitStep) -> Option<Box<dyn Store>> {
        None
    }

    /// Close the store
    fn close(&self) -> Result<()>;
}

/// Trait for rule storage operations
pub trait RuleStore: Send + Sync {
    /// Initialize the store
    fn init(&self) -> Result<()>;

    /// Generate a new unique rule ID
    fn generate_id(&self) -> Result<String>;

    /// Add a new rule
    fn add(&self, rule: &Rule) -> Result<()>;

    /// Get a rule by ID
    fn get(&self, id: &str) -> Result<Rule>;

    /// Update an existing rule
    fn update(&self, rule: &Rule) -> Result<()>;

    /// Update a rule while recording optional actor and reason metadata.
    fn update_with_metadata(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let _ = (changed_by, change_note);
        self.update(rule)
    }

    /// Explicitly clear live stakeholder evidence while recording the other update fields.
    /// Missing evidence on an ordinary update must preserve the stored attribution.
    fn update_clearing_stakeholder(
        &self,
        _rule: &Rule,
        _changed_by: Option<&str>,
        _change_note: Option<&str>,
    ) -> Result<()> {
        Err(StoreError::Parse("explicit stakeholder clearing is unavailable for this store".into()))
    }

    /// Increment the number of times a rule was actually injected into
    /// context. Implementations with an atomic write path should override
    /// this method; the default preserves compatibility for lightweight
    /// stores and wrappers.
    fn increment_surface_count(&self, id: &str) -> Result<()> {
        let mut rule = self.get(id)?;
        rule.surface_count = rule.surface_count.saturating_add(1);
        self.update(&rule)
    }

    /// Retire only drafts created on/before the cutoff, atomically retaining history.
    /// Unversioned stores refuse rather than discard lifecycle evidence.
    fn retire_expired_drafts(
        &self, _cutoff: chrono::DateTime<chrono::Utc>, _change_note: &str,
    ) -> Result<Vec<Rule>> {
        Err(StoreError::Parse("draft rule retirement requires a versioned store".into()))
    }

    /// Delete a rule
    fn delete(&self, id: &str) -> Result<()>;

    /// Delete a rule as a lifecycle transition while recording metadata.
    fn delete_with_metadata(
        &self,
        id: &str,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let _ = (changed_by, change_note);
        self.delete(id)
    }

    /// List recorded rule states, newest first (including the latest mutation).
    fn list_versions(&self, _id: &str) -> Result<Vec<RuleVersion>> {
        Err(StoreError::Parse(
            "rule version history is unavailable for this store".to_string(),
        ))
    }

    /// Restore a recorded rule state, or the previous lifecycle version when None.
    fn restore_version(
        &self,
        _id: &str,
        _version: Option<i64>,
        _changed_by: Option<&str>,
        _change_note: Option<&str>,
    ) -> Result<()> {
        Err(StoreError::Parse(
            "rule version restore is unavailable for this store".to_string(),
        ))
    }

    /// List all rules
    fn list(&self) -> Result<Vec<Rule>>;

    /// List only proven rules (status = 'proven')
    fn list_proven(&self) -> Result<Vec<Rule>>;

    /// Proven rules that can auto-approve this tool, in proven-list order.
    fn list_proven_for_auto_approval(&self, tool: &str) -> Result<Vec<Rule>> {
        let mut rules = self.list_proven()?;
        rules.retain(|rule| rule.can_auto_approve() && rule.auto_approves_tool(tool));
        Ok(rules)
    }

    /// List critical rules (priority = 0, proven or draft)
    fn list_critical(&self) -> Result<Vec<Rule>>;

    /// See [`Store::with_commit_step`].
    fn with_commit_step(&self, _db: &std::path::Path, _step: CommitStep) -> Option<Box<dyn RuleStore>> {
        None
    }

    /// Close the store
    fn close(&self) -> Result<()>;
}

/// A check run on a write transaction's connection; `Err` carries the refusal.
pub type WriteGuard<'a> = dyn Fn(&rusqlite::Connection) -> std::result::Result<(), String> + 'a;

/// What [`TaskStore::remove_dependency_deleted_at`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyRemoval {
    Removed,
    Absent,
    /// The local edge was created after the deletion, so it stays.
    KeptNewer,
}

/// Trait for task storage operations
pub trait TaskStore: Send + Sync {
    /// Initialize the store (create tables, etc.)
    fn init(&self) -> Result<()>;

    /// Generate a new unique task ID (e.g., cas-a1b2)
    fn generate_id(&self) -> Result<String>;

    /// Add a new task
    fn add(&self, task: &Task) -> Result<()>;

    /// Add a task and bind a generic durable mutation receipt in the same
    /// store transaction. Stores that cannot provide that atomic boundary
    /// must reject the operation instead of degrading to `add` followed by a
    /// separate receipt write.
    fn add_with_mutation_receipt(&self, _task: &Task, _receipt_id: &str) -> Result<()> {
        Err(StoreError::Other(
            "atomic task mutation receipts are unsupported by this store".to_string(),
        ))
    }

    /// Bind a mutation receipt to the row's current revision. A syncing
    /// wrapper uses it to publish a lifecycle write that another store module
    /// committed directly (cas-a836).
    fn record_mutation_receipt(&self, _task_id: &str, _receipt_id: &str) -> Result<()> {
        Err(StoreError::Other(
            "task mutation receipts are unsupported by this store".to_string(),
        ))
    }

    /// Queue the row's current state for cloud sync after a write that
    /// bypassed this store, such as `request_changes` (cas-a836). Stores
    /// without cloud sync have nothing to publish.
    fn publish_current_row(&self, _task_id: &str) -> Result<()> {
        Ok(())
    }

    /// Canonical project identity attached to this store, when available.
    /// Used by shared context builders that cannot depend on the CLI's cloud
    /// configuration module.
    fn project_id(&self) -> Option<&str> {
        None
    }

    /// Atomically create a task and its initial dependencies.
    ///
    /// The default implementation is non-transactional and exists for compatibility with
    /// wrapper stores. Concrete stores with transactional support should override this.
    fn create_atomic(
        &self,
        task: &Task,
        blocked_by: &[String],
        epic_id: Option<&str>,
        created_by: Option<&str>,
    ) -> Result<()> {
        let now = chrono::Utc::now();

        if let Some(epic_id) = epic_id.filter(|id| !id.trim().is_empty()) {
            let epic_task = self.get(epic_id)?;
            if epic_task.task_type != TaskType::Epic {
                return Err(StoreError::Parse(format!(
                    "Task {} is not an epic (type: {})",
                    epic_id, epic_task.task_type
                )));
            }
        }

        self.add(task)?;

        for blocker_id in blocked_by
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
        {
            self.add_dependency(&Dependency {
                from_id: task.id.clone(),
                to_id: blocker_id.to_string(),
                dep_type: DependencyType::Blocks,
                created_at: now,
                created_by: created_by.map(ToString::to_string),
            })?;
        }

        if let Some(epic_id) = epic_id.filter(|id| !id.trim().is_empty()) {
            self.add_dependency(&Dependency {
                from_id: task.id.clone(),
                to_id: epic_id.to_string(),
                dep_type: DependencyType::ParentChild,
                created_at: now,
                created_by: created_by.map(ToString::to_string),
            })?;
        }

        Ok(())
    }

    /// Atomically create a task, its initial dependencies, and a generic
    /// durable mutation receipt.
    fn create_atomic_with_mutation_receipt(
        &self,
        _task: &Task,
        _blocked_by: &[String],
        _epic_id: Option<&str>,
        _created_by: Option<&str>,
        _receipt_id: &str,
    ) -> Result<()> {
        Err(StoreError::Other(
            "atomic task mutation receipts are unsupported by this store".to_string(),
        ))
    }

    /// Get a task by ID
    fn get(&self, id: &str) -> Result<Task>;

    /// Read the compact structured execution state for a task. `None` is the
    /// backward-compatible result for tasks that have never received state.
    fn get_execution_state(&self, task_id: &str) -> Result<Option<Value>>;

    /// Apply one validated JSON merge patch to a task's execution state and
    /// return the resulting sparse object. Null fields are deleted.
    fn patch_execution_state(&self, task_id: &str, patch: &Value) -> Result<Value>;

    /// Update an existing task.
    ///
    /// `updated_at` is **store-owned**: the store stamps it from its own clock
    /// and the caller's `task.updated_at` is ignored on this path. The stamp
    /// that was actually persisted is returned so callers never have to guess
    /// it with a second clock read.
    /// Unconditional local writes with a different clock preserve stored note
    /// blocks and append missing incoming blocks. Read the current row before
    /// intentionally replacing notes; guarded and replicated writes use their
    /// existing compare-and-swap contract.
    ///
    /// Every other field is saved only if it differs from the row `task` was
    /// read from (cas-d209), so an edit made meanwhile stays. A field both
    /// sides changed to different values refuses the save and is named, and so
    /// is moving a task to in progress after its assignee changed. Saving an
    /// unmodified older copy therefore does not restore it. A task that
    /// was not read from the store is refused if it differs from the row;
    /// `update_if_current` takes one. Replicated writes still replace the row.
    ///
    /// cas-ec74: deriving a lifecycle-notification occurrence from
    /// `task.updated_at` after calling `update()` compares two different clock
    /// reads and can never match the stored row. Derive it from this return
    /// value instead (see `supervisor_push::occurrence_from_updated_at`).
    ///
    /// The one sanctioned exception is
    /// `SqliteTaskStore::reopen_exact_with_conn`, where a caller-supplied
    /// timestamp is an explicit optimistic-concurrency key rather than a
    /// general write path.
    fn update(&self, task: &Task) -> Result<DateTime<Utc>>;

    /// Apply a local read-modify-write only while the expected status and
    /// store-owned clock still match. Refusal has no row, event or receipt
    /// effects. Unlike replication, this may advance an active local delivery.
    fn update_if_current(&self, task: &Task, expected: &Task) -> Result<DateTime<Utc>> {
        self.update_if_current_with_mutation_receipt(task, expected, "")
    }

    /// The same guarded write, with its durable receipt in the transaction.
    /// Implementations without atomic support must fail closed.
    fn update_if_current_with_mutation_receipt(
        &self,
        _task: &Task,
        _expected: &Task,
        _receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "atomic guarded task updates are unsupported by this store".into(),
        ))
    }

    /// `update_if_current`, with `guard` run on the write transaction's own
    /// connection once the expected row is confirmed and before it is
    /// written. A guard `Err` writes nothing and returns
    /// `StoreError::WriteGuardRefused`, so no other writer can change what the
    /// guard read between its check and the write.
    fn update_if_current_guarded(
        &self,
        task: &Task,
        expected: &Task,
        guard: &WriteGuard<'_>,
    ) -> Result<DateTime<Utc>> {
        self.update_if_current_guarded_with_mutation_receipt(task, expected, "", guard)
    }

    /// The same guarded write, with its durable receipt in the transaction.
    /// Implementations that cannot run the guard in the transaction must
    /// fail closed.
    fn update_if_current_guarded_with_mutation_receipt(
        &self,
        _task: &Task,
        _expected: &Task,
        _receipt_id: &str,
        _guard: &WriteGuard<'_>,
    ) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "atomic guarded task updates are unsupported by this store".into(),
        ))
    }

    /// Apply a replicated row only if the expected local clock still matches.
    /// Lifecycle changes are also refused while a local delivery transaction
    /// owns the task. An active execution lease protects InProgress from
    /// replicated Open or nonterminal assignee replacement/clearing.
    /// `None` means no mutation (no events, receipts or clock
    /// bump). Successful writes use the ordinary store-owned clock.
    ///
    /// This sync-only path does not stage an outbound sync intent. Stores that
    /// cannot perform the checks and write atomically must fail closed.
    fn update_from_sync(&self, _task: &Task, _expected: &Task) -> Result<Option<DateTime<Utc>>> {
        Err(StoreError::Other(
            "atomic sync task updates are unsupported by this store".to_string(),
        ))
    }

    /// Update a task and bind a generic durable mutation receipt in the same
    /// store transaction.
    fn update_with_mutation_receipt(
        &self,
        _task: &Task,
        _receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "atomic task mutation receipts are unsupported by this store".to_string(),
        ))
    }

    /// Append one already-formatted note without exposing a stale
    /// read-modify-write window to concurrent callers.
    fn append_note(&self, task_id: &str, formatted_note: &str) -> Result<DateTime<Utc>>;

    /// Append marker-bearing text prepared by artifact publication or the
    /// server-attested proposal renderer. Never pass caller text here.
    /// A timestamped artifact receipt replaces its exact raw copy atomically.
    fn append_trusted_note(&self, _task_id: &str, _formatted_note: &str) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "trusted task-note append is unsupported by this store".into(),
        ))
    }

    /// [`Self::append_trusted_note`] for a note that a pull restores. Restoring
    /// is not a new edit, so `updated_at` stays: a stamp from this machine made
    /// the owner's next lifecycle row look stale (GH #2105).
    fn append_synced_note(&self, task_id: &str, formatted_note: &str) -> Result<()> {
        self.append_trusted_note(task_id, formatted_note).map(drop)
    }

    /// See [`Store::with_commit_step`]. Runs on `add` and `create_atomic`, and
    /// on the updates that replace a row. A delete and a link write run it
    /// before they change anything, so it can read what they replace; a link
    /// write passes the task the link starts from.
    fn with_commit_step(&self, _db: &std::path::Path, _step: CommitStep) -> Option<Box<dyn TaskStore>> {
        None
    }

    fn append_trusted_note_with_mutation_receipt(
        &self,
        _task_id: &str,
        _formatted_note: &str,
        _receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "atomic trusted task-note append is unsupported by this store".into(),
        ))
    }

    /// Append one note and bind a generic durable mutation receipt in the same
    /// store transaction. Syncing wrappers use this to keep the local note and
    /// its outbox intent atomic.
    fn append_note_with_mutation_receipt(
        &self,
        _task_id: &str,
        _formatted_note: &str,
        _receipt_id: &str,
    ) -> Result<DateTime<Utc>> {
        Err(StoreError::Other(
            "atomic task note mutation receipts are unsupported by this store".to_string(),
        ))
    }

    /// cas-eda0: legacy green merge caller; newer callers name CI admission.
    fn record_green_merge(&self, task_id: &str, merge_commit: &str) -> Result<bool> {
        self.record_merge_admission(task_id, merge_commit, cas_types::MergeCiAdmission::Green)
    }

    /// Record a published merge and CI admission as one conditional write,
    /// only while the task is still a clean `awaiting_merge` park. Returns
    /// `false` when it is not (for example, its worker closed it meanwhile),
    /// so a concurrent close is never overwritten by a stale row.
    fn record_merge_admission(
        &self,
        _task_id: &str,
        _merge_commit: &str,
        _admission: cas_types::MergeCiAdmission,
    ) -> Result<bool> {
        Err(StoreError::Other(
            "conditional green-merge records are unsupported by this store".to_string(),
        ))
    }

    /// Delete a task
    fn delete(&self, id: &str) -> Result<()>;

    /// List tasks with optional status filter
    fn list(&self, status: Option<TaskStatus>) -> Result<Vec<Task>>;

    /// IDs owned by any named assignee in any supplied status. Empty filters
    /// match nothing. Assignee names are ASCII case-insensitive, like routing.
    /// SQLite overrides this to avoid decoding the project's task backlog.
    fn ids_by_assignees_and_statuses(
        &self,
        assignees: &[&str],
        statuses: &[TaskStatus],
    ) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        if assignees.is_empty() {
            return Ok(ids);
        }
        for status in statuses {
            for task in self.list(Some(*status))? {
                if assignees.iter().any(|name| cas_types::task_assignee_matches(task.assignee.as_deref(), "", name))
                    && !ids.contains(&task.id)
                {
                    ids.push(task.id);
                }
            }
        }
        Ok(ids)
    }

    /// Find a lane owner through the store's visibility policy, preferring a
    /// live epic over historical terminal records.
    fn epic_for_branch(&self, branch: &str) -> Result<Option<Task>> {
        self.epic_for_branch_excluding(branch, &[])
    }

    /// Narrow lane query with visibility exclusions supplied by wrappers.
    /// Database stores override this; the fallback supports in-memory stores.
    fn epic_for_branch_excluding(&self, branch: &str, excluded: &[String]) -> Result<Option<Task>> {
        Ok(self
            .list(None)?
            .into_iter()
            .filter(|task| {
                task.task_type == cas_types::TaskType::Epic
                    && task.branch.as_deref() == Some(branch)
                    && !excluded.contains(&task.id)
            })
            .min_by(|a, b| {
                a.is_terminal()
                    .cmp(&b.is_terminal())
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            }))
    }

    /// List the board and rows suppressed by a local visibility policy.
    /// Audit callers use the second collection to explain exclusions; ordinary
    /// board callers must continue using `list`. Both collections are disjoint.
    fn list_with_suppressed(&self, status: Option<TaskStatus>) -> Result<(Vec<Task>, Vec<Task>)> {
        Ok((self.list(status)?, Vec::new()))
    }

    /// List tasks that are ready to work on (open, not blocked)
    fn list_ready(&self) -> Result<Vec<Task>>;

    /// List ready tasks scoped to a project identity.
    fn list_ready_scoped(
        &self,
        project_id: Option<&str>,
        include_foreign: bool,
    ) -> Result<Vec<Task>> {
        let tasks = self.list_ready()?;
        if include_foreign {
            return Ok(tasks);
        }
        Ok(tasks
            .into_iter()
            .filter(|task| {
                task.origin_project.is_none()
                    || project_id.is_some_and(|project_id| {
                        task.origin_project.as_deref() == Some(project_id)
                    })
            })
            .collect())
    }

    /// List blocked tasks with their blockers
    fn list_blocked(&self) -> Result<Vec<(Task, Vec<Task>)>>;

    /// List blocked tasks scoped to a project identity. Blocker payloads are
    /// preserved so an explicitly requested foreign task remains diagnosable.
    fn list_blocked_scoped(
        &self,
        project_id: Option<&str>,
        include_foreign: bool,
    ) -> Result<Vec<(Task, Vec<Task>)>> {
        let blocked = self.list_blocked()?;
        if include_foreign {
            return Ok(blocked);
        }
        Ok(blocked
            .into_iter()
            .filter(|(task, _)| {
                task.origin_project.is_none()
                    || project_id.is_some_and(|project_id| {
                        task.origin_project.as_deref() == Some(project_id)
                    })
            })
            .collect())
    }

    /// List tasks with pending_verification=true (for PreToolUse jail check)
    fn list_pending_verification(&self) -> Result<Vec<Task>>;

    /// List tasks with pending_worktree_merge=true (for PreToolUse merge jail check)
    fn list_pending_worktree_merge(&self) -> Result<Vec<Task>>;

    /// Close the store
    fn close(&self) -> Result<()>;

    // Dependency operations

    /// Add a dependency between two items
    fn add_dependency(&self, dep: &Dependency) -> Result<()>;

    /// Remove a dependency
    fn remove_dependency(&self, from_id: &str, to_id: &str) -> Result<()>;

    /// Remove a dependency of a specific type (cas-6009).
    ///
    /// Returns `Ok(true)` if a dep of that type was found and deleted.
    /// Returns `Ok(false)` if no dep of that type exists between the two tasks.
    /// Leaves any deps of OTHER types between the same pair untouched.
    fn remove_dependency_of_type(
        &self,
        from_id: &str,
        to_id: &str,
        dep_type: DependencyType,
    ) -> Result<bool>;

    /// Apply a deletion recorded elsewhere at `deleted_at`: remove the edge
    /// only when it was created at or before then. SQLite compares and deletes
    /// in one write transaction, so an edge recreated meanwhile survives.
    fn remove_dependency_deleted_at(
        &self,
        from_id: &str,
        to_id: &str,
        dep_type: DependencyType,
        deleted_at: DateTime<Utc>,
    ) -> Result<DependencyRemoval> {
        let newer = self.get_dependencies(from_id)?.iter().any(|dep| {
            dep.to_id == to_id && dep.dep_type == dep_type && dep.created_at > deleted_at
        });
        if newer {
            return Ok(DependencyRemoval::KeptNewer);
        }
        Ok(match self.remove_dependency_of_type(from_id, to_id, dep_type)? {
            true => DependencyRemoval::Removed,
            false => DependencyRemoval::Absent,
        })
    }

    /// Get dependencies of a task (what it depends on)
    fn get_dependencies(&self, task_id: &str) -> Result<Vec<Dependency>>;

    /// Get dependents of a task (what depends on it)
    fn get_dependents(&self, task_id: &str) -> Result<Vec<Dependency>>;

    /// Get blocking dependencies (only type=blocks)
    fn get_blockers(&self, task_id: &str) -> Result<Vec<Task>>;

    /// Check if adding a dependency would create a cycle
    fn would_create_cycle(&self, from_id: &str, to_id: &str) -> Result<bool>;

    /// Get all dependencies in the system
    fn list_dependencies(&self, dep_type: Option<DependencyType>) -> Result<Vec<Dependency>>;

    /// Get all subtasks of a parent task (via Parent dependency)
    fn get_subtasks(&self, parent_id: &str) -> Result<Vec<Task>>;

    /// Get notes from sibling tasks (other subtasks of the same epic)
    /// Returns Vec<(task_id, title, notes)> for tasks with non-empty notes
    fn get_sibling_notes(
        &self,
        epic_id: &str,
        exclude_task_id: &str,
    ) -> Result<Vec<(String, String, String)>>;

    /// Get parent epic for a task (if it's a subtask)
    fn get_parent_epic(&self, task_id: &str) -> Result<Option<Task>>;
}

/// Trait for skill storage operations
pub trait SkillStore: Send + Sync {
    /// Initialize the store (create tables, etc.)
    fn init(&self) -> Result<()>;

    /// Generate a new unique skill ID (e.g., cas-sk01)
    fn generate_id(&self) -> Result<String>;

    /// Add a new skill
    fn add(&self, skill: &Skill) -> Result<()>;

    /// Get a skill by ID
    fn get(&self, id: &str) -> Result<Skill>;

    /// Update an existing skill
    fn update(&self, skill: &Skill) -> Result<()>;

    /// Update a skill while recording optional actor and reason metadata.
    fn update_with_metadata(
        &self,
        skill: &Skill,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let _ = (changed_by, change_note);
        self.update(skill)
    }

    /// Delete a skill
    fn delete(&self, id: &str) -> Result<()>;

    /// Delete a skill as a lifecycle transition while recording metadata.
    fn delete_with_metadata(
        &self,
        id: &str,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let _ = (changed_by, change_note);
        self.delete(id)
    }

    /// List prior skill states, newest first.
    fn list_versions(&self, _id: &str) -> Result<Vec<SkillVersion>> {
        Err(StoreError::Parse(
            "skill version history is unavailable for this store".to_string(),
        ))
    }

    /// Restore a prior skill state, or the latest prior state when version is None.
    fn restore_version(
        &self,
        _id: &str,
        _version: Option<i64>,
        _changed_by: Option<&str>,
        _change_note: Option<&str>,
    ) -> Result<()> {
        Err(StoreError::Parse(
            "skill version restore is unavailable for this store".to_string(),
        ))
    }

    /// List skills with optional status filter
    fn list(&self, status: Option<SkillStatus>) -> Result<Vec<Skill>>;

    /// List enabled skills
    fn list_enabled(&self) -> Result<Vec<Skill>>;

    /// Search skills by name or description
    fn search(&self, query: &str) -> Result<Vec<Skill>>;

    /// See [`Store::with_commit_step`].
    fn with_commit_step(&self, _db: &std::path::Path, _step: CommitStep) -> Option<Box<dyn SkillStore>> {
        None
    }

    /// Close the store
    fn close(&self) -> Result<()>;
}

/// Trait for entity (knowledge graph) storage operations
pub trait EntityStore: Send + Sync {
    /// Initialize the store (create tables, etc.)
    fn init(&self) -> Result<()>;

    // Entity operations

    /// Generate a new unique entity ID
    fn generate_entity_id(&self) -> Result<String>;

    /// Add a new entity
    fn add_entity(&self, entity: &Entity) -> Result<()>;

    /// Get an entity by ID
    fn get_entity(&self, id: &str) -> Result<Entity>;

    /// Get an entity by name (case-insensitive, including aliases)
    fn get_entity_by_name(
        &self,
        name: &str,
        entity_type: Option<EntityType>,
    ) -> Result<Option<Entity>>;

    /// Update an existing entity
    fn update_entity(&self, entity: &Entity) -> Result<()>;

    /// Delete an entity
    fn delete_entity(&self, id: &str) -> Result<()>;

    /// List entities with optional type filter
    fn list_entities(&self, entity_type: Option<EntityType>) -> Result<Vec<Entity>>;

    /// Search entities by name (substring match)
    fn search_entities(&self, query: &str, entity_type: Option<EntityType>) -> Result<Vec<Entity>>;

    // Relationship operations

    /// Generate a new unique relationship ID
    fn generate_relationship_id(&self) -> Result<String>;

    /// Add a new relationship
    fn add_relationship(&self, relationship: &Relationship) -> Result<()>;

    /// Get a relationship by ID
    fn get_relationship(&self, id: &str) -> Result<Relationship>;

    /// Get relationship between two entities (if exists)
    fn get_relationship_between(
        &self,
        source_id: &str,
        target_id: &str,
        relation_type: Option<RelationType>,
    ) -> Result<Option<Relationship>>;

    /// Update an existing relationship
    fn update_relationship(&self, relationship: &Relationship) -> Result<()>;

    /// Delete a relationship
    fn delete_relationship(&self, id: &str) -> Result<()>;

    /// List relationships with optional type filter
    fn list_relationships(&self, relation_type: Option<RelationType>) -> Result<Vec<Relationship>>;

    /// Get all relationships for an entity (as source or target)
    fn get_entity_relationships(&self, entity_id: &str) -> Result<Vec<Relationship>>;

    /// Get outgoing relationships (entity as source)
    fn get_outgoing_relationships(&self, entity_id: &str) -> Result<Vec<Relationship>>;

    /// Get incoming relationships (entity as target)
    fn get_incoming_relationships(&self, entity_id: &str) -> Result<Vec<Relationship>>;

    // Entity mention operations

    /// Add an entity mention (link entity to entry)
    fn add_mention(&self, mention: &EntityMention) -> Result<()>;

    /// Get mentions for an entity
    fn get_entity_mentions(&self, entity_id: &str) -> Result<Vec<EntityMention>>;

    /// Get mentions in an entry
    fn get_entry_mentions(&self, entry_id: &str) -> Result<Vec<EntityMention>>;

    /// Delete mentions for an entry (when entry is deleted/updated)
    fn delete_entry_mentions(&self, entry_id: &str) -> Result<()>;

    // Graph queries

    /// Get entities connected to a given entity (1-hop neighbors)
    fn get_connected_entities(&self, entity_id: &str) -> Result<Vec<(Entity, Relationship)>>;

    /// Get entries that mention an entity
    fn get_entity_entries(&self, entity_id: &str, limit: usize) -> Result<Vec<String>>;

    /// Close the store
    fn close(&self) -> Result<()>;
}

#[cfg(test)]
#[path = "../../cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;

#[cfg(test)]
mod project_hold_tests;
