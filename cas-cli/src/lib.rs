//! Cassy CLI command dispatch, application host installation and library re-exports.
//!
//! The composition root (layer 5) may depend on all four library layers.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas --lib -E 'test(=cli::tests::cli_command_surface_snapshot_matches_the_clap_tree)'`.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

// Build-time enforcement of the panic=unwind invariant the MCP tool
// dispatch panic catcher depends on. The `not(test)` exemption exists
// because Rust forces panic=unwind when compiling the lib under
// `cargo test --lib`; the guard still fires for `cargo build`,
// `cargo check`, and integration-test dependency compilations (where
// cfg(test) is false on the lib).
#[cfg(all(not(test), panic = "abort"))]
compile_error!(
    "cas requires `panic = \"unwind\"` (see EPIC cas-c351). The MCP dispatch \
     panic catcher at crates/cas-mcp-server/src/tools/service/panic_catch.rs depends \
     on stack unwinding; `panic = \"abort\"` disables it and makes `cas serve` \
     crash on the first handler panic with no server-side trace. Remove \
     `panic = \"abort\"` from the build profile."
);

pub use cas_runtime::in_unit_test_process;
pub use cas_project::{
    ai_enrichment, duplicate_check, history, hybrid_search, knowledge, memory_migration,
    memory_recall, memory_secrets, migration, store, sync, temp_hygiene,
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

    #[test]
    fn runtime_recognizes_cas_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

/// Wire the library's PTY launches into the CLI process's footprint counter.
#[doc(hidden)]
pub fn init_process_accounting() {
    cas_pty::register_spawn_observer(footprint_watchdog::note_spawn);
}

// Core modules
pub use cas_workflow::account_lifecycle;
pub(crate) use cas_delivery::account_links;
pub use cas_workflow::account_registry;
pub use cas_workflow::account_selection;
pub use cas_workflow::provider_quota;
/// Account policy from `cas_workflow`, with the static launch-environment
/// hook this crate's callers name.
pub mod accounts {
    pub use cas_workflow::accounts::*;
    pub use crate::cli::accounts::FinalRootCleanupHooks;
}
pub use cas_workflow::agent_id;
pub use cas_factory_ops::agent_model;
pub use cas_factory_ops::artifacts;
pub use cas_delivery::async_runtime;
use cas_runtime::bounded_process;
use cas_runtime::git_memo;
pub mod bridge;
pub use cas_runtime::builtins;
pub mod cli;
/// Cloud sync from `cas_cloud` and peer coordination from `cas_workflow`.
pub mod cloud {
    pub use cas_workflow::cloud::*;
    pub use cas_mcp_server::cloud_syncer::CloudSyncer;
}
pub use cas_delivery::capability;
pub use cas_workflow::claude_credentials;
pub use cas_runtime::config;
pub use cas_factory_ops::consolidation;
pub mod coordination;
pub use cas_factory_ops::daemon;
pub use cas_workflow::delivery_identity;
pub(crate) use cas_delivery::rule_refs;
pub use cas_runtime::error;
pub(crate) mod epic_design_review;
pub(crate) use cas_delivery::epic_eta;
pub use cas_factory_ops::extraction;
pub use cas_delivery::fast_lane;
pub use cas_delivery::fixy;
pub(crate) use cas_delivery::fast_lane_walk;
use cas_runtime::light_lane;
#[doc(hidden)]
pub use light_lane::run_detached_worker;
pub use cas_delivery::factory_auth_health;
pub use cas_delivery::factory_hook_canary;
pub use cas_workflow::factory_build_guard;
pub use cas_workflow::factory_build_routing;
pub(crate) use cas_factory_ops::factory_build_memory;
pub(crate) use cas_delivery::factory_candidate_queue;
#[doc(hidden)]
pub use cas_workflow::factory_ci_retry;
pub use cas_workflow::factory_delivery_wake;
pub(crate) use cas_delivery::pinned_lane;
pub(crate) use cas_delivery::decision_wait;
pub use cas_workflow::deterministic_red;
pub use cas_workflow::factory_worker_check;
pub use cas_workflow::worker_sandbox_profile;
pub(crate) use cas_delivery::claude_lsp;
pub use cas_workflow::factory_capacity_wait;
pub use cas_workflow::factory_worker_runs;
pub(crate) use cas_runtime::fs_stamp;
pub use cas_delivery::factory_context_reset;
pub use cas_workflow::factory_isolation;
pub use cas_delivery::factory_permission_relay;
pub use cas_factory_ops::factory_preflight;
pub use cas_workflow::factory_daemon_health;
pub(crate) use cas_delivery::factory_autostaff;
pub use cas_delivery::factory_standby;
pub use cas_workflow::factory_binary_skew;
pub(crate) use cas_delivery::factory_tools_ready;
pub use cas_workflow::factory_session_scope;
pub use cas_workflow::factory_supervisor_overlap;
pub use cas_workflow::supervisor_notices;
pub use cas_workflow::supervisor_auto_clear;
pub use cas_workflow::supervisor_continuity;
pub(crate) use cas_delivery::supervisor_branch_recovery;
pub(crate) use cas_runtime::gh_budget;
#[cfg(unix)]
use cas_delivery::gh_shim;
#[cfg(unix)]
#[doc(hidden)]
pub use gh_shim::run as run_gh_shim;
pub use cas_workflow::supervisor_message_wakes;
pub use cas_workflow::state_snapshot;
pub(crate) use cas_factory_ops::factory_scratch;
pub use cas_workflow::factory_review_scratch;
pub use cas_workflow::factory_target_cache;
pub use cas_runtime::footprint_budget;
pub use cas_workflow::footprint_watchdog;
pub use cas_factory_ops::fs_space;
pub use cas_workflow::efficiency_facts;
pub mod gates {
    pub use cas_factory_ops::gates::*;
    // The registry tests stay in package `cas`: worker proof guards and CI
    // impact select them as `-p cas --lib gates::registry_tests`.
    #[cfg(test)]
    mod registry_tests;
}
pub use cas_runtime::gh_graphql;
pub use cas_workflow::github_issue_attach;
pub(crate) use cas_runtime::github_repo;
pub(crate) use cas_runtime::git_evidence;
pub use cas_runtime::git_log;
pub use cas_runtime::harness_policy;
pub use cas_workflow::task_ownership;
pub use cas_delivery::task_simulators;
pub use cas_delivery::db_branch;
pub use cas_delivery::deliverable;
/// `cas_hooks` without its host seam.
pub mod hooks {
    pub use cas_hooks::*;

    /// Shadows `cas_hooks::integration`, so `cas::hooks::integration` does not
    /// resolve; only `ops/hooks_adapter.rs` names the host seam.
    mod integration {}
}
pub(crate) use cas_delivery::issue_intake;
pub use cas_workflow::issue_reconcile;
pub mod hub;
pub(crate) use cas_runtime::internal_llm;
pub use cas_runtime::logging;
pub use cas_delivery::maintenance_jobs;
pub use cas_factory_ops::orchestration;
pub use cas_runtime::otel;
pub(crate) mod ops;
pub use cas_factory_ops::qa_evidence;
pub use cas_workflow::qa_ledger;
pub use cas_workflow::qa_walk_progress;
pub use cas_workflow::quality_ledger;
pub(crate) use cas_delivery::peer_ask_gate;
pub(crate) use cas_delivery::ci_waste;
pub use cas_delivery::opencode_preflight;
pub(crate) use cas_factory_ops::prompt_revalidation;
pub use cas_workflow::task_assignment;
pub(crate) use cas_delivery::pending_delivery;
pub use cas_workflow::worker_task_queue;
pub use cas_workflow::worker_lifecycle;
pub use cas_factory_ops::qa_pass;
pub use cas_factory_ops::qa_registry;
pub use cas_workflow::qa_impact;
pub use cas_delivery::qa_upkeep;
pub use cas_delivery::qa_seed;
pub use cas_workflow::qa_post_release;
pub use cas_workflow::rapid_response;
pub use cas_delivery::qa_traffic;
/// cas-e8d1 (GH #1233): open work the record says is done.
pub use cas_workflow::backlog_hygiene;
pub use cas_workflow::qa_author_override;
pub use cas_delivery::recovery_decision;
pub(crate) use cas_delivery::phase_outcome;
pub(crate) use cas_delivery::model_eval;
/// The QA batch from `cas_workflow`, with the deferred-close check that takes
/// this crate's typed commit-receipt window.
pub mod qa_batch {
    pub use cas_workflow::qa_batch::*;
    pub(crate) use crate::cli::qa_ledger::ensure_deferred_close;
}
pub use cas_workflow::release_reconcile;
pub(crate) use cas_delivery::review_body;
pub use cas_delivery::retrieval_eval;
pub use cas_delivery::retrieval_parity;
pub use cas_delivery::sentry;
pub(crate) use cas_runtime::server_signals;
use cas_runtime::skill_validation;
pub use cas_runtime::telemetry;
pub use cas_runtime::test_paths;
pub use cas_delivery::theme;
pub use cas_runtime::timings;
pub use cas_delivery::tools_manifest;
pub use cas_runtime::tracing;
pub mod ui;
pub use cas_factory_ops::worktree;

pub use ops::{
    ensure_delivery_host_installed, ensure_hooks_host_installed,
    ensure_hub_and_mcp_hosts_installed, install_factory_ops_host, install_workflow_host,
};

/// Tests that drive `cas_delivery` through this application host.
#[cfg(test)]
mod delivery_app_tests {
    mod account_links;
    mod capability;
    mod db_branch;
    mod epic_design_review;
    mod factory_autostaff;
    mod factory_candidate_queue;
    mod factory_context_reset;
    mod factory_permission_relay;
    mod fast_lane;
    mod fixy;
    mod peer_ask_gate;
    pub(crate) mod project_hold;
    mod qa_seed;
    mod qa_traffic;
    mod theme;
}

/// Tests that drive `cas_hooks` through this application host.
#[cfg(test)]
mod hooks_app_tests {
    mod attribution;
    mod codemap;
    mod context;
    mod delivery_provenance;
    mod demoted_guards;
    mod docs_freshness;
    mod factory_auto_approve;
    mod factory_inbox;
    mod factory_inbox_surfacing;
    mod fixtures;
    mod handlers_session;
    mod handlers_state;
    mod lib_internal_llm;
    mod neon_sql_guard;
    mod notifications;
    mod operation_lessons;
    mod post_tool;
    mod process_signal_guard;
    mod publication_gate;
    mod session_hygiene;
    mod session_stop;
    mod supervisor_foreground_guard;
    mod turn_context;
    mod unscoped_test_guard;
    mod worker_commit_guard;
    mod worker_denied_tools;
    mod workspace_contract;
}

/// Tests that drive `cas_mcp_server` through this application host.
#[cfg(test)]
mod mcp_app_tests {
    mod agent_session_shared_child;
    mod amendment_reassignment;
    mod artifact_revoke;
    mod awaiting_merge_anchor_content;
    mod backend_switchable;
    mod blast_radius_park;
    mod bug_report_routing;
    mod codex_spawn_accounts;
    mod coordination_external_work;
    mod daemon_cloud_sync;
    mod daemon_session_identity;
    mod delivery_evolution_release_preview;
    mod epic_close_lane_evidence;
    mod epic_move_work_target;
    mod factory_ops_lifecycle;
    mod factory_preflight_proxy_health;
    mod factory_remind;
    mod fast_lane_receipt_close;
    mod g61_family_close;
    mod gate_preflight_start_checks;
    mod identical_delivery;
    mod memory_lifecycle;
    mod memory_lifecycle_regressions;
    mod memory_secret_refusal;
    mod merge_close_recovery;
    mod merge_conflict_detection;
    mod merge_gate_attribution;
    mod merge_gate_delivery_content;
    mod merge_gate_epic_retarget;
    mod merge_gate_handler_close;
    mod merge_heavy_delivery_budget;
    mod merge_response_hold;
    mod message_provenance;
    mod message_status_verdict;
    mod no_code_close;
    mod no_code_close_watchdog;
    mod operator_delivery;
    mod panic_catch_guidance;
    mod park_added_comments;
    mod park_added_test_smells;
    mod park_anchor_and_rule_gates;
    mod park_completion_wakes;
    mod park_dead_code;
    mod post_merge_message_inbox;
    mod preassigned_start_message_order;
    mod premerge_automatic;
    mod premerge_automatic_verifier;
    mod premerge_candidate_regeneration;
    mod premerge_factory_handoff;
    mod premerge_factory_launch;
    mod premerge_verification;
    mod presence_tests;
    mod proxy_snapshot_runtime;
    mod qa_evidence_close_gate;
    mod qa_evidence_ledger_preflight;
    mod qa_impact_checkout;
    mod qa_pass_follow_ups;
    mod rebind_ledger;
    mod rebound_delivery_push_guard;
    mod recovery_delivery;
    mod recovery_delivery_close;
    mod recovery_guidance;
    mod related_recall_response;
    mod review_tier_delivery;
    mod rule_encode_authority;
    mod server_handler;
    mod server_list_caps;
    mod spawn_account_selection;
    mod spawn_workers_admission;
    mod status_transition;
    mod supervisor_close_handler;
    mod supervisor_push_approved_close;
    mod system_dispatch_panic;
    mod system_preflight_mcp_evidence;
    mod task_attribution_line_ownership;
    mod task_dependencies;
    mod task_proposals;
    mod tool_output_size_receipt;
    mod verification_tools;
    mod verified_delivery_batch_receipt;
    mod worker_liveness;
    mod worker_status_binary_skew;
    mod worker_status_usage_reset;
    mod worktree_epic_child_target;
    mod worktree_peer_delivery;
    mod zero_change_close_dispatch;
}

/// Tests that drive `cas_workflow` through this application host.
#[cfg(test)]
mod workflow_app_tests {
    mod account_lifecycle;
    mod account_registry;
    mod accounts;
    mod backlog_hygiene;
    mod cloud;
    mod delivery_identity;
    mod deterministic_red;
    mod factory_binary_skew;
    mod factory_build_routing;
    mod factory_capacity_wait;
    mod factory_isolation;
    mod factory_target_cache;
    mod factory_worker_check;
    mod factory_worker_runs;
    mod footprint_watchdog;
    mod github_issue_attach;
    mod issue_reconcile;
    mod qa_batch;
    mod qa_impact;
    mod qa_post_release;
    mod qa_walk_progress;
    mod quality_ledger;
    mod rapid_response;
    mod state_snapshot;
    mod supervisor_message_wakes;
    mod supervisor_notices;
    mod task_ownership;
    mod worker_lifecycle;
    mod worker_sandbox_profile;
}

/// Tests that drive `cas_factory_runtime` through this application host.
#[cfg(test)]
mod factory_app_tests {
    mod app;
    mod app_director_refresh;
    mod busy_claude_delivery;
    mod ci_watch;
    mod commander;
    mod commander_mirror;
    mod communication_summary;
    mod delivery;
    mod delivery_evidence;
    mod delivery_receipt;
    mod director_refresh;
    mod epic_workers;
    mod gh_1153_idle_pty_delivery;
    mod inject_command;
    mod merge_alert;
    mod merge_queue_return;
    mod message_attention;
    mod peer_mailbox_wake;
    mod pending_delivery;
    mod process;
    mod progress_watchdog;
    mod prompt_queue_jobs;
    mod queue_and_events;
    mod recipient_wake;
    mod reexec;
    mod relay_jobs;
    mod reminder_dispatch;
    mod reminder_lifecycle;
    mod rendering;
    mod session;
    mod shutdown;
    mod spawn_base;
    mod spawn_readiness;
    mod stall_nudge_rework;
    mod supervisor_auto_clear;
    mod supervisor_commands;
    mod supervisor_decision_wake;
    mod supervisor_notice;
    mod supervisor_single_turn;
    mod usage_limit_relay;
    mod verifier;
    mod violet_activity;
    mod violet_intake;
    mod worker_attention;
    mod worker_hooks;
    mod worker_idle;
    mod worker_mcp;
    mod worker_reply_wake;
    mod worker_stall;
}

/// Tests that drive `cas_factory_ops` through this application host.
#[cfg(test)]
mod factory_ops_app_tests {
    mod agent_model;
    mod artifacts_proof;
    mod daemon_maintenance;
    mod factory_preflight;
    mod prompt_revalidation;
    mod qa_evidence;
    mod qa_pass;
    mod retention_host;
    mod worktree_manager;
}

#[cfg(test)]
use cas_runtime::test_env_guard;

#[cfg(test)]
#[path = "../../crates/cas-core/src/test_child.rs"]
pub(crate) mod test_child;

/// Shared test-only utilities. Kept in one place so cross-module statics
/// (like the HOME env-var mutex used by known_repos + discovery tests)
/// refer to a single instance; otherwise each test module's own static
/// would race against the other's.
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use crate::test_env_guard::TestEnvGuard;
    #[cfg(unix)]
    pub(crate) use crate::test_env_guard::fake_cas_on_path;
    pub(crate) use crate::test_paths::private_hub_tempdir;
    use std::path::Path;

    /// The guard codes a pre-tool answer warned about while the call proceeded.
    pub(crate) fn pretool_warned(output: &cas_core::hooks::types::HookOutput) -> Vec<&'static str> {
        serde_json::to_value(output)
            .unwrap()
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(|context| context.as_str())
            .map(crate::gates::codes_in)
            .unwrap_or_default()
    }

    /// Whether a pre-tool answer blocks the call.
    pub(crate) fn pretool_blocked(output: &cas_core::hooks::types::HookOutput) -> bool {
        serde_json::to_value(output)
            .unwrap()
            .pointer("/hookSpecificOutput/permissionDecision")
            .and_then(|decision| decision.as_str())
            == Some("deny")
    }

    /// Pin real styled bytes independently of crossterm's memoized NO_COLOR.
    /// Declare after `TestEnvGuard` and keep both alive through rendering, so
    /// color-policy changes are serialized and restored before the env lock.
    #[must_use]
    pub(crate) struct StyledColorGuard(bool);

    impl StyledColorGuard {
        pub(crate) fn new(_env: &TestEnvGuard) -> Self {
            use crossterm::style::{Colored, force_color_output};
            let enabled = !Colored::ansi_color_disabled_memoized();
            force_color_output(true);
            Self(enabled)
        }
    }

    impl Drop for StyledColorGuard {
        fn drop(&mut self) {
            crossterm::style::force_color_output(self.0);
        }
    }

    #[test]
    fn styled_color_guard_restores_cached_policy() {
        use crossterm::style::{Color, SetForegroundColor, force_color_output};
        let env = TestEnvGuard::new();
        let _restore = StyledColorGuard::new(&env);
        for enabled in [false, true] {
            force_color_output(enabled);
            for unwind in [false, true] {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _colors = StyledColorGuard::new(&env);
                    assert_eq!(
                        SetForegroundColor(Color::Green).to_string(),
                        "\x1b[38;5;10m"
                    );
                    if unwind {
                        panic!("exercise styled-color guard unwinding");
                    }
                }));
                assert_eq!(result.is_err(), unwind);
                assert_eq!(
                    SetForegroundColor(Color::Green).to_string(),
                    if enabled { "\x1b[38;5;10m" } else { "\x1b[m" },
                    "cached policy not restored (enabled={enabled}, unwind={unwind})"
                );
            }
        }
    }

    #[test]
    fn nested_test_env_guard_panics_instead_of_deadlocking() {
        use crate::bounded_process::Command;
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        let mut child = Command::new(std::env::current_exe().expect("current test binary"))
            .args([
                "--exact",
                "test_support::nested_test_env_guard_panics_with_clear_message",
                "--ignored",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn nested TestEnvGuard regression test");
        let deadline = Instant::now() + Duration::from_secs(5);

        let status = loop {
            if let Some(status) = child.try_wait().expect("poll nested guard test") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("nested TestEnvGuard hung instead of failing loudly");
            }
            std::thread::sleep(Duration::from_millis(10));
        };

        assert!(
            status.success(),
            "nested TestEnvGuard did not panic with the expected diagnostic"
        );
        let output = child.wait_with_output().expect("capture nested guard child");
        crate::test_child::assert_passed(
            &String::from_utf8_lossy(&output.stdout),
            "test_support::nested_test_env_guard_panics_with_clear_message",
        );
    }

    #[test]
    #[ignore = "subprocess helper for nested_test_env_guard_panics_instead_of_deadlocking"]
    #[should_panic(
        expected = "nested TestEnvGuard on the same thread; reuse the existing guard instead"
    )]
    fn nested_test_env_guard_panics_with_clear_message() {
        let _outer = TestEnvGuard::new();
        let _inner = TestEnvGuard::new();
    }

    #[test]
    fn temp_home_uses_canonical_path_namespace() {
        let machine = tempfile::tempdir().unwrap();
        let xdg_keys = ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"];
        let _ambient =
            xdg_keys.map(|key| crate::test_env_guard::AmbientEnvRestore::set(key, machine.path()));
        let poisoned_config = machine.path().join("code-mode-mcp/config.toml");
        std::fs::create_dir_all(poisoned_config.parent().unwrap()).unwrap();
        let poison = "[servers.machine]\ntransport = \"stdio\"\ncommand = \"must-not-run\"\n";
        std::fs::write(&poisoned_config, poison).unwrap();

        let assert_private_home = |home: &Path| {
            assert_eq!(home, home.canonicalize().unwrap());
            assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
            #[cfg(feature = "mcp-proxy")]
            {
                let project = crate::cli::integrate::proxy::proxy_config_path();
                let config = cmcp_core::config::Config::load_merged(project.as_deref()).unwrap();
                assert!(
                    config.servers.is_empty(),
                    "machine proxy config leaked into temp HOME"
                );
                let private_config = home.join(".config/code-mode-mcp/config.toml");
                std::fs::create_dir_all(private_config.parent().unwrap()).unwrap();
                std::fs::write(
                    &private_config,
                    "[servers.private]\ntransport = \"stdio\"\ncommand = \"fixture-only\"\n",
                )
                .unwrap();
                let config = cmcp_core::config::Config::load_merged(project.as_deref()).unwrap();
                assert_eq!(
                    config
                        .servers
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    ["private"]
                );
            }
            for (key, directory) in xdg_keys
                .into_iter()
                .zip([".config", ".local/share", ".cache"])
            {
                assert_eq!(
                    std::env::var_os(key).as_deref(),
                    Some(home.join(directory).as_os_str()),
                    "{key}"
                );
            }
        };
        let guard = TestEnvGuard::temp_home();
        assert_private_home(guard.home());
        drop(guard);
        TestEnvGuard::run_with_temp_home(assert_private_home);
        for key in xdg_keys {
            assert_eq!(
                std::env::var_os(key).as_deref(),
                Some(machine.path().as_os_str()),
                "restore {key}"
            );
        }
        assert_eq!(std::fs::read_to_string(poisoned_config).unwrap(), poison);
    }

    #[test]
    fn test_env_guard_scrubs_ambient_cas_and_factory_environment() {
        let ambient_build_guard =
            crate::test_env_guard::AmbientEnvRestore::set("CAS_FACTORY_BUILD_GUARD", "inherit");
        let provider_keys = [
            "NEON_API_KEY",
            "VERCEL_TOKEN",
            "OPENAI_API_KEY",
            "VOYAGE_API_KEY",
            "EXA_API_KEY",
            "GITHUB_TOKEN",
            "VIOLET_SLACK_TOKEN_CASSY_PROXY",
        ];
        let _ambient_credentials = provider_keys
            .map(|key| crate::test_env_guard::AmbientEnvRestore::set(key, "fixture-credential"));
        {
            let mut guard = TestEnvGuard::new();
            for key in provider_keys {
                assert!(
                    std::env::var_os(key).is_none(),
                    "ambient provider credential {key} leaked"
                );
            }
            guard.set("NEON_API_KEY", "explicit-fixture");
            assert_eq!(
                std::env::var("NEON_API_KEY").as_deref(),
                Ok("explicit-fixture")
            );
        }
        let guard = TestEnvGuard::temp_home();
        for key in provider_keys {
            assert!(
                std::env::var_os(key).is_none(),
                "ambient provider credential {key} leaked"
            );
        }
        assert_eq!(
            std::env::var("CAS_FACTORY_BUILD_GUARD").as_deref(),
            Ok("off"),
            "TestEnvGuard must replace, not inherit, the ambient build-guard value"
        );
        assert!(
            std::env::vars_os().all(|(key, _)| {
                let Some(key) = key.to_str() else {
                    return true;
                };
                // CAS_ROOT is the one CAS_* the guard sets itself, to pin the
                // project root inside the temp HOME (cas-4ccc). It is checked
                // below rather than exempted silently.
                //
                // The same policy preserves the init watchdog budget and the
                // protected-host tripwires. Neither redirects a test store.
                // Keep the exemption list in test_env_guard rather than
                // silently maintaining a second list here.
                (!crate::test_env_guard::is_scrubbed_ambient_env_key(key)
                    || key == "CAS_ROOT"
                    || key == "CAS_FACTORY_BUILD_GUARD"
                    || key == "CAS_GH_BIN")
                    && !matches!(
                        key,
                        "CLAUDE_CONFIG_DIR"
                            | "CLAUDE_SECURESTORAGE_CONFIG_DIR"
                            | "CODEX_HOME"
                            | "GROK_HOME"
                    )
            }),
            "TestEnvGuard must not inherit ambient CAS/factory environment"
        );

        // The stronger half of the same property: whatever CAS_ROOT holds must
        // be the guard's own temp path, never the host's. A leaked ambient
        // value would point outside the temp HOME and fail here.
        let pinned = std::env::var_os("CAS_ROOT").expect("temp_home pins CAS_ROOT");
        assert_eq!(
            std::path::Path::new(&pinned),
            guard.home().join(".cas"),
            "CAS_ROOT must be the hermetic root inside the temp HOME"
        );
        let gh = std::env::var_os("CAS_GH_BIN").expect("guard must pin gh away from the host");
        assert!(
            crate::bounded_process::Command::new(gh)
                .arg("--version")
                .output()
                .is_err(),
            "the default gh fixture must fail before any process or network call"
        );
        drop(guard);
        for key in provider_keys {
            assert_eq!(
                std::env::var(key).as_deref(),
                Ok("fixture-credential"),
                "restore {key}"
            );
        }
        assert_eq!(
            std::env::var("CAS_FACTORY_BUILD_GUARD").as_deref(),
            Ok("inherit"),
            "ambient build-guard value must be restored after the fixture"
        );
        drop(ambient_build_guard);
    }

    #[test]
    fn lib_test_process_env_mutation_is_isolated() {
        fn visit(dir: &Path, hits: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read source directory") {
                let path = entry.expect("source entry").path();
                if path.is_dir() {
                    visit(&path, hits);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).expect("read Rust source");
                    for (line_index, line) in source.lines().enumerate() {
                        if line.trim_start().starts_with("//") {
                            continue;
                        }
                        let mutates_sensitive_var =
                            ["HOME", "XDG_CONFIG_HOME", "PATH", "CAS_AGENT_ROLE"]
                                .iter()
                                .any(|key| {
                                    line.contains(&format!("std::env::set_var(\"{key}\""))
                                        || line.contains(&format!("std::env::remove_var(\"{key}\""))
                                });
                        let mutates_path_through_guard =
                            line.contains(".set(\"PATH\"") || line.contains(".remove(\"PATH\"");
                        if mutates_sensitive_var || mutates_path_through_guard {
                            hits.push(format!("{}:{}", path.display(), line_index + 1));
                        }
                    }
                }
            }
        }

        let mut hits = Vec::new();
        visit(
            crate::test_paths::crate_root().join("src").as_path(),
            &mut hits,
        );
        assert!(
            hits.is_empty(),
            "HOME/XDG_CONFIG_HOME/CAS_AGENT_ROLE mutations must use TestEnvGuard, and lib tests must not mutate \
             process-global PATH; use per-Command environment instead: {hits:?}"
        );

        // A grouped Cargo harness is one executable. Recompiling the guard
        // in its source suites creates independent locks for the same env.
        let root = crate::test_paths::crate_root();
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let harnesses: Vec<_> = manifest
            .lines()
            .filter_map(|line| line.trim().strip_prefix("path = \""))
            .filter_map(|line| line.strip_suffix('"'))
            .map(|path| root.join(path))
            .collect();
        let mut dirs = vec![root.join("tests")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !source
                            .lines()
                            .any(|line| line.trim() == "mod test_env_guard;")
                            || harnesses.contains(&path),
                        "{} compiles a second environment lock; import the harness guard",
                        path.display()
                    );
                }
            }
        }
    }
}

// Re-export cas-types as types for backward compatibility
pub use cas_types as types;

// MCP server (always available; factory agents depend on `cas serve`)
pub mod mcp;

// Re-exports for convenience
pub use error::{CasError, Result};
pub use types::{
    Agent, ChangeType, CommitLink, Entry, EntryType, Event, FileChange, Prompt, Rule, RuleStatus,
    Session, SessionOutcome, Skill, Spec, Task, TaskStatus, Verification, Worktree, WorktreeStatus,
};


pub use cas_workflow::finding_triage;
