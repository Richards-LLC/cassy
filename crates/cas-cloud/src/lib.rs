//! Cassy cloud layer: push/pull sync, agent coordination, auth, embeddings
//! and task proposals over Cassy Cloud.
//!
//! Services (layer 2). Workspace dependencies are limited to layer 1, `cas-project` and
//! `cas-runtime`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-cloud --lib -E 'test(=syncer::tests::test_sync_result_totals)'`.
//!
//! - [`CloudConfig`] - Cloud authentication and endpoint configuration
//! - [`SyncQueue`] - Persistent queue for pending sync operations
//! - [`CloudSyncer`] - Push/pull synchronization logic
//! - [`CloudCoordinator`] - Multi-agent coordination via cloud
//!
//! `cas::cloud::CloudSyncer` wraps [`CloudSyncer`] via `Deref` to install CLI pull hooks:
//! instance method calls continue to resolve through autoderef, while associated-function
//! references (e.g., `CloudSyncer::is_available`) should migrate to closures
//! (`|syncer| syncer.is_available()`) or `cas_cloud::CloudSyncer::<method>`.
//! Peer discovery lives in `cas`. To replace `CloudCoordinator::list_repo_peers`,
//! pass the result of [`CloudCoordinator::list_agent_infos`] to `cas::cloud::peers::repo_peers`.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

#[cfg(test)]
use cas_project::hybrid_search;
use cas_project::{history, store};
use cas_runtime::{bounded_process, error};
use cas_types as types;

#[cfg(test)]
use cas_runtime::test_env_guard;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod unit_test_process {
    // The loader calls this before the test harness starts any test threads.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = mark_unit_test_process;

    extern "C" fn mark_unit_test_process() {
        cas_runtime::mark_unit_test_process();
    }

    #[test]
    fn runtime_recognizes_cas_cloud_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod activation;
pub mod auth;
pub mod backfill;
// T5: capability-gated cloud embeddings for distilled knowledge pages.
pub mod code_embeddings;
pub mod comments;
pub use cas_project::cloud::{config, embeddings, sync_queue};
pub mod coordinator;
pub mod device;
// M7 (cas-db6e): the daemon-tick drain that keeps every corpus embedded without
// anyone running `cas cloud sync`.
pub mod embed_drain;
/// GH #701: refuse to mint a cloud identity for a throwaway checkout.
pub mod ephemeral_project;
pub mod me;
pub mod peer_identity;
pub mod peer_merge;
/// GH #669: consume the cloud's per-project `aliases` record so alias-scoped
/// rows are attributed to their canonical project instead of counted foreign.
pub mod project_aliases;
pub mod rate_limit;
pub mod sync_lease;
pub mod syncer;
pub mod task_proposals;
// cas-c117: explicit, verified project↔team registration for `cas cloud sync`.
pub mod team_registration;
/// cas-b512 (spec-022d part (a)): the shared `cassy.coordination/v1`
/// contract fixtures, checked from Cassy's side.
#[cfg(test)]
mod coordination_contract_tests;

// T6: first-run backfill — `pub` so integration tests can call the inner seam.
pub use backfill::{BackfillOutcome, maybe_apply_team_backfill, maybe_apply_team_backfill_inner};
pub use cas_project::cloud::request_trace::{ATTEMPT_ID_HEADER, TraceCloudMutation};
pub use config::{
    CanonicalIdCollision, CanonicalIdSource, CloudConfig, LocalRootIdentity, PersonalScopeNotice,
    TeamInfo, TeamScopeAdoption, adopt_team_scope_for_configs, canonical_id_from_cas_root,
    canonical_id_from_config_toml, canonical_project_id, canonical_project_id_with_pin,
    clear_login_credentials, default_endpoint, derive_canonical_id_from_git_remote,
    detect_canonical_id_collisions, get_project_canonical_id, git_origin_url,
    invalidate_cached_project_alias_class, invalidate_cached_project_id, is_acceptable_endpoint,
    maybe_adopt_team_scope, maybe_mark_personal_scope_notice, normalize_git_remote_url,
    normalize_project_canonical_id, normalized_git_remote_for_push,
    personal_scope_notice_for_configs, project_aliases_from_config_toml, project_ids_match,
    project_ids_match_with_aliases, resolve_canonical_id, resolve_canonical_id_for_sync,
    resolve_canonical_id_with_source, set_canonical_id_in_config_toml,
    set_project_aliases_in_config_toml, should_adopt_canonical_id, store_login_credentials,
    user_level_cloud_json_path, with_sync_project_aliases,
};
pub use ephemeral_project::{ProjectDurability, classify_project_root};

/// The pull ingest predicates, exposed so integration tests can measure the
/// GH #701 origin filter against captured cloud payloads. Not part of the
/// supported surface — production code calls these through `CloudSyncer::pull`.
#[doc(hidden)]
pub mod syncer_testing {
    /// Would `raw` be ingested as a row of `current_project_id`?
    pub fn accepts_entity(
        raw: &serde_json::Value,
        current_project_id: &str,
        entity_kind: &str,
    ) -> bool {
        super::syncer::pull::entity_matches_project(raw, current_project_id, entity_kind)
    }

    /// Would `raw` be ingested as a task-dependency edge of `current_project_id`?
    pub fn accepts_task_dependency(raw: &serde_json::Value, current_project_id: &str) -> bool {
        super::syncer::pull::task_dependency_matches_project(raw, current_project_id)
    }
}
pub use project_aliases::{
    ProjectAliasRecord, fetch_project_alias_record, refresh_project_alias_record,
    select_alias_record,
};
// T2: /api/me fetch helpers — `pub` so integration tests can call them directly.
pub use coordinator::{
    AgentInfo, CloudCoordinator, HeartbeatError, PROJECT_QUERY_KEY, PROJECT_SCOPE_KEY,
    mutation_request,
};
pub use device::DeviceConfig;
pub use embed_drain::{
    CodeVectorDrain, DRAIN_BATCH, DrainReport, drain_all_pending, embed_pending_history,
};
pub use embeddings::{
    EmbedReport, EmbedUnit, EmbeddingMeta, KnowledgeEmbedder, KnowledgeVectorCache, RateLimiter,
    VectorNamespace, drain_units, embed_pending_pages, history_commit_key, history_doc_key,
};
pub use me::{
    FetchTeamsOutcome, fetch_and_cache_teams, fetch_and_cache_teams_inner, teams_cache_stale,
};
pub use sync_queue::{
    DependencyEndpointState, EntityType, MEMORY_FOLD_CONFLICT, PULL_ID_COLLISION, is_task_id_clash,
    QUARANTINE_TASK, QUARANTINED_ROW_STATEMENTS, QueueHealth, QueuedSync, QuarantinedRow,
    SYNC_REVISION_STATEMENTS, SyncOperation, SyncQueue, TASK_DEPENDENCY_TOMBSTONE_RETENTION_DAYS,
    TASK_DEPENDENCY_TOMBSTONE_STATEMENTS, UNAUTHORED_PULL_STATEMENTS, parse_wire_revision,
    wire_revision,
};
pub use syncer::{
    CloudSyncer, CloudSyncerConfig, ConflictAction, ConflictResolution, KNOWLEDGE_ENTITY,
    KnowledgePageRecord, KnowledgePullReport, MemoryChange, MemoryMutation,
    MemoryMutationOutcome, MemorySyncOutcome, PullOnly, PullOutcome, PullPreview, PullPreviewCopy,
    PullPreviewRow, PullStores, PushBacklog, PushPlan, PushScope, SyncConflict,
    SyncResult, SyncWarningSummary, TaskStatusTransition, TeamProject,
    TeamProjectsResponse, VersionedMemorySync, collect_sync_warnings, entity_matches_project,
    knowledge_share_scope, push_reason_hint, push_rejection_is_retryable, set_client_build,
};
pub use team_registration::{
    REGISTRATION_TIMEOUT, RegistrationFailure, RegistrationOutcome, TeamRegistration,
};
