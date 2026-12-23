//! Cassy workflow: accounts, peer coordination, worker lifecycle, supervisor
//! notices and continuity, factory checks and capacity, and the QA batch.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-workflow --lib -E 'test(=factory_worker_check::tests::targeted_nextest_allow_deny_matrix)'`.
//!
//! `cas` re-exports every module at its old `cas::*` path. Calls that belong
//! to the `cas` application (MCP handlers, hooks, the factory UI and the CLI)
//! go through the [`host::WorkflowHost`] the application installs at startup.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_factory_ops::{
    agent_model, artifacts, coordination, factory_build_memory, factory_scratch, fs_space, gates,
    prompt_revalidation, qa_evidence, qa_pass, qa_registry, worktree,
};
use cas_project::{ai_enrichment, history, store, temp_hygiene};
use cas_runtime::{
    bounded_process, builtins, config, error, footprint_budget, fs_stamp, gh_budget, git_evidence,
    github_repo, harness_policy, internal_llm,
};
use cas_types as types;

pub use error::{CasError, Result};

#[cfg(test)]
use cas_runtime::test_paths;
#[cfg(any(test, feature = "test-support"))]
use cas_runtime::test_env_guard;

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
    fn runtime_recognizes_cas_workflow_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod host;

pub mod account_lifecycle;
pub mod account_registry;
pub mod account_selection;
pub mod accounts;
pub mod agent_id;
pub mod agy_cli;
pub mod backlog_hygiene;
pub mod cloud;
pub mod decision_notes;
pub mod delivery_identity;
pub mod deterministic_red;
pub mod efficiency_facts;
pub mod factory_binary_skew;
pub mod factory_build_guard;
pub mod factory_build_routing;
pub mod factory_capacity_wait;
pub mod factory_ci_retry;
pub mod factory_daemon_health;
pub mod factory_delivery_wake;
pub mod factory_isolation;
pub mod factory_review_scratch;
pub mod factory_session_scope;
pub mod factory_target_cache;
pub mod factory_worker_check;
pub mod landing_line;
pub mod factory_worker_runs;
pub mod finding_triage;
pub mod footprint_watchdog;
pub mod gateway_settings;
pub mod issue_reconcile;
pub mod login_prompt;
pub mod job_thread_store;
pub mod mail_text;
pub mod provider_quota;
pub mod qa_batch;
pub mod qa_post_release;
pub mod qa_walk_progress;
pub mod quality_ledger;
pub mod rapid_response;
pub mod release_reconcile;
pub mod start_advice;
pub mod state_snapshot;
pub mod supervisor_auto_clear;
pub mod supervisor_continuity;
pub mod supervisor_message_wakes;
pub mod supervisor_notices;
pub mod task_assignment;
pub mod worker_lifecycle;
pub mod worker_sandbox_profile;
pub mod worker_task_queue;
pub mod claude_credentials;
pub mod factory_supervisor_overlap;
pub mod github_issue_attach;
pub mod qa_author_override;
pub mod qa_impact;
pub mod qa_ledger;
pub mod task_ownership;

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod workflow_tests;

/// Fixtures `cas` shares with these tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures;
