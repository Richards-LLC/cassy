//! Feature × harness parity table (cas-e615).
//!
//! Every Cassy feature a worker depends on declares one cell per harness, so a
//! feature cannot ship on Claude alone by accident. The tests below fail on a
//! missing cell and on a `Supported` cell whose evidence does not exist;
//! `cas factory preflight` prints each harness's gaps.
//!
//! * `Supported`: a named test or a passing check in the harness's current
//!   conformance receipt proves it.
//! * `Gap`: not proven today; the task owns the fix, or the run that proves it.
//! * `NotApplicable`: the harness cannot or should not have the feature.
//!
//! No column for OpenCode (no conformance ledger; its run was cancelled).

use crate::conformance::Harness;

/// The worker harnesses the table covers.
pub const PARITY_HARNESSES: [Harness; 4] = [
    Harness::ClaudeCode,
    Harness::CodexCli,
    Harness::GrokBuild,
    Harness::AntigravityCli,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// Id of a passing check in the cell's harness's current receipt.
    Receipt(&'static str),
    /// A test: file path from the workspace root and function name.
    Test {
        file: &'static str,
        name: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell {
    Supported(Evidence),
    /// Id of the task that owns the gap.
    Gap(&'static str),
    NotApplicable(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Feature {
    pub id: &'static str,
    pub what: &'static str,
    pub cells: &'static [(Harness, Cell)],
}

const fn by_receipt(check: &'static str) -> Cell {
    Cell::Supported(Evidence::Receipt(check))
}

const fn by_test(file: &'static str, name: &'static str) -> Cell {
    Cell::Supported(Evidence::Test { file, name })
}

const HOOK_TESTS: &str = "cas-cli/src/cli/hook_tests/tests.rs";
const OBSERVE_TRANSCRIPTS: &str = "crates/cas-observe/src/transcripts/tests.rs";
const LIMITS: &str = "cas-cli/src/cli/limits.rs";
const CODEX_LIMITS: &str = "crates/cas-workflow/src/account_registry/usage.rs";
const AGY_LIMITS: &str = "cas-cli/src/cli/limits/antigravity.rs";
const PRE_TOOL: &str = "crates/cas-hooks/src/handlers/handlers_events/pre_tool.rs";
const SETTINGS_TEST: &str = "test_configure_creates_settings";
const AGY_ADAPTER: &str = "cas-cli/src/cli/hook/agy_adapter.rs";
const AGY_CONFIG: &str = "crates/cas-pty/src/agy_config.rs";
// Native Codex 0.174 firing receipt: art-99f74fe0 (cas-a641), both handlers exit 0.
const CODEX_CONTEXT_HOOK_TEST: &str =
    "codex_hooks_drain_ten_then_two_pending_messages_and_mid_turn_mail";

use Harness::{AntigravityCli as Agy, ClaudeCode as Claude, CodexCli as Codex, GrokBuild as Grok};

/// PreToolUse is carried by `guard_tool_names` and `guard_fails_closed`.
pub const FEATURES: &[Feature] = &[
    Feature {
        id: "instructions_load",
        what: "project instructions and rules reach the worker at launch",
        cells: &[
            (Claude, by_receipt("rules_only_canary")),
            (Codex, by_receipt("instructions")),
            (Grok, by_receipt("worker_role_rules")),
            (Agy, by_receipt("worker_contract_in_launch_prompt")),
        ],
    },
    Feature {
        id: "mcp_tools",
        what: "task, memory, search and coordination are callable directly under the harness's own prefix",
        cells: &[
            // Claude would start them behind tool search; the server publishes them always loaded.
            (
                Claude,
                by_test(
                    "crates/cas-mcp-server/src/tools/service/tool_schema.rs",
                    "core_tools_publish_always_load_by_role",
                ),
            ),
            (Codex, by_receipt("mcp_operations")),
            (Grok, by_receipt("persistent_mcp_discovery_and_namespace")),
            (Agy, by_receipt("cas_mcp_tools_via_call_mcp_tool")),
        ],
    },
    Feature {
        id: "hook_session_start",
        what: "SessionStart fires and Cassy's handler runs",
        cells: &[
            (Claude, by_test(HOOK_TESTS, SETTINGS_TEST)),
            (
                Codex,
                by_test(
                    "cas-cli/src/hooks_app_tests/lib_internal_llm.rs",
                    "codex_factory_session_start_registers_only_the_cas_session_identity_cas_d0fe",
                ),
            ),
            (Grok, by_test(HOOK_TESTS, SETTINGS_TEST)),
            // Fires live: receipt check `hooks_fire_live`. The handler acts on the pane's session.
            (
                Agy,
                by_test(
                    "crates/cas-hooks/src/lib.rs",
                    "an_agy_factory_hook_acts_on_the_cas_session_not_its_conversation_id",
                ),
            ),
        ],
    },
    Feature {
        id: "hook_post_tool_use",
        what: "PostToolUse fires and Cassy's handler runs",
        cells: &[
            (Claude, by_test(HOOK_TESTS, SETTINGS_TEST)),
            (
                Codex,
                by_test("cas-cli/src/cli/hook/config_gen.rs", CODEX_CONTEXT_HOOK_TEST),
            ),
            (
                Grok,
                by_test(
                    "crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs",
                    "grok_terminal_tool_normalizes_to_bash",
                ),
            ),
            // Fires live: receipt check `hooks_fire_live`.
            (
                Agy,
                by_test(
                    AGY_ADAPTER,
                    "an_agy_payload_is_lifted_into_the_claude_shape_the_guards_read",
                ),
            ),
        ],
    },
    Feature {
        id: "hook_user_prompt_submit",
        what: "UserPromptSubmit fires, so queued messages reach a running turn",
        cells: &[
            (Claude, by_test(HOOK_TESTS, SETTINGS_TEST)),
            (
                Codex,
                by_test("cas-cli/src/cli/hook/config_gen.rs", CODEX_CONTEXT_HOOK_TEST),
            ),
            // Live Grok firing receipt: art-3864251e (cas-d2f3), UserPromptSubmit exit 0.
            (Grok, by_test(HOOK_TESTS, SETTINGS_TEST)),
            // PreInvocation, installed as `cas hook UserPromptSubmit`, delivers queued mail
            // at the start of a turn (receipt check `turn_start_message_delivery`); agy's
            // model ignores a mid-turn injection, so that is the whole of the delivery.
            (
                Agy,
                by_test(
                    AGY_ADAPTER,
                    "a_pre_invocation_hook_delivers_mail_only_at_the_first_model_call_of_a_turn",
                ),
            ),
        ],
    },
    Feature {
        id: "hook_stop",
        what: "Stop fires and Cassy's handler runs",
        cells: &[
            (Claude, by_test(HOOK_TESTS, SETTINGS_TEST)),
            (
                Codex,
                by_test(
                    HOOK_TESTS,
                    "test_configure_codex_merges_hooks_and_is_idempotent",
                ),
            ),
            // Live Grok firing receipt: art-3864251e (cas-d2f3), Stop exit 0.
            (Grok, by_test(HOOK_TESTS, SETTINGS_TEST)),
            // Fires live: receipt check `hooks_fire_live`.
            (
                Agy,
                by_test(
                    AGY_ADAPTER,
                    "stop_block_becomes_continue_and_session_context_becomes_an_inject_step",
                ),
            ),
        ],
    },
    Feature {
        id: "guard_tool_names",
        what: "the workspace guard denies outside-worktree writes under the harness's own tool names",
        cells: &[
            (
                Claude,
                by_test(
                    "crates/cas-hooks/src/handlers/handlers_tests/factory_auto_approve.rs",
                    "worker_write_outside_registered_worktree_is_denied_without_cas_root",
                ),
            ),
            (
                Codex,
                by_test(
                    PRE_TOOL,
                    "apply_patch_targets_every_added_updated_deleted_and_moved_file_cas_49c0",
                ),
            ),
            // Grok's write and run_terminal_command bypass it.
            (Grok, Cell::Gap("cas-f9be")),
            // Live denial of a /tmp write: receipt check `pretooluse_deny_live`.
            (
                Agy,
                by_test(
                    AGY_ADAPTER,
                    "an_agy_write_outside_the_worktree_leaves_as_exit_zero_deny_json",
                ),
            ),
        ],
    },
    Feature {
        id: "guard_fails_closed",
        what: "a crashed or timed-out guard denies the tool instead of letting it run",
        cells: &[
            (Claude, Cell::Gap("cas-9c16")),
            (Codex, Cell::Gap("cas-9c16")),
            (Grok, Cell::Gap("cas-9c16")),
            // The hook is an `sh` wrapper that prints the deny itself; live: `guard_fail_closed_wrapper`.
            (
                Agy,
                by_test(AGY_CONFIG, "a_missing_cas_binary_refuses_the_call"),
            ),
        ],
    },
    Feature {
        id: "delivery_loop",
        what: "commit, push and park run from a worker",
        cells: &[
            // Live Claude park+verifier: art-3864251e (cas-d2f3); cas-6582 / cas-bdd1.
            (Claude, by_receipt("delivery_loop_park_and_verifier")),
            (Codex, Cell::Gap("cas-956b")),
            (Grok, by_receipt("worker_task_edit_commit_lifecycle")),
            (Agy, by_receipt("delivery_loop_park")),
        ],
    },
    Feature {
        id: "liveness",
        what: "worker_status reads real turn state from the harness's session record",
        cells: &[
            (
                Claude,
                by_test(
                    "crates/cas-mcp-server/src/tools/service/harness_observation.rs",
                    "claude_teammate_transcript_records_turn_boundaries_and_reaction",
                ),
            ),
            (Codex, Cell::Gap("cas-2290")),
            (Grok, by_receipt("transcript_and_liveness")),
            (
                Agy,
                by_test(
                    "crates/cas-mcp-server/src/tools/service/harness_observation.rs",
                    "agy_live_transcript_records_turn_boundaries_and_reaction",
                ),
            ),
        ],
    },
    Feature {
        id: "usage",
        what: "the worker's account usage and limit are reported",
        cells: &[
            (
                Claude,
                by_test(
                    LIMITS,
                    "native_claude_snapshot_reaches_limits_without_authentication",
                ),
            ),
            (Codex, by_test(CODEX_LIMITS, "finds_nested_codex_rate_limits")),
            (Grok, Cell::Gap("cas-3c50")),
            (
                Agy,
                by_test(
                    AGY_LIMITS,
                    "limits_row_lists_every_window_and_a_failure_is_a_plain_unavailable_row",
                ),
            ),
        ],
    },
    Feature {
        id: "transcripts",
        what: "a session's transcript resolves from the harness's own record and reads back",
        cells: &[
            (Claude, Cell::Gap("cas-6582")),
            (
                Codex,
                by_test(OBSERVE_TRANSCRIPTS, "resolve_codex_transcript_matches_by_cwd"),
            ),
            (
                Grok,
                by_test(
                    OBSERVE_TRANSCRIPTS,
                    "resolve_grok_transcript_returns_resolved_on_unique_match",
                ),
            ),
            (
                Agy,
                by_test(
                    "cas-cli/src/workflow_app_tests/cloud/peer_transcript.rs",
                    "an_agy_supervisor_excerpt_reads_its_own_redacted_conversation_only",
                ),
            ),
        ],
    },
    Feature {
        id: "skills",
        what: "the skill catalog is discoverable from the harness's own home",
        cells: &[
            (Claude, by_test(PARITY_TEST_FILE, PARITY_TEST)),
            (Codex, by_test(PARITY_TEST_FILE, PARITY_TEST)),
            (Grok, by_test(PARITY_TEST_FILE, PARITY_TEST)),
            (Agy, by_test(PARITY_TEST_FILE, PARITY_TEST)),
        ],
    },
    Feature {
        id: "interrupts",
        what: "an urgent message cancels the running turn and is delivered",
        cells: &[
            (Claude, by_receipt("urgent_esc_interrupt_and_inject")),
            (Codex, by_receipt("interruption_resume_approval_continuity")),
            (Grok, by_receipt("urgent_interrupt_redirect")),
            // Live: Esc cancels the running agy turn and the next message is read in seconds.
            (Agy, by_receipt("urgent_esc_interrupt_and_inject")),
        ],
    },
];

const PARITY_TEST_FILE: &str = "cas-cli/src/cli/factory/parity.rs";
const PARITY_TEST: &str = "parity_matrix_all_cells_pass_all_stages";

/// `(feature id, task id)` for each of the harness's gaps.
pub fn gaps(harness: Harness) -> Vec<(&'static str, &'static str)> {
    FEATURES
        .iter()
        .filter_map(|feature| {
            feature.cells.iter().find_map(|(h, cell)| match cell {
                Cell::Gap(task) if *h == harness => Some((feature.id, *task)),
                _ => None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conformance::{ConformanceStatus, harness_conformance_receipts};

    macro_rules! sources {
        ($($path:literal),+ $(,)?) => {
            &[$(($path, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../", $path)))),+]
        };
    }

    /// Files that hold evidence tests, embedded at compile time so the test
    /// needs no checkout at run time. A cited test file must be listed here.
    const SOURCES: &[(&str, &str)] = sources!(
        "cas-cli/src/cli/factory/parity.rs",
        "cas-cli/src/cli/hook/config_gen.rs",
        "cas-cli/src/cli/hook/agy_adapter.rs",
        "cas-cli/src/cli/hook_tests/tests.rs",
        "cas-cli/src/cli/limits.rs",
        "cas-cli/src/cli/limits/antigravity.rs",
        "cas-cli/src/hooks_app_tests/lib_internal_llm.rs",
        "crates/cas-observe/src/transcripts/tests.rs",
        "crates/cas-mcp-server/src/tools/service/harness_observation.rs",
        "crates/cas-mcp-server/src/tools/service/tool_schema.rs",
        "cas-cli/src/workflow_app_tests/cloud/peer_transcript.rs",
        "crates/cas-hooks/src/handlers/handlers_events/pre_tool.rs",
        "crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs",
        "crates/cas-hooks/src/handlers/handlers_tests/factory_auto_approve.rs",
        "crates/cas-hooks/src/lib.rs",
        "crates/cas-pty/src/agy_config.rs",
        "crates/cas-workflow/src/account_registry/usage.rs",
    );

    fn evidence_exists(harness: Harness, evidence: &Evidence) -> bool {
        match evidence {
            Evidence::Receipt(check) => harness_conformance_receipts()
                .expect("embedded receipts parse")
                .iter()
                .filter(|receipt| receipt.harness == harness)
                .flat_map(|receipt| &receipt.checklist)
                .any(|c| c.id == *check && c.status == ConformanceStatus::Pass),
            Evidence::Test { file, name } => SOURCES
                .iter()
                .find(|(path, _)| path == file)
                .is_some_and(|(_, source)| source.contains(&format!("fn {name}("))),
        }
    }

    /// Everything wrong with a table: a harness without exactly one cell, a
    /// `Supported` cell whose evidence is missing, a malformed gap or reason.
    fn problems(features: &[Feature]) -> Vec<String> {
        let mut found = Vec::new();
        for feature in features {
            for harness in PARITY_HARNESSES {
                let cells: Vec<_> = feature
                    .cells
                    .iter()
                    .filter(|(h, _)| *h == harness)
                    .collect();
                if cells.len() != 1 {
                    found.push(format!(
                        "{}: {} cells for {harness:?}, need exactly one",
                        feature.id,
                        cells.len()
                    ));
                }
            }
            for (harness, cell) in feature.cells {
                match cell {
                    Cell::Supported(evidence) if !evidence_exists(*harness, evidence) => found
                        .push(format!(
                            "{}: {harness:?} evidence not found: {evidence:?}",
                            feature.id
                        )),
                    Cell::Gap(task) if !task.starts_with("cas-") => {
                        found.push(format!("{}: {harness:?} gap names no task", feature.id))
                    }
                    Cell::NotApplicable("") => {
                        found.push(format!("{}: {harness:?} gives no reason", feature.id))
                    }
                    _ => {}
                }
            }
        }
        found
    }

    #[test]
    fn every_feature_declares_every_harness_and_every_supported_cell_has_evidence() {
        assert_eq!(problems(FEATURES), Vec::<String>::new());
    }

    #[test]
    fn a_missing_cell_and_dangling_evidence_are_reported() {
        const BROKEN: &[Feature] = &[Feature {
            id: "broken",
            what: "fixture",
            cells: &[
                (Claude, by_test("cas-cli/src/lib.rs", "no_such_test")),
                (Codex, by_receipt("no_such_check")),
            ],
        }];
        let found = problems(BROKEN);
        assert_eq!(found.len(), 4, "{found:?}");
        for missing in ["GrokBuild", "AntigravityCli"] {
            assert!(
                found
                    .iter()
                    .any(|p| p.contains(missing) && p.contains("0 cells")),
                "{missing}: {found:?}"
            );
        }
        assert!(found.iter().any(|p| p.contains("no_such_test")));
        assert!(found.iter().any(|p| p.contains("no_such_check")));
    }
}
