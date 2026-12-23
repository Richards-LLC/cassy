//! The review tier a delivery's changed paths call for.

/// A supervisor's label that keeps a verifier on an otherwise Tier 0 delivery.
pub const FORCE_VERIFIER_LABEL: &str = "force-verifier";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerificationTier {
    Mechanical,
    Standard,
    Adversarial,
}

impl VerificationTier {
    /// The tier as the notes, docs and the verifier's review inputs name it.
    pub const fn number(self) -> u8 {
        match self {
            VerificationTier::Mechanical => 0,
            VerificationTier::Standard => 1,
            VerificationTier::Adversarial => 2,
        }
    }
}

/// Text that decides what agents do, even where it is only Markdown.
fn is_agent_instruction(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(name, "AGENTS.md" | "CLAUDE.md" | "GROK.md")
        || path.split('/').any(|part| {
            matches!(part, "builtins" | "skills" | "agents" | ".claude" | ".codex" | ".grok" | ".opencode" | ".agents")
        })
}

fn changes_nothing_that_runs(path: &str) -> bool {
    if is_agent_instruction(path) {
        return false;
    }
    let mut directories = path.split('/').collect::<Vec<_>>();
    directories.pop();
    // Markdown beside source can be compiled in, as the CLI's `*.brief.md` are.
    if directories.contains(&"src") {
        return false;
    }
    // These look like docs, but they ship or drive gates: the design and review
    // directories are `include_str!`ed by product code, and the QA catalog decides
    // which journeys a delivery owes. Only its bug families are records.
    if path.starts_with("docs/design/")
        || path.starts_with("docs/review/")
        || (path.starts_with("docs/qa/") && !path.starts_with("docs/qa/bug-families/"))
    {
        return false;
    }
    path.starts_with("docs/")
        || path.ends_with(".md")
        || path.starts_with("hub-web/e2e/")
        || directories.contains(&"tests")
}

// A Rust module can live in name.rs, name/mod.rs or any of name/'s children.
// Keep the owning path: similarly named peers do not enforce these rules.
const ENFORCEMENT_MODULES: &[&str] = &[
    "cas-cli/src/hooks",
    "cas-cli/src/ops/hooks_adapter",
    "crates/cas-factory-runtime/src/factory/daemon/runtime/delivery/provenance",
    "cas-cli/src/ops/factory_ops_host",
    "cas-cli/src/ops/workflow_host",
    "cas-cli/src/ops/delivery_host",
    "cas-cli/src/epic_design_review",
    "cas-cli/src/cli/factory/worktree_ops",
    "cas-cli/src/mcp/host",
    "cas-cli/src/mcp/tools/core/workflow_bindings",
    "crates/cas-repo-facts/src",
    "crates/cas-notices/src/close_recovery",
    "crates/cas-notices/src/timing",
    "crates/cas-landing/src",
    "crates/cas-review-facts/src",
    "crates/cas-factory-ops/src/gates",
    "crates/cas-factory-ops/src/worktree/git/branch_ops",
    "crates/cas-factory-ops/src/worktree/git/porcelain",
    "crates/cas-delivery/src/host",
    "crates/cas-delivery/src/peer_ask_gate",
    "crates/cas-delivery/src/phase_outcome",
    "crates/cas-delivery/src/model_eval",
    "crates/cas-delivery/src/epic_design_review",
    "crates/cas-workflow/src/host",
    "crates/cas-workflow/src/qa_batch/release_close",
    "crates/cas-workflow/src/factory_worker_check",
    "crates/cas-workflow/src/deterministic_red",
    "crates/cas-workflow/src/factory_session_scope",
    "crates/cas-mcp-server/src/host",
    "crates/cas-mcp-server/src/tools/core/workflow_bindings",
    "crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops",
    "crates/cas-mcp-server/src/tools/core/task/lifecycle/review_tier",
    "crates/cas-mcp-server/src/tools/core/task/lifecycle/qa_evidence_gate",
    "crates/cas-mcp-server/src/tools/core/workflow/verification_tools",
    "crates/cas-mcp-server/src/tools/core/workflow/worktree_ops",
    "crates/cas-mcp-server/src/tools/core/workflow/premerge_verification",
    // Diffs spanning the MCP extraction still name the former owners.
    "cas-cli/src/mcp/tools/core/task/lifecycle/review_tier",
    "cas-cli/src/mcp/tools/core/task/lifecycle/qa_evidence_gate",
    "cas-cli/src/mcp/tools/core/workflow/verification_tools",
    "cas-cli/src/mcp/tools/core/workflow/worktree_ops",
    "cas-cli/src/mcp/tools/core/workflow/premerge_verification",
    "cas-cli/src/mcp_app_tests/verification_tools",
    "cas-cli/tests/mcp_tools_test/task_tools/qa_evidence_gate",
];

fn enforces_the_rules(path: &str) -> bool {
    path.starts_with(".github/workflows/")
        || path.starts_with("scripts/release")
        || path.contains("merge-queue")
        || path.contains("merge_queue")
        || path.starts_with("crates/cas-hooks/src/")
        || path == "crates/cas-factory-ops/build.rs"
        || ENFORCEMENT_MODULES.iter().any(|root| {
            path.strip_prefix(root).is_some_and(|rest| rest == ".rs" || rest.starts_with('/'))
        })
}

/// The tier a set of changed paths reaches, or `None` when there are no paths.
pub fn tier_for_paths(paths: &[String]) -> Option<(VerificationTier, String)> {
    if paths.is_empty() {
        return None;
    }
    if let Some(path) = paths.iter().find(|path| enforces_the_rules(path)) {
        return Some((VerificationTier::Adversarial, format!("{path} is guard, CI, release or close-gate code.")));
    }
    if let Some(path) = paths.iter().find(|path| !changes_nothing_that_runs(path)) {
        return Some((VerificationTier::Standard, format!("{path} can change behavior.")));
    }
    Some((VerificationTier::Mechanical, format!("All {} changed paths are docs or tests.", paths.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier(paths: &[&str]) -> VerificationTier {
        let paths: Vec<String> = paths.iter().map(|path| path.to_string()).collect();
        tier_for_paths(&paths).unwrap().0
    }

    #[test]
    fn docs_and_tests_need_no_independent_verifier() {
        assert_eq!(
            tier(&[
                "CHANGELOG.md",
                "docs/qa/bug-families/x.yaml",
                "docs/release-notes/x-slack.md",
                "hub-web/e2e/journeys/x.journey.ts",
                "crates/cas-mux/tests/x.rs",
            ]),
            VerificationTier::Mechanical
        );
    }

    /// Markdown that instructs agents and ordinary source both get a verifier.
    #[test]
    fn product_source_and_agent_instructions_get_one_verifier() {
        for path in [
            "cas-cli/src/lib.rs",
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops_helpers.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/worktree_ops_extra/merge.rs",
            "crates/cas-workflow/src/host_tools/mod.rs",
            "crates/cas-workflow/src/factory_worker_check.rs.bak",
            "crates/cas-project/src/worktree_ops.rs",
            "cas-cli/src/cli/hub/server.rs",
            "crates/cas-delivery/src/epic_eta.rs",
            "crates/cas-workflow/src/account_selection.rs",
            "cas-cli/src/hooks_app_tests/fixtures.rs",
            "cas-cli/src/builtins/skills/cas-worker.md",
            "AGENTS.md",
            ".claude/agents/x.md",
            // Shaped like docs, but compiled in or read by a gate.
            "cas-cli/src/cli/qa.brief.md",
            "docs/design/design-tokens.json",
            "docs/review/pr-body.md",
            "docs/qa/journeys.yaml",
        ] {
            assert_eq!(tier(&[path]), VerificationTier::Standard, "{path}");
        }
    }

    /// A test or doc path inside enforcement code does not lower its tier.
    #[test]
    fn enforcement_code_gets_the_adversarial_probe() {
        for path in [
            "crates/cas-hooks/src/integration.rs",
            "crates/cas-hooks/src/handlers/handlers_events/pre_tool.rs",
            "crates/cas-hooks/src/handlers/handlers_events/pre_tool/git_scope.rs",
            "crates/cas-hooks/src/handlers/handlers_events/pre_tool/workspace_contract.rs",
            "crates/cas-hooks/src/handlers/handlers_events/publication_gate.rs",
            "crates/cas-hooks/src/handlers/handlers_events/worker_denied_tools.rs",
            "crates/cas-hooks/src/handlers/handlers_middle/session_stop/stop_flow.rs",
            "cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs",
            "cas-cli/src/ops/hooks_adapter.rs",
            "crates/cas-factory-runtime/src/factory/daemon/runtime/delivery/provenance.rs",
            "cas-cli/src/ops/workflow_host.rs",
            "crates/cas-workflow/src/host.rs",
            "crates/cas-workflow/src/host/mod.rs",
            "crates/cas-workflow/src/factory_worker_check/stability/rust.rs",
            "crates/cas-delivery/src/phase_outcome/decision.rs",
            "crates/cas-mcp-server/src/tools/core/workflow_bindings/verifier.rs",
            "cas-cli/src/cli/factory/worktree_ops.rs",
            "cas-cli/src/mcp/tools/core/workflow/verification_tools/approval.rs",
            "crates/cas-workflow/src/qa_batch/release_close.rs",
            "crates/cas-workflow/src/factory_worker_check.rs",
            "cas-cli/src/ops/factory_ops_host.rs",
            "cas-cli/src/ops/delivery_host.rs",
            "crates/cas-delivery/src/host.rs",
            "crates/cas-delivery/src/peer_ask_gate.rs",
            "crates/cas-delivery/src/phase_outcome.rs",
            "crates/cas-delivery/src/model_eval.rs",
            "crates/cas-delivery/src/epic_design_review.rs",
            "cas-cli/src/epic_design_review.rs",
            "crates/cas-factory-ops/build.rs",
            "crates/cas-repo-facts/src/evidence_dir.rs",
            "crates/cas-notices/src/close_recovery.rs",
            "crates/cas-notices/src/timing.rs",
            "crates/cas-factory-ops/src/gates/declarations.rs",
            "crates/cas-factory-ops/src/worktree/git/porcelain.rs",
            ".github/workflows/ci.yml",
            "scripts/release-gate.sh",
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/review_tier.rs",
            "crates/cas-landing/src/review_tier.rs",
            "crates/cas-landing/src/branch_ci/tests.rs",
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/qa_evidence_gate/checks.rs",
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops.rs",
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/close_context.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/verification_tools/approval.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/premerge_verification.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/automatic/tests.rs",
            "cas-cli/src/mcp/tools/core/workflow_bindings.rs",
            "cas-cli/src/mcp/tools/core/workflow_bindings/verifier_socket.rs",
            "crates/cas-mcp-server/src/tools/core/workflow_bindings.rs",
            "cas-cli/src/mcp/host.rs",
            "crates/cas-mcp-server/src/host.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/worktree_ops.rs",
            "crates/cas-mcp-server/src/tools/core/workflow/worktree_ops/merge_attempt.rs",
        ] {
            assert_eq!(tier(&[path]), VerificationTier::Adversarial, "{path}");
        }
    }

    #[test]
    fn a_mixed_diff_takes_its_highest_tier() {
        assert_eq!(tier(&["CHANGELOG.md", "cas-cli/src/lib.rs"]), VerificationTier::Standard);
        assert_eq!(
            tier(&["CHANGELOG.md", "cas-cli/src/lib.rs", ".github/workflows/ci.yml"]),
            VerificationTier::Adversarial
        );
    }
}
