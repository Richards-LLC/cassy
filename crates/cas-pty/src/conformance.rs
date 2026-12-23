//! Typed, machine-readable harness conformance receipts.
//!
//! Preflight code consumes this schema directly. Markdown diaries remain useful
//! operator context, but are never the source of truth for validation status.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    CodexCli,
    GrokBuild,
    OpenCode,
    /// Google Antigravity CLI (`agy`). EPIC cas-1314.
    AntigravityCli,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConformanceStatus {
    Pass,
    Fail,
    NotCovered,
}

/// Serving route covered by a harness conformance/support claim.
///
/// OpenCode can reach the same model through the local OpenAI-compatible
/// server or through distinct hosted billing lanes. Keeping the lane typed
/// prevents a receipt for one route from being read as evidence for another.
/// Existing Claude/Codex/Grok receipts omit this field for backwards
/// compatibility; OpenCode receipts must set it. `Hosted` is retained only
/// as a deserialization/fixture compatibility value from T8; new receipts
/// must use one of the named hosted lanes.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ServingRoute {
    Local,
    #[serde(rename = "hosted-token-plan")]
    HostedTokenPlan,
    #[serde(rename = "hosted-payg")]
    HostedPayg,
    /// A hosted provider whose login OpenCode itself holds.
    #[serde(rename = "hosted-login")]
    HostedLogin,
    #[serde(rename = "hosted")]
    Hosted,
}

/// Secret-free identity of the serving stack covered by a receipt.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServingIdentity {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ConformanceCheck {
    pub id: String,
    pub required: bool,
    pub status: ConformanceStatus,
    pub evidence_refs: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ConformanceEvidence {
    pub id: String,
    pub kind: String,
    pub reference: String,
    pub summary: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HarnessConformanceReceipt {
    pub schema_version: u32,
    pub receipt_id: String,
    pub harness: Harness,
    /// Route covered by this receipt.  Optional only so pre-route receipts
    /// already committed for the other harnesses remain readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ServingRoute>,
    /// Provider/model/endpoint identity with credentials intentionally absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_identity: Option<ServingIdentity>,
    pub harness_version: String,
    /// Version selected by the host's default harness command at validation
    /// time. A differing value is a typed stale/warn signal for preflight,
    /// not grounds to rewrite which binary the receipt actually validated.
    #[serde(default)]
    pub observed_default_harness_version: Option<String>,
    pub validated_at: String,
    pub result: ConformanceStatus,
    pub checklist: Vec<ConformanceCheck>,
    pub evidence: Vec<ConformanceEvidence>,
}

impl HarnessConformanceReceipt {
    /// Whether this receipt names the route and serving stack it validates.
    /// Legacy receipts for the original harnesses may omit both fields, but a
    /// new OpenCode receipt cannot be accepted without an explicit identity.
    pub fn has_explicit_serving_identity(&self) -> bool {
        self.route.is_some() && self.serving_identity.is_some()
    }

    /// A version is eligible for CAS's validated pin only when the receipt and
    /// every required checklist entry pass. This intentionally fails closed.
    pub fn validates_pin(&self) -> bool {
        self.result == ConformanceStatus::Pass
            && (self.harness != Harness::OpenCode || self.has_explicit_serving_identity())
            && self
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass)
    }

    pub fn observed_default_matches_validated(&self) -> Option<bool> {
        self.observed_default_harness_version
            .as_ref()
            .map(|version| version == &self.harness_version)
    }
}

const CLAUDE_21337_RECEIPT: &str =
    include_str!("../conformance/claude-code-2.1.337-2026-12-07.json");

/// Compare an observed harness version with a validated receipt's pin, so a
/// newer binary is usable drift and an older one is below the floor. The CLI's
/// version line may carry a name, a `v` prefix or a build suffix (`grok 1.0.106
/// (f5c6f2a85b5a) [stable]`, `codex-cli 0.166.0`). Unknown forms return `None`.
pub fn compare_version_to_pin(observed: &str, validated: &str) -> Option<std::cmp::Ordering> {
    fn parse(value: &str) -> Option<([u64; 3], bool)> {
        value.split_whitespace().find_map(|word| {
            let word =
                word.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-');
            let word = word
                .strip_prefix('v')
                .or_else(|| word.strip_prefix('V'))
                .unwrap_or(word);
            let (core, prerelease) = word
                .split_once('-')
                .map_or((word, false), |(core, suffix)| (core, !suffix.is_empty()));
            let mut parts = core.split('.');
            let triplet = [
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            ];
            parts.next().is_none().then_some((triplet, prerelease))
        })
    }

    let (observed, observed_prerelease) = parse(observed)?;
    let (validated, validated_prerelease) = parse(validated)?;
    Some(
        observed
            .cmp(&validated)
            .then_with(|| validated_prerelease.cmp(&observed_prerelease)),
    )
}

const CODEX_0149_RECEIPT: &str = include_str!("../conformance/codex-cli-0.149.1-2026-08-25.json");
const CODEX_0156_RECEIPT: &str = include_str!("../conformance/codex-cli-0.156.0-2026-09-23.json");
const CODEX_0174_RECEIPT: &str =
    include_str!("../conformance/codex-cli-0.174.0-linux-2026-12-07.json");
const GROK_02114_RECEIPT: &str = include_str!("../conformance/grok-build-0.2.114-2026-07-30.json");
const GROK_0105_RECEIPT: &str = include_str!("../conformance/grok-build-1.0.5-2026-08-25.json");
const GROK_0140_RECEIPT: &str = include_str!("../conformance/grok-build-1.0.40-2026-09-23.json");
const GROK_01106_RECEIPT: &str =
    include_str!("../conformance/grok-build-1.0.106-2026-12-07.json");
const AGY_1526_RECEIPT: &str =
    include_str!("../conformance/antigravity-cli-1.5.26-2026-12-08.json");
const OPENCODE_267_LOCAL_RECEIPT: &str =
    include_str!("../conformance/opencode-2.6.7-local-qwen4-2026-12-22.json");
const OPENCODE_267_DEEPSEEK_RECEIPT: &str =
    include_str!("../conformance/opencode-2.6.7-deepseek-flash-2026-12-23.json");

pub fn codex_0149_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(CODEX_0149_RECEIPT)
}

pub fn claude_21337_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(CLAUDE_21337_RECEIPT)
}

pub fn codex_0156_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(CODEX_0156_RECEIPT)
}

pub fn grok_02114_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(GROK_02114_RECEIPT)
}

pub fn grok_0105_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(GROK_0105_RECEIPT)
}

pub fn grok_0140_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(GROK_0140_RECEIPT)
}

/// Embedded Grok Build 1.0.106 worker-session conformance receipt.
pub fn grok_01106_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(GROK_01106_RECEIPT)
}

/// Embedded Antigravity CLI 1.5.26 worker conformance receipt.
pub fn agy_1526_conformance_receipt() -> Result<HarnessConformanceReceipt, serde_json::Error> {
    serde_json::from_str(AGY_1526_RECEIPT)
}

/// Latest recorded receipt for each harness that currently has typed evidence.
/// Later preflight work can consume this without parsing comments or Markdown.
pub fn harness_conformance_receipts() -> Result<Vec<HarnessConformanceReceipt>, serde_json::Error> {
    Ok(vec![
        claude_21337_conformance_receipt()?,
        serde_json::from_str(CODEX_0174_RECEIPT)?,
        grok_0140_conformance_receipt()?,
        agy_1526_conformance_receipt()?,
        serde_json::from_str(OPENCODE_267_LOCAL_RECEIPT)?,
        serde_json::from_str(OPENCODE_267_DEEPSEEK_RECEIPT)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn version_comparison_handles_cli_suffix_prefix_and_prerelease() {
        use std::cmp::Ordering;
        assert_eq!(
            compare_version_to_pin("2.1.279 (Claude Code)", "2.1.280"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_version_to_pin("v2.1.280", "2.1.280"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_version_to_pin("2.1.281", "2.1.280"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_version_to_pin("2.1.280-beta.1", "2.1.280"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_version_to_pin("grok 1.0.106 (f5c6f2a85b5a) [stable]", "1.0.40"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_version_to_pin("codex-cli 0.162.0", "0.163.0"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_version_to_pin("unknown", "2.1.280"), None);
    }

    #[test]
    fn claude_21337_receipt_is_typed_complete_and_passes_required_checks() {
        let receipt = claude_21337_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::ClaudeCode);
        assert_eq!(receipt.harness_version, "2.1.337");
        assert_eq!(receipt.observed_default_matches_validated(), Some(true));
        assert_eq!(receipt.validated_at, "2026-12-07");
        assert!(receipt.validates_pin());

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        assert!(receipt.checklist.iter().all(|check| {
            !check.evidence_refs.is_empty()
                && check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str()))
        }));
        assert!(
            receipt
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass)
        );
        let delivery_loop = receipt
            .checklist
            .iter()
            .find(|check| check.id == "delivery_loop_park_and_verifier")
            .unwrap();
        assert!(!delivery_loop.required);
        assert_eq!(delivery_loop.status, ConformanceStatus::Pass);
        assert!(!delivery_loop.detail.is_empty());
        for id in [
            "cassy_skill_precedence_over_user_cloud",
            "mcp_auto_background_after_two_minutes",
        ] {
            let check = receipt
                .checklist
                .iter()
                .find(|check| check.id == id)
                .unwrap();
            assert!(!check.required);
            assert_eq!(check.status, ConformanceStatus::NotCovered);
            assert!(!check.detail.is_empty());
        }
    }

    #[test]
    fn codex_0149_receipt_is_typed_complete_and_passes_every_required_check() {
        let receipt = codex_0149_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::CodexCli);
        assert_eq!(receipt.harness_version, "0.149.1");
        assert_eq!(receipt.validated_at, "2026-08-25");
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
        assert!(
            receipt
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass),
            "a PASS receipt must pass every required check"
        );
    }

    #[test]
    fn codex_0156_receipt_is_typed_complete_and_passes_every_required_check() {
        let receipt = codex_0156_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::CodexCli);
        assert_eq!(receipt.harness_version, "0.156.0");
        assert_eq!(receipt.validated_at, "2026-09-23");
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());
        assert!(receipt.checklist.iter().any(|check| {
            check.id == "complex_schema_task_create_show"
                && check.required
                && check.status == ConformanceStatus::Pass
        }));

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
        assert!(
            receipt
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass),
            "a PASS receipt must pass every required check"
        );
    }

    #[test]
    fn grok_02114_receipt_is_typed_complete_and_passes_every_required_check() {
        let receipt = grok_02114_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::GrokBuild);
        assert_eq!(receipt.harness_version, "0.2.114");
        assert_eq!(
            receipt.observed_default_harness_version.as_deref(),
            Some("0.2.117")
        );
        assert_eq!(receipt.observed_default_matches_validated(), Some(false));
        assert_eq!(receipt.validated_at, "2026-07-30");
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
    }

    #[test]
    fn grok_0105_receipt_is_typed_complete_and_passes_every_required_check() {
        let receipt = grok_0105_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::GrokBuild);
        assert_eq!(receipt.harness_version, "1.0.5");
        assert_eq!(
            receipt.observed_default_harness_version.as_deref(),
            Some("1.0.5")
        );
        assert_eq!(receipt.observed_default_matches_validated(), Some(true));
        assert_eq!(receipt.validated_at, "2026-08-25");
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
        assert!(
            receipt
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass),
            "a PASS receipt must pass every required check"
        );
    }

    #[test]
    fn grok_0140_receipt_is_typed_complete_and_passes_every_required_check() {
        let receipt = grok_0140_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::GrokBuild);
        assert_eq!(receipt.harness_version, "1.0.40");
        assert_eq!(
            receipt.observed_default_harness_version.as_deref(),
            Some("1.0.41")
        );
        assert_eq!(receipt.observed_default_matches_validated(), Some(false));
        assert_eq!(receipt.validated_at, "2026-09-23");
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
        assert!(
            receipt
                .checklist
                .iter()
                .filter(|check| check.required)
                .all(|check| check.status == ConformanceStatus::Pass),
            "a PASS receipt must pass every required check"
        );
    }

    #[test]
    fn grok_01106_receipt_is_typed_complete_and_does_not_validate_pin() {
        let receipt = grok_01106_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::GrokBuild);
        assert_eq!(receipt.harness_version, "1.0.106");
        assert_eq!(
            receipt.observed_default_harness_version.as_deref(),
            Some("1.0.106")
        );
        assert_eq!(receipt.observed_default_matches_validated(), Some(true));
        assert_eq!(receipt.validated_at, "2026-12-07");
        assert_eq!(receipt.result, ConformanceStatus::Fail);
        assert!(
            !receipt.validates_pin(),
            "required PreToolUse/usage fails must block the pin"
        );

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|evidence| evidence.id.as_str())
            .collect();
        assert!(!receipt.checklist.is_empty());
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} must cite evidence",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites missing evidence: {:?}",
                check.id,
                check.evidence_refs
            );
        }
        for id in [
            "pretooluse_worktree_containment_grok_tools",
            "guard_fail_closed_and_timeout_units",
            "usage_limit_provider",
            "peer_transcript_from_worker",
        ] {
            let check = receipt
                .checklist
                .iter()
                .find(|check| check.id == id)
                .unwrap_or_else(|| panic!("missing required fail {id}"));
            assert!(check.required);
            assert_eq!(check.status, ConformanceStatus::Fail);
        }
    }

    #[test]
    fn failed_required_check_blocks_pin_even_if_top_level_remains_pass() {
        let mut receipt = codex_0149_conformance_receipt().unwrap();
        receipt
            .checklist
            .iter_mut()
            .find(|check| check.required)
            .expect("receipt has a required check")
            .status = ConformanceStatus::Fail;
        assert!(
            !receipt.validates_pin(),
            "required-check failure must independently prevent a pin bump"
        );
    }

    #[test]
    fn latest_receipts_are_unique_by_harness_and_model() {
        let receipts = harness_conformance_receipts().unwrap();
        let unique: HashSet<_> = receipts
            .iter()
            .map(|receipt| (receipt.harness, receipt.serving_identity.as_ref().map(|identity| &identity.model)))
            .collect();
        assert_eq!(receipts.len(), unique.len());
    }

    #[test]
    fn opencode_receipt_requires_explicit_route_and_round_trips_identity() {
        let mut receipt = codex_0149_conformance_receipt().unwrap();
        receipt.harness = Harness::OpenCode;
        assert!(!receipt.validates_pin());

        receipt.route = Some(ServingRoute::HostedPayg);
        receipt.serving_identity = Some(ServingIdentity {
            provider: "alibaba".to_string(),
            model: "qwen3.8-max".to_string(),
            endpoint: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_string(),
        });
        assert!(receipt.has_explicit_serving_identity());
        assert!(receipt.validates_pin());

        let encoded = serde_json::to_string(&receipt).unwrap();
        assert!(encoded.contains("\"route\":\"hosted-payg\""));
        assert!(encoded.contains("\"serving_identity\""));
        assert!(!encoded.contains("DASHSCOPE_API_KEY"));
        let decoded: HarnessConformanceReceipt = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.route, Some(ServingRoute::HostedPayg));
        assert_eq!(decoded.serving_identity, receipt.serving_identity);
    }

    #[test]
    fn legacy_hosted_route_receipts_remain_readable() {
        let mut receipt = codex_0149_conformance_receipt().unwrap();
        receipt.harness = Harness::OpenCode;
        receipt.route = Some(ServingRoute::Hosted);
        receipt.serving_identity = Some(ServingIdentity {
            provider: "alibaba".to_string(),
            model: "qwen3.8-max".to_string(),
            endpoint: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_string(),
        });
        let encoded = serde_json::to_string(&receipt).unwrap();
        assert!(encoded.contains("\"route\":\"hosted\""));
        let decoded: HarnessConformanceReceipt = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.route, Some(ServingRoute::Hosted));
    }

    #[test]
    fn opencode_is_receipted_for_two_models_and_1_18_23_is_history() {
        let current: Vec<_> = harness_conformance_receipts()
            .unwrap()
            .into_iter()
            .filter(|receipt| receipt.harness == Harness::OpenCode)
            .collect();
        let [local, hosted] = current.as_slice() else { panic!("two current receipts") };
        for (receipt, route, provider, model, endpoint) in [
            (local, ServingRoute::Local, "local-qwen4", "qwen4-35b", "http://127.0.0.1:5003/v1"),
            (hosted, ServingRoute::HostedLogin, "deepseek", "deepseek-flash", crate::DEEPSEEK_ENDPOINT),
        ] {
            assert_eq!(receipt.route, Some(route));
            assert_eq!(receipt.observed_default_matches_validated(), Some(true));
            assert!(receipt.validates_pin());
            assert_eq!(
                receipt.serving_identity,
                Some(ServingIdentity {
                    provider: provider.to_string(),
                    model: model.to_string(),
                    endpoint: endpoint.to_string(),
                })
            );
        }
        let history: HarnessConformanceReceipt = serde_json::from_str(include_str!(
            "../conformance/opencode-1.18.23-hosted-token-plan-2026-08-27.json"
        ))
        .unwrap();
        for receipt in [local, hosted, &history] {
            let evidence: HashSet<&str> = receipt.evidence.iter().map(|item| item.id.as_str()).collect();
            assert!(receipt.checklist.iter().all(|check| {
                !check.evidence_refs.is_empty()
                    && check.evidence_refs.iter().all(|id| evidence.contains(id.as_str()))
            }));
        }
    }

    #[test]
    fn agy_1526_receipt_is_typed_cites_evidence_and_names_what_it_did_not_cover() {
        let receipt = agy_1526_conformance_receipt().expect("embedded receipt must parse");
        assert_eq!(receipt.schema_version, 1);
        assert_eq!(receipt.harness, Harness::AntigravityCli);
        assert_eq!(receipt.harness_version, "1.5.26");
        assert_eq!(receipt.observed_default_matches_validated(), Some(true));

        let evidence_ids: HashSet<&str> = receipt
            .evidence
            .iter()
            .map(|item| item.id.as_str())
            .collect();
        for check in &receipt.checklist {
            assert!(
                !check.evidence_refs.is_empty(),
                "{} cites nothing",
                check.id
            );
            assert!(
                check
                    .evidence_refs
                    .iter()
                    .all(|id| evidence_ids.contains(id.as_str())),
                "{} cites unknown evidence",
                check.id
            );
            assert!(!check.detail.is_empty(), "{}", check.id);
        }
        let status = |id: &str| {
            receipt
                .checklist
                .iter()
                .find(|check| check.id == id)
                .unwrap_or_else(|| panic!("no check {id}"))
        };
        for id in [
            "cli_version",
            "worker_contract_in_launch_prompt",
            "cas_mcp_tools_via_call_mcp_tool",
            "delivery_loop_park",
            "pretooluse_deny_live",
            "guard_fail_closed_wrapper",
            "hooks_fire_live",
            "spawn_workers_via_factory_daemon",
        ] {
            assert!(status(id).required, "{id}");
            assert_eq!(status(id).status, ConformanceStatus::Pass, "{id}");
        }
        assert_eq!(receipt.result, ConformanceStatus::Pass);
        assert!(receipt.validates_pin());
        assert!(!status("liveness_from_agy_transcript").required);
        assert_eq!(
            status("liveness_from_agy_transcript").status,
            ConformanceStatus::NotCovered
        );
        // cas-ef31: measured live, but only a turn-start delivery, not mid-turn.
        for id in ["turn_start_message_delivery", "urgent_esc_interrupt_and_inject"] {
            assert!(!status(id).required, "{id}");
            assert_eq!(status(id).status, ConformanceStatus::Pass, "{id}");
        }
    }
}
