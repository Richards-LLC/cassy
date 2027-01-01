//! Messages, wakes and holds: which supervisor hears about a task and why it
//! is held, who a queued message is from, and the teams inbox, reminder, CI run
//! and director prompt forms its writers and readers share.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2, `cas-observe` and
//! `cas-workflow`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-notices --lib -E 'test(=supervisors::tests::resolve_owning_supervisor_session_isolation)'`.
//!
//! Sending, waking and closing stay with the daemon, the MCP server and the
//! application.

#![cfg_attr(not(any(test, feature = "test-support")), deny(clippy::disallowed_methods))]
#![cfg_attr(any(test, feature = "test-support"), allow(clippy::disallowed_methods))]

#[cfg(test)]
use cas_factory_ops::prompt_revalidation;
use cas_project::store;
use cas_runtime::{config, harness_policy};
use cas_workflow::{
    cloud, deterministic_red, factory_ci_retry, factory_daemon_health, factory_delivery_wake,
    supervisor_notices,
};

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

pub mod ci_run;
pub mod close_recovery;
pub mod director_prompt;
pub mod holds;
pub mod provenance;
pub mod refusal_streak;
pub mod reminders;
pub mod spawn_brief;
pub mod supervisors;
pub mod teams_inbox;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod timing;
