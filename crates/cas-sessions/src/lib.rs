//! Session, server and process records: where a factory session's files live,
//! the servers and worker process groups it registered, and what the host says
//! about them now.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2, `cas-delivery` and
//! `cas-workflow`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-sessions --lib -E 'test(=orphan_gc::tests::adopted_process_matrix)'`.
//!
//! Records and reads only. Starting, stopping or killing a process belongs to
//! the factory daemon (`cas-factory-runtime`); checking whether one is alive is
//! a read.

#![cfg_attr(not(any(test, feature = "test-support")), deny(clippy::disallowed_methods))]
#![cfg_attr(any(test, feature = "test-support"), allow(clippy::disallowed_methods))]

use cas_factory_ops::orchestration;
use cas_project::store;
#[cfg(test)]
use cas_runtime::test_env_guard;
use cas_runtime::{bounded_process, config, fs_stamp, harness_policy, test_paths, timings};
use cas_workflow::{factory_target_cache, factory_worker_runs};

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

pub mod cgroup;
pub mod commander_message;
pub mod daemon_socket;
pub mod epic_focus;
pub mod orphan_gc;
pub mod process_groups;
pub mod provisioner;
pub mod relay_token;
pub mod server_registry;
pub mod session;
pub mod session_metadata;
