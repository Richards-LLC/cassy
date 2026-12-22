//! Which repository, branch and project a task belongs to on this host, where
//! its evidence lives, and what its notes and labels say about both.
//!
//! Services (layer 2). Workspace dependencies are limited to layer 1, `cas-project` and
//! `cas-runtime`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-repo-facts --lib -E 'test(=repo_context::tests::branch_validation_uses_git_ref_grammar)'`.
//!
//! `cas-factory-ops` and every crate above it read these directly, with no
//! host.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_project::{cloud, store};
use cas_runtime::{bounded_process, config};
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

pub mod citation;
pub mod evidence_dir;
pub mod finding_origin;
pub mod preflight;
pub mod project_scope;
pub mod release_train;
pub mod repo_context;
