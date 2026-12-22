//! What each worker is doing: its transcript, turns, usage limits and process, and
//! what its death leaves behind.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2, `cas-delivery` and
//! `cas-workflow`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-observe --lib -E 'test(=transcripts::tests::resolve_codex_transcript_matches_by_cwd)'`.
//!
//! Starting, stopping and registering workers stays with the daemon, the MCP
//! server and the application.

#![cfg_attr(not(any(test, feature = "test-support")), deny(clippy::disallowed_methods))]
#![cfg_attr(any(test, feature = "test-support"), allow(clippy::disallowed_methods))]

use cas_delivery::{factory_auth_health, factory_context_reset};
use cas_factory_ops::prompt_revalidation;
use cas_project::store;
#[cfg(test)]
use cas_runtime::test_env_guard;
use cas_runtime::config;
use cas_workflow::{account_registry, accounts, agent_id, cloud};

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

pub mod context_usage;
pub mod harness_observation;
pub mod opencode_liveness;
pub mod orphan_recovery;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod transcript_evidence;
pub mod transcripts;
pub mod usage_limits;
pub mod worker_git;
pub mod worker_liveness;
pub mod workers;
