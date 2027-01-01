//! Cassy runtime foundation: configuration, built-in catalogs, bounded
//! processes, git and GitHub primitives, logging, tracing and telemetry.
//!
//! Services (layer 2). Workspace dependencies are limited to layer 1.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-runtime --lib -E 'test(=config::mod_tests::test_config_get_set)'`.
//!
//! `cas` re-exports every module at its old path, so `crate::config` and
//! friends resolve unchanged there.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]


pub use cas_types as types;

pub mod acp;
pub mod agent_liveness;
pub mod bounded_process;
pub mod builtins;
pub mod config;
pub mod error;
pub mod factory_session;
pub mod footprint_budget;
pub mod fs_stamp;
pub mod gh_budget;
pub mod gh_graphql;
pub mod git_evidence;
pub mod git_log;
pub mod git_memo;
pub mod github_repo;
pub mod harness_policy;
pub mod internal_llm;
pub mod light_lane;
pub mod logging;
pub mod otel;
pub mod process_liveness;
pub mod server_signals;
pub mod skill_validation;
pub mod telemetry;
#[cfg(any(test, feature = "test-support"))]
pub mod test_env_guard;
pub mod test_paths;
pub mod timings;
pub mod tool_preview;
pub mod tracing;
pub mod worker_process;

pub use cas_types::{in_unit_test_process, mark_unit_test_process};
cas_types::mark_unit_test_process!();

/// Compare two `v?major.minor.patch[-pre]` version strings by their numeric
/// `(major, minor, patch)` triple, returning `true` when `new > current`.
pub fn is_newer_version(new: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<(u32, u32, u32)> {
        let parts: Vec<&str> = v.trim_start_matches('v').split('.').collect();
        if parts.len() >= 3 {
            Some((
                parts[0].parse().ok()?,
                parts[1].parse().ok()?,
                parts[2].split('-').next()?.parse().ok()?,
            ))
        } else {
            None
        }
    };

    match (parse(new), parse(current)) {
        (Some((n1, n2, n3)), Some((c1, c2, c3))) => (n1, n2, n3) > (c1, c2, c3),
        _ => false,
    }
}
