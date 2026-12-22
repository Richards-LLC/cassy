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

pub use cas_landing::review_tier::{FORCE_VERIFIER_LABEL, VerificationTier, tier_for_paths};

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

/// Whether a QA ledger records an adversarial probe: a row whose cell names one.
pub(crate) fn ledger_records_adversarial_probe(ledger: &str) -> bool {
    ledger.lines().any(|line| {
        line.starts_with('|')
            && line.split('|').nth(2).is_some_and(|cell| cell.to_ascii_lowercase().contains("adversarial"))
    })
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

    #[test]
    fn a_ledger_probe_is_a_row_naming_one() {
        let row = "| P1 | Adversarial probe of the guard | refused | refused | PASS | fixture | a.txt | - |";
        assert!(ledger_records_adversarial_probe(row));
        assert!(!ledger_records_adversarial_probe("Adversarial probes were not run.\n| M1 | Walk | ok | ok | PASS | fixture | a.txt | - |"));
    }
}
