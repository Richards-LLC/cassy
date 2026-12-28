//! Cassy project layer: the stores, migrations, sync, search, history,
//! knowledge and memory modules that sit on the runtime foundation.
//!
//! Services (layer 2). Workspace dependencies are limited to layer 1 and `cas-runtime`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-project --lib -E 'test(=store::detect::tests::test_find_cas_root)'`.
//!
//! `cas` re-exports every module at its old path, so `crate::store` and
//! friends resolve unchanged there.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_runtime::{
    bounded_process, builtins, config, error, fs_stamp, gh_budget, gh_graphql, git_evidence,
    git_log, internal_llm, server_signals,
};
use cas_types as types;

pub use cas_runtime::in_unit_test_process;

#[cfg(test)]
use cas_runtime::{test_env_guard, test_paths};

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
    fn runtime_recognizes_cas_project_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

pub mod ai_enrichment;
pub mod cloud;
pub mod duplicate_check;
pub mod guide;
pub mod history;
pub mod hybrid_search;
pub mod knowledge;
pub mod memory_migration;
pub mod memory_recall;
pub mod memory_secrets;
pub mod migration;
pub mod store;
pub mod sync;
pub mod task_audit;
pub mod temp_hygiene;
