//! Cassy factory runtime: the factory daemon and its client, the director,
//! supervisor commands, the factory TUI, and the terminal UI components,
//! themes, widgets and markdown rendering they draw with.
//!
//! Transport (layer 4). Workspace dependencies are limited to layers 1–3 except `cas-hooks`.
//! Only `cas` may depend on this crate.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-factory-runtime --lib -E 'test(=factory::relay_token::tests::cas_ca22_relay_token_is_private_random_and_compared_exactly)'`.
//!
//! `cas` re-exports every module at its old `cas::ui::*` path. Calls that
//! belong to the `cas` application (MCP handlers, hooks, the hub and the CLI)
//! go through the hosts the application installs at load time.

#![cfg_attr(not(any(test, feature = "test-support")), deny(clippy::disallowed_methods))]
#![cfg_attr(any(test, feature = "test-support"), allow(clippy::disallowed_methods))]
// `cas` compiles this crate with `test-support` so its `factory_app_tests` can
// use these fixtures. The tests here are not in that build, so some go unused.
#![cfg_attr(all(feature = "test-support", not(test)), allow(dead_code, unused_imports))]

use cas_delivery::{
    claude_lsp, decision_wait, epic_design_review, factory_auth_health, factory_autostaff,
    factory_candidate_queue, factory_context_reset, factory_hook_canary,
    factory_permission_relay, factory_standby, factory_tools_ready, model_eval, phase_outcome,
    pinned_lane, ready_tasks,
};
use cas_factory_ops::{
    agent_model, coordination, factory_build_memory, factory_scratch, fs_space, gates,
    orchestration, prompt_revalidation, worktree,
};
use cas_project::{ai_enrichment, history, store, temp_hygiene};
use cas_runtime::{
    bounded_process, builtins, config, error, fs_stamp, gh_budget, git_evidence, github_repo,
    harness_policy, internal_llm, server_signals, telemetry, test_paths, timings,
};
use cas_types as types;
use cas_workflow::{
    account_registry, cloud, deterministic_red, factory_binary_skew, factory_build_routing,
    factory_capacity_wait, factory_ci_retry, factory_daemon_health, factory_delivery_wake,
    factory_isolation, factory_review_scratch, factory_session_scope, factory_target_cache,
    factory_worker_check, factory_worker_runs, finding_triage, footprint_watchdog,
    github_issue_attach, qa_post_release, qa_walk_progress, quality_ledger, rapid_response,
    state_snapshot, supervisor_auto_clear, supervisor_continuity, supervisor_message_wakes,
    supervisor_notices, task_assignment, worker_lifecycle, worker_sandbox_profile,
    worker_task_queue,
};

pub use error::{CasError, Result};

#[cfg(any(test, feature = "test-support"))]
use cas_runtime::test_env_guard;

#[cfg(any(test, feature = "test-support"))]
#[path = "../../cas-core/src/test_child.rs"]
mod test_child;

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
    fn runtime_recognizes_cas_factory_runtime_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

mod host_slot;

pub mod components;
pub mod factory;
pub mod markdown;
pub mod theme;
pub mod widgets;
pub mod word_wrap;
