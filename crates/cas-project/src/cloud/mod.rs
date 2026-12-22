//! Cloud configuration, the persistent sync queue, knowledge embeddings and
//! request receipts. Transport, push/pull and coordination stay in `cas`.

pub mod config;
pub mod embeddings;
pub mod request_trace;
pub mod sync_queue;

pub use config::{
    CanonicalIdCollision, CanonicalIdSource, CloudConfig, LocalRootIdentity, PersonalScopeNotice,
    TeamInfo, TeamScopeAdoption, adopt_team_scope_for_configs, canonical_id_from_cas_root,
    canonical_id_from_config_toml, canonical_project_id, canonical_project_id_with_pin,
    clear_login_credentials, default_endpoint, derive_canonical_id_from_git_remote,
    detect_canonical_id_collisions, get_project_canonical_id, git_origin_url,
    invalidate_cached_project_alias_class, invalidate_cached_project_id,
    is_acceptable_endpoint, maybe_adopt_team_scope, maybe_mark_personal_scope_notice,
    normalize_git_remote_url, normalize_project_canonical_id, normalized_git_remote_for_push,
    personal_scope_notice_for_configs, project_aliases_from_config_toml, project_ids_match,
    project_ids_match_with_aliases, resolve_canonical_id, resolve_canonical_id_for_sync,
    resolve_canonical_id_with_source, set_canonical_id_in_config_toml,
    set_project_aliases_in_config_toml, should_adopt_canonical_id, store_login_credentials,
    user_level_cloud_json_path, with_sync_project_aliases,
};
pub use embeddings::{
    EmbedReport, EmbedUnit, EmbeddingMeta, KnowledgeEmbedder, KnowledgeVectorCache, RateLimiter,
    VectorNamespace, drain_units, embed_pending_pages, history_commit_key, history_doc_key,
};
pub use sync_queue::{
    DependencyEndpointState, EntityType, MEMORY_FOLD_CONFLICT, PULL_ID_COLLISION, is_task_id_clash,
    QUARANTINE_TASK, QUARANTINED_ROW_STATEMENTS, QueueHealth, QueuedSync, QuarantinedRow,
    SYNC_REVISION_STATEMENTS, SyncOperation, SyncQueue, TASK_DEPENDENCY_TOMBSTONE_RETENTION_DAYS,
    TASK_DEPENDENCY_TOMBSTONE_STATEMENTS, TaskSyncFulfillMode, TaskSyncFulfillResult,
    TaskSyncIntent, TaskSyncPayload, TaskSyncRecoveryRecord, UNAUTHORED_PULL_STATEMENTS,
    parse_wire_revision, wire_revision,
};
