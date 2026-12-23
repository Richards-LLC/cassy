//! Serves the local Commander HTTP and WebSocket routes. `cas` installs the service hosts.
//!
//! Transport (layer 4). Workspace dependencies are limited to layers 1–3 except `cas-hooks`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-hub --lib -E 'test(=hub::projects::tests::launch_target_wire_shape_and_explicit_browse_disable)'`.

#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_delivery::{account_links, factory_standby, theme};
use cas_factory_ops::{agent_model, artifacts};
use cas_project::{ai_enrichment, store};
use cas_runtime::{bounded_process, config, harness_policy, timings};
use cas_workflow::{
    account_lifecycle, account_registry, account_selection, accounts, cloud, factory_binary_skew,
    provider_quota, quality_ledger,
};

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
}

#[path = "hub.rs"]
pub mod hub;

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod hub_tests;
