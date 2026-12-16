//! The model provider's safety filter refusing a turn outright.
//!
//! Codex ends the turn with the provider's own sentence and no model output.
//! One matcher serves every place Cassy meets it: the automatic verifier's
//! `codex exec` output (GH #2141) and the rollouts of Codex supervisors and
//! workers (cas-2589).

/// The provider's wording, not a Cassy code. It only decides that a run or a
/// turn failed in the provider, never what the agent concluded.
pub const PROVIDER_POLICY_REFUSAL: &str = "flagged for possible cybersecurity risk";

/// Whether this provider message is the safety-filter refusal.
pub fn is_provider_policy_refusal(message: &str) -> bool {
    message.contains(PROVIDER_POLICY_REFUSAL)
}
