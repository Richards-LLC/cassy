//! What landing a delivery reads: its tip's CI, the branch and repository it
//! merges into, which commits are the task's own, and the close facts recorded
//! for it.
//!
//! Workflow (layer 3), below `cas-workflow`. Workspace dependencies are limited
//! to layers 1 and 2.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-landing --lib -E 'test(=review_tier::tests::a_mixed_diff_takes_its_highest_tier)'`.
//!
//! The MCP server, the daemon and the workflow crates read these directly, with
//! no host. The merge, close and worktree handlers that act on them stay in
//! `cas-mcp-server`.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_factory_ops::{gates, qa_pass, worktree};
use cas_project::cloud;
#[cfg(test)]
use cas_project::store;
use cas_runtime::{bounded_process, config, gh_budget, git_evidence, github_repo};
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

pub mod branch_ci;
pub mod ci_triggers;
pub mod close_refusal;
pub mod close_target;
pub mod commit_identity;
pub mod delivery_branch;
pub mod delivery_git;
pub mod generated_output;
pub mod landed_commit;
pub mod merge_target;
pub mod other_task;
pub mod project_ownership;
pub mod repair_hold;
pub mod repeat_review_refusal;
pub mod required_checks;
pub mod review_tier;
pub mod task_target;
pub mod verification_cycle;
