//! What reviewing a delivery reads: its verdicts, the ruling its repeated
//! rejections owe, the failing tests CI named and the proof its notes record.
//!
//! Workflow (layer 3), above `cas-landing` and `cas-workflow`. Workspace
//! dependencies are limited to those two and layers 1 and 2.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-review-facts --lib -E 'test(=rejections::tests::whole_flow_review_predicate_gh2373)'`.
//!
//! The MCP server, the daemon and the CLI read these directly, with no host.
//! The review engine, which runs the verifier and records its verdict, stays in
//! `cas-mcp-server`.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_factory_ops::{artifacts, gates, worktree};
use cas_project::store;
use cas_runtime::error;
use cas_workflow::{cloud, supervisor_notices};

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

pub mod assembly_proof;
pub mod check_runs;
pub mod epic_branch;
pub mod failing_tests;
pub mod operator_message;
pub mod pushed_delivery;
pub mod rejections;
pub mod returned_delivery;
pub mod verdict;
