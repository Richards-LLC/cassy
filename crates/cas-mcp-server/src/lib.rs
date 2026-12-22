//! Serves Cassy over MCP, dispatches tools and runs the embedded maintenance daemon.
//!
//! Transport (layer 4). Workspace dependencies are limited to layers 1–3 except `cas-hooks`.
//! Only `cas` may depend on this crate.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-mcp-server --lib -E 'test(=tools::service::server_handler::tests::every_surface_names_the_same_role_tool_lists)'`.
//!
//! # Usage
//!
//! Run the MCP server:
//! ```bash
//! cas serve
//! ```
//!
//! Configure in Claude Code settings.json:
//! ```json
//! {
//!   "mcpServers": {
//!     "cas": {
//!       "command": "cas",
//!       "args": ["serve"]
//!     }
//!   }
//! }
//! ```
//!
//! `cas` re-exports this crate as `cas::mcp` and installs the
//! [`host::McpAppHost`] its hook, fleet and factory-daemon calls reach.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

macro_rules! serve_stderr {
    ($($arg:tt)*) => {
        cas_runtime::logging::write_diagnostic(std::io::stderr(), format_args!($($arg)*))
    };
}

// The crate's code names these layers by their `cas` paths.
use cas_delivery::{account_links, async_runtime, capability, ci_waste, db_branch, deliverable, epic_eta, factory_auth_health, factory_candidate_queue, factory_context_reset, factory_standby, factory_tools_ready, fast_lane, fast_lane_walk, fixy, issue_intake, model_eval, opencode_preflight, peer_ask_gate, pending_delivery, phase_outcome, pinned_lane, recovery_decision, review_body, rule_refs, supervisor_branch_recovery, task_simulators, theme};
use cas_factory_ops::{agent_model, artifacts, extraction, factory_preflight, factory_scratch, orchestration, prompt_revalidation, qa_evidence, qa_pass, qa_registry, test_smells, worktree};
pub use cas_project::{history, hybrid_search, knowledge, memory_recall, memory_secrets, migration, store, sync, temp_hygiene};
use cas_runtime::{bounded_process, builtins, config, error, gh_budget, gh_graphql, git_evidence, github_repo, harness_policy, internal_llm, light_lane, server_signals, skill_validation, telemetry, timings, tracing};
use cas_workflow::{account_lifecycle, account_registry, account_selection, agent_id, delivery_identity, deterministic_red, efficiency_facts, factory_binary_skew, factory_build_guard, factory_build_routing, factory_capacity_wait, factory_ci_retry, factory_daemon_health, factory_delivery_wake, factory_isolation, factory_review_scratch, factory_session_scope, factory_supervisor_overlap, factory_target_cache, factory_worker_check, finding_triage, github_issue_attach, issue_reconcile, provider_quota, qa_impact, qa_ledger, qa_post_release, qa_walk_progress, quality_ledger, rapid_response, release_reconcile, state_snapshot, supervisor_continuity, supervisor_message_wakes, supervisor_notices, task_assignment, task_ownership, worker_lifecycle, worker_sandbox_profile, worker_task_queue};
use cas_delivery::epic_design_review;
use cas_factory_ops::{coordination, gates};
use cas_runtime::error::Result;
use cas_types as types;
use cas_workflow::accounts;

/// Cloud sync from `cas_cloud` and peer coordination from `cas_workflow`,
/// with the syncer that installs this server's task pull hooks.
pub mod cloud {
    pub use crate::cloud_syncer::CloudSyncer;
    pub use cas_workflow::cloud::*;
}

/// The QA batch from `cas_workflow`, with the deferred-close check that takes
/// this crate's typed commit-receipt window.
pub mod qa_batch {
    pub use cas_workflow::qa_batch::*;

    /// `cas_workflow::qa_batch::ensure_deferred_close` for the close path,
    /// which holds the commit-receipt window as its own type.
    pub fn ensure_deferred_close(
        root: &std::path::Path,
        task: &cas_types::Task,
        receipt: Option<&str>,
        window: Option<&crate::tools::core::task::lifecycle::close_ops::TaskCommitReceiptWindow>,
    ) -> std::result::Result<(), String> {
        cas_workflow::qa_batch::ensure_deferred_close(
            root,
            task,
            receipt,
            window.map(|window| window as &dyn std::any::Any),
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
use cas_runtime::test_env_guard;
#[cfg(any(test, feature = "test-support"))]
use cas_runtime::test_paths;

#[cfg(test)]
#[path = "../../cas-core/src/test_child.rs"]
mod test_child;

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
    fn runtime_recognizes_cas_mcp_server_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod cloud_syncer;
pub mod daemon;
pub mod fleet;
/// The application seam; `cas::mcp` shadows it, so only `cas-cli/src/mcp/host.rs` installs it.
#[doc(hidden)]
pub mod host;
#[cfg(test)]
mod preflight_hooks;
pub mod server;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub use server::memory::configure_allocator as configure_serve_allocator;
pub mod socket;
pub mod tools;
mod worker_queue;

pub use server::CasCore;
pub use server::AgentIdentitySource;
pub use server::{QA_SANDBOX_ENV, enforce_qa_sandbox, qa_sandbox};
pub use server::serving_state;
#[cfg(feature = "mcp-proxy")]
pub use server::{
    ProxySnapshotCache, ProxySnapshotFailure, ProxySnapshotReadError, ProxySnapshotReadErrorKind,
    ProxySnapshotState, proxy_config_fingerprint, read_proxy_catalog_cache,
    read_proxy_health_cache, read_proxy_snapshot_cache, write_empty_proxy_snapshot_cache,
    write_proxy_catalog_cache, write_proxy_health_cache, write_proxy_snapshot_cache,
    write_proxy_snapshot_cache_for_config, write_unavailable_proxy_snapshot_cache,
};
/// cas-e753: the factory daemon connects its own Violet-only proxy engine.
#[cfg(feature = "mcp-proxy")]
pub use server::{install_proxy_policy, load_proxy_config_for_process, worker_proxy_policy};
pub use server::ServerHooks;
pub use tools::CasService;

/// Run the MCP server with the application's server hooks.
pub async fn run_server(hooks: ServerHooks) -> anyhow::Result<()> {
    server::run_server(hooks).await
}

/// Run the MCP backend on an inherited socket.
#[cfg(unix)]
pub async fn run_backend(fd: i32, standby: bool, hooks: ServerHooks) -> anyhow::Result<()> {
    server::run_backend(fd, standby, hooks).await
}

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod mcp_tests;

/// Fixtures `cas` shares with these tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures;
