//! Epic design review: the review state lives in `cas_delivery`; the
//! operator-only lift stays here, in the application that owns operator
//! policy. The authority-refusal baseline
//! (`cas-cli/gate-audit-authority-baseline.json`) keys this refusal by this
//! path.

use std::path::Path;

use anyhow::Result;

pub(crate) use cas_delivery::epic_design_review::*;

/// The operator CLI is the sole lift writer. The lift lives under operator/
/// so neither generic task patches nor agent shell writes can clear a pause;
/// `cas_delivery` repeats this check at the writer.
pub(crate) fn lift(root: &Path, epic_id: &str, reason: &str) -> Result<()> {
    use crate::config::operator_policy::{InvocationContext, operator_action_refusal};
    if let Some(refusal) = operator_action_refusal(
        "Lifting an epic design review pause",
        "run `cas factory design-review-lift` yourself from your own terminal",
        &InvocationContext::from_process(),
    ) {
        anyhow::bail!(crate::cloud::presence::wrap_line(&refusal).trim_end().to_string());
    }
    cas_delivery::epic_design_review::lift(root, epic_id, reason)
}
