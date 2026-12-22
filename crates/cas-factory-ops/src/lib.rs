//! Cassy factory operations: worktrees, artifacts, coordination, the daemon,
//! check registry, QA evidence and passes, prompt revalidation, preflight,
//! scratch roots and orchestration names.
//!
//! Services (layer 2). Workspace dependencies are limited to layer 1, `cas-cloud`,
//! `cas-project`, `cas-repo-facts` and `cas-runtime`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-factory-ops --lib -E 'test(=qa_evidence::tests::valid_bundle_passes)'`.
//!
//! `cas` re-exports every module at its old `cas::*` path. Calls that belong
//! to the `cas` application (MCP handlers, hooks, factory UI, accounts and
//! the QA batch) go through the [`host::FactoryOpsHost`] the application
//! installs at startup.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_project::{hybrid_search, migration, store, sync};
use cas_runtime::{
    bounded_process, config, error, fs_stamp, git_evidence, git_memo, github_repo, harness_policy,
    light_lane, tracing,
};
use cas_types as types;

#[cfg(test)]
use cas_runtime::{builtins, test_env_guard, test_paths};

/// The cloud layer at its old `crate::cloud` path.
mod cloud {
    pub use cas_cloud::*;
}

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
    fn runtime_recognizes_cas_factory_ops_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod host;

pub mod agent_model;
pub mod answered_blocker;
pub mod artifacts;
pub mod consolidation;
pub mod coordination;
pub mod daemon;
pub mod extraction;
pub mod factory_build_memory;
pub mod factory_preflight;
pub mod factory_scratch;
pub mod fs_space;
pub mod gates;
pub mod orchestration;
pub mod prompt_revalidation;
pub mod qa_evidence;
pub mod qa_ledger;
pub mod qa_pass;
pub mod qa_registry;
pub mod test_smells;
pub mod tool_prefix;
pub mod worker_cli;
#[cfg(test)]
mod worker_cli_tests;
pub mod worktree;

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod factory_ops_tests;
