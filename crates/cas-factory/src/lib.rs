#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Factory orchestration for CAS multi-agent coordination.
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-factory-protocol`,
//! `cas-mux`, `cas-pty`, `cas-recording`, `cas-store` and `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-factory --lib -E 'test(=routing::tests::resolve_lane_specs_expands_one_registry_decision_per_slot)'`.
//!
//! Resolves agent specifications and orchestrates supervisor and worker panes.
//!
//! # Example
//!
//! ```ignore
//! use cas_factory::{FactoryCore, FactoryConfig};
//!
//! let config = FactoryConfig::default();
//! let mut factory = FactoryCore::new(config)?;
//!
//! // Spawn supervisor first
//! factory.spawn_supervisor(Some("my-supervisor"))?;
//!
//! // Then spawn workers
//! factory.spawn_worker("worker-1", None)?;
//! factory.spawn_worker("worker-2", None)?;
//!
//! // Poll for events
//! for event in factory.poll_events() {
//!     println!("Event: {:?}", event);
//! }
//! ```

pub mod changes;
pub mod config;
pub mod core;
pub mod director;
pub mod notify;
pub mod probe;
pub mod recording;
pub mod routing;
pub mod session;
pub mod spec_resolver;
pub use changes::{FileChangeInfo, GitFileStatus, SourceChangesInfo};
pub use config::{
    AiEnrichmentConfig, AutoPromptConfig, DEFAULT_STALL_THRESHOLD_SECS,
    DEFAULT_SUPERVISOR_STALL_AFTER_SECS, EpicState, FactoryConfig,
    NotifyBackend, NotifyConfig, agent_stall_threshold_secs, effective_stall_threshold_secs,
};
pub use core::{FactoryCore, FactoryError, FactoryEvent, PaneId, PaneInfo, Result};
pub use director::{
    ActiveLeaseSummary, AgentSummary, DirectorData, DirectorStores, EpicGroup, MergePipelineState,
    TaskSummary, task_id_merge_in_flight, task_merge_in_flight,
};
pub use notify::{DaemonNotifier, notify_daemon, notify_socket_path};
pub use recording::RecordingManager;
pub use routing::{
    CAPABILITY_AVAILABLE_TTL_MS, CAPABILITY_UNAVAILABLE_TTL_MS, CAPABILITY_UNKNOWN_TTL_MS,
    CapabilityAvailability, CapabilityEvidence, CapabilitySnapshot, CapabilityStatus, Lane,
    LaneDefinition, LaneRegistry, Recipe, RecipeStatus, RouteIdentity, RouteRecipe,
    RoutingDecision, RoutingError, default_worker_effort_for_cli, default_worker_fallback_models, default_worker_model_for_cli,
    default_effort_for_model, embedded_registry, reviewer_recipe_for_cli, is_frontier_balanced_lane,
    lane_candidate_harnesses, model_harness, parse_registry,
    recipe_route_identity, registered_harnesses, registry, render_route_table,
    render_spawn_recipes, resolve_lane, resolve_lane_from_registry,
    resolve_lane_from_registry_with_preference, resolve_lane_specs,
    resolve_lane_with_preference, validate_explicit, validate_for_role, validate_lane_request,
    validate_model_matches_cli, is_claude_model_slug, validate_model_is_active,
    validate_model_slug, validate_model_slug_with, normalize_spec_for_harness,
};
pub use session::state::{AgentState, SessionId, SessionState, SessionSummary, SessionType};
pub use spec_resolver::{
    ConfigSources, SpecResolverError, apply_codex_fallback, apply_codex_fallback_for_supervisor,
    configured_factory_default_model, configured_supervisor_cli, configured_worker_llm_defaults, resolve_specs,
    resolve_supervisor_spec, supervisor_effort_configured, supervisor_model_configured,
    worker_slot_cli_configured, worker_slot_effort_configured, worker_slot_model_configured,
};
