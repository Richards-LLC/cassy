//! Records about dead and retired workers: the lock a close and a shutdown share,
//! retiring a dead worker, and telling its supervisor once.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2, `cas-observe` and
//! `cas-workflow`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-recovery --lib -E 'test(=worker_deaths::tests::distinct_task_holding_deaths_are_never_coalesced)'`.
//!
//! Stopping a worker's process stays with the daemon and the MCP server.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_factory_ops::prompt_revalidation;
use cas_project::store;
use cas_runtime::error::Result;
use cas_workflow::{cloud, factory_isolation};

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
}

pub mod close_guards;
pub mod dead_workers;
pub mod worker_deaths;
