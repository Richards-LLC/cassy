//! How much independent review a delivery needs, from the paths it changes.
//!
//! Tier 0 changes nothing that runs: CI and the close's mechanical gates are its
//! review, with no QA journeys or ledger row. Tier 1 gets one verifier and the
//! impacted journeys. Tier 2 changes what enforces the rules (guards, hooks, CI,
//! release and close-gate code), so its verifier and its QA ledger also probe
//! adversarially. The highest tier any path reaches applies to the delivery.
//! Anything unmeasurable stays at today's path, one verifier. Verification and QA
//! share this classifier, so a delivery has one tier however it is reviewed.
//! Code review happens before merge in every QA mode. Release cuts reuse those
//! approvals; a batch QA ledger never supplies code-review authority.
use cas_types::{Task, TaskType};

/// A supervisor's label that keeps a verifier on an otherwise Tier 0 delivery.
pub const FORCE_VERIFIER_LABEL: &str = "force-verifier";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VerificationTier {
    Mechanical,
    Standard,
    Adversarial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierDecision {
    pub tier: VerificationTier,
    pub(crate) reason: String,
    pub tip: String,
}

impl TierDecision {
    /// One note per delivered tip, so a retried close does not repeat it.
    // gate[N-19 notice]: VERIFICATION TIER task note
    pub(crate) fn note(&self) -> String {
        let review = match self.tier {
            VerificationTier::Mechanical => "no independent verifier; CI and mechanical gates only",
            VerificationTier::Standard => "one independent verifier",
            VerificationTier::Adversarial => {
                "independent verifier plus an adversarial probe of the changed enforcement"
            }
        };
        format!("🧭 VERIFICATION TIER {} at {}: {review}. {}", self.tier.number(), self.tip, self.reason)
    }
}

impl VerificationTier {
    /// The tier as the notes, docs and the verifier's review inputs name it.
    pub(crate) const fn number(self) -> u8 {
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
    "cas-cli/src/ops/delivery_provenance",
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

/// Whether a QA ledger records an adversarial probe: a row whose cell names one.
pub(crate) fn ledger_records_adversarial_probe(ledger: &str) -> bool {
    ledger.lines().any(|line| {
        line.starts_with('|')
            && line.split('|').nth(2).is_some_and(|cell| cell.to_ascii_lowercase().contains("adversarial"))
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

pub(crate) fn recorded_target(task: &Task) -> Option<&str> {
    let delivery = &task.deliverables;
    delivery.work_target.as_ref()
        .or_else(|| delivery.factory_branch_start.as_ref().map(|start| &start.work_target))
        .map(|target| target.target_branch.as_str())
}

/// The delivered tier, measured on the delivery's own effect against its
/// current target: nothing the target changed since is charged to it.
/// cas-bc15: request_changes retires the anchor; the latest retired one is
/// still the delivery a release verdict names.
pub fn tier_for_delivery(task: &Task, repo: &std::path::Path) -> Option<TierDecision> {
    if task.task_type == TaskType::Epic {
        return None;
    }
    let tip = task.deliverables.factory_branch_anchor.as_deref()
        .or(task.deliverables.historical_factory_branch_anchors.last().map(String::as_str))?;
    let identity = crate::delivery_identity::DeliveryIdentity::measure(
        repo,
        tip,
        recorded_target(task)?,
        task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str()),
    )?;
    tier_for_tip(task, tip, &identity.paths)
}

pub(crate) fn tier_for_tip(task: &Task, tip: &str, paths: &[String]) -> Option<TierDecision> {
    let (mut tier, mut reason) = tier_for_paths(paths)?;
    if tier == VerificationTier::Mechanical && task.labels.iter().any(|label| label == FORCE_VERIFIER_LABEL) {
        tier = VerificationTier::Standard;
        reason = format!("A supervisor set the {FORCE_VERIFIER_LABEL} label.");
    }
    Some(TierDecision { tier, reason, tip: tip.to_string() })
}

/// Receipt callbacks retain the delivery's ordinary review path. Code
/// approvals belong to the pre-merge verifier in every QA mode.
pub(crate) fn own_review(cas_root: &std::path::Path, task: &Task, repo: &std::path::Path) -> Option<String> {
    if !crate::config::Config::load(cas_root).is_ok_and(|config| config.qa().mode == crate::config::QaMode::Batch) {
        return Some("qa.mode is not batch, so its own verifier closes it".into());
    }
    if crate::fast_lane::owns_review(cas_root, task, repo, None) {
        return Some("eligible fast lane: its own pre-merge verifier and trusted post-merge receipt".into());
    }
    if task.labels.iter().any(|label| label == FORCE_VERIFIER_LABEL) {
        return Some(format!("the {FORCE_VERIFIER_LABEL} label asks for its own verifier"));
    }
    if crate::rapid_response::active_for_task_at(cas_root, task, None).is_some() {
        return Some("a rapid-response window closes it on its own merge".into());
    }
    match tier_for_delivery(task, repo).map(|decision| decision.tier) {
        Some(VerificationTier::Standard) => {
            Some("Tier 1: its own pre-merge verifier in every QA mode".into())
        },
        Some(VerificationTier::Mechanical) => {
            Some("Tier 0 (docs/tests only): task close passes on CI and the mechanical gates".into())
        }
        Some(VerificationTier::Adversarial) => {
            Some("Tier 2: its own verifier with an adversarial probe, then task close".into())
        }
        None => Some(
            "no measurable delivery (no recorded start or anchor): close it with task close commit_receipt=<merged sha>".into(),
        ),
    }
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
            "cas-cli/src/ops/delivery_provenance.rs",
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
            "crates/cas-mcp-server/src/tools/core/task/lifecycle/review_tier/paths.rs",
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

    #[test]
    fn a_ledger_probe_is_a_row_naming_one() {
        let row = "| P1 | Adversarial probe of the guard | refused | refused | PASS | fixture | a.txt | - |";
        assert!(ledger_records_adversarial_probe(row));
        assert!(!ledger_records_adversarial_probe("Adversarial probes were not run.\n| M1 | Walk | ok | ok | PASS | fixture | a.txt | - |"));
    }
}
