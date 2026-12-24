//! Cassy delivery: factory staffing, candidate queues and standby, fast
//! lanes, peer-ask and merge gates, pending deliveries, deliverables,
//! themes, Fixy, retrieval evaluation, QA seeding and upkeep, and release
//! tooling.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2 and `cas-workflow`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-delivery --lib -E 'test(=theme::tests::a_scene_is_bounded_and_kept)'`.
//!
//! `cas` re-exports every module at its old `cas::*` path. Calls that belong
//! to the `cas` application (MCP handlers, hooks, the factory UI and the CLI)
//! go through the [`host::DeliveryHost`] the application installs at startup.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_factory_ops::{artifacts, gates, qa_evidence, qa_pass, qa_registry};
use cas_project::{history, hybrid_search, store};
use cas_runtime::{
    bounded_process, builtins, config, error, fs_stamp, gh_budget, git_evidence, github_repo,
    harness_policy, test_paths, timings,
};
use cas_types as types;
use cas_workflow::{
    account_registry, accounts, claude_credentials, cloud, factory_delivery_wake,
    factory_isolation, factory_supervisor_overlap, factory_worker_check, github_issue_attach,
    qa_impact, qa_ledger, qa_post_release, quality_ledger, supervisor_message_wakes,
    supervisor_notices, task_ownership, worker_task_queue,
};

pub use error::{CasError, Result};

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
    fn runtime_recognizes_cas_delivery_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod host;

pub mod account_links;
pub mod async_runtime;
pub mod capability;
pub mod ci_waste;
pub mod claude_lsp;
pub mod db_branch;
pub mod decision_wait;
pub mod deliverable;
pub mod epic_design_review;
pub mod epic_eta;
pub mod factory_auth_health;
pub mod factory_autostaff;
pub mod factory_candidate_queue;
pub mod factory_context_reset;
pub mod factory_hook_canary;
pub mod factory_permission_relay;
pub mod factory_standby;
pub mod factory_tools_ready;
pub mod factory_wire;
pub mod fast_lane;
pub mod fast_lane_walk;
pub mod fixy;
#[cfg(unix)]
pub mod gh_shim;
pub mod issue_intake;
pub mod maintenance_jobs;
pub mod model_eval;
pub mod opencode_preflight;
pub mod peer_ask_gate;
pub mod pending_delivery;
pub mod phase_outcome;
pub mod pinned_lane;
pub mod provider_refusal;
pub mod qa_seed;
pub mod qa_traffic;
pub mod qa_upkeep;
pub mod ready_tasks;
pub mod recovery_decision;
pub mod retrieval_eval;
pub mod retrieval_parity;
pub mod review_body;
pub mod rule_refs;
pub mod sentry;
pub mod supervisor_branch_recovery;
pub mod task_simulators;
pub mod theme;
pub mod tools_manifest;

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod delivery_tests;

/// Fixtures `cas` shares with these tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures;
