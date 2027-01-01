//! The checks GitHub requires on a branch, from classic protection and rulesets.

use crate::branch_ci::{GhApiOutput, gh_api_get};
use serde_json::Value;
use std::path::Path;

#[derive(serde::Deserialize)]
pub struct RequiredCheck {
    pub context: String,
    #[serde(alias = "integration_id")]
    pub app_id: Option<i64>,
}

/// GitHub's definitive answers that the branch has no required-check metadata
/// to give: a plan without branch protection (403 "Upgrade to GitHub ... or
/// make this repository public"), an unprotected branch (404 "Branch not
/// protected") or a protected one that requires no status checks (404
/// "Required status checks not enabled"). A rate limit, a missing token scope or a transport failure is
/// not one of them: those say nothing about what the repository requires.
fn declares_no_required_checks(output: &GhApiOutput) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let body_status = match body.get("status") {
        Some(Value::String(status)) => status.clone(),
        Some(Value::Number(status)) => status.to_string(),
        _ => String::new(),
    };
    let refused = |code: &str, phrases: &[&str]| {
        (body_status == code || stderr.contains(&format!("(http {code})")))
            && phrases
                .iter()
                .all(|phrase| message.contains(*phrase) || stderr.contains(*phrase))
    };
    refused("403", &["upgrade to github", "make this repository public"])
        || refused("404", &["branch not protected"])
        || refused("404", &["required status checks not enabled"])
}

/// The checks classic protection requires on a branch. An empty list is GitHub saying the
/// branch declares none (plan without protection, unprotected branch, or none
/// configured). Any other failure to read them is an error.
fn classic_checks(output: GhApiOutput) -> Result<Vec<RequiredCheck>, String> {
    let unavailable = "required-check metadata could not be read (API failure); cannot establish CI authority";
    if !output.success {
        if declares_no_required_checks(&output) {
            return Ok(Vec::new());
        }
        return Err(format!("{unavailable}: {}", output.status));
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|_| unavailable)?;
    let mut checks: Vec<RequiredCheck> = serde_json::from_value(
        value
            .get("checks")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
    )
    .map_err(|_| unavailable)?;
    // Legacy protection metadata binds contexts without an app restriction.
    if checks.is_empty() {
        let contexts: Vec<String> = serde_json::from_value(
            value
                .get("contexts")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([])),
        )
        .map_err(|_| unavailable)?;
        checks = contexts
            .into_iter()
            .map(|context| RequiredCheck {
                context,
                app_id: None,
            })
            .collect();
    }
    if checks.iter().any(|check| check.context.trim().is_empty()) {
        return Err(unavailable.into());
    }
    Ok(checks)
}

/// The checks a branch's rulesets require. Classic protection does not list
/// them. A required workflow names no check, so nothing here can prove it ran.
fn ruleset_checks(output: GhApiOutput) -> Result<Vec<RequiredCheck>, String> {
    let unavailable = "branch rules could not be read; cannot establish CI authority";
    if !output.success {
        return if declares_no_required_checks(&output) { Ok(Vec::new()) } else { Err(format!("{unavailable}: {}", output.status)) };
    }
    let rules: Vec<Value> = serde_json::from_slice(&output.stdout).map_err(|_| unavailable)?;
    // One page is read: a full one may hide a requirement.
    if rules.len() >= 100 { return Err(unavailable.into()); }
    let mut checks = Vec::new();
    for rule in rules {
        match rule.get("type").and_then(Value::as_str).ok_or(unavailable)? {
            "required_status_checks" => {
                let listed = rule.pointer("/parameters/required_status_checks").cloned().ok_or(unavailable)?;
                checks.extend(serde_json::from_value::<Vec<RequiredCheck>>(listed).map_err(|_| unavailable)?);
            }
            "workflows" => return Err("a ruleset requires workflows, which check-runs cannot prove ran".into()),
            _ => {}
        }
    }
    if checks.iter().any(|check| check.context.trim().is_empty()) { return Err(unavailable.into()); }
    Ok(checks)
}

/// Every check GitHub requires on `branch`. Empty means GitHub declares none;
/// a failure to read either source is an error.
pub fn required_checks(canonical: &str, branch: &str, cwd: &Path, binary: &Path) -> Result<Vec<RequiredCheck>, String> {
    let branch = urlencoding::encode(branch);
    let mut checks = classic_checks(gh_api_get(
        &format!("repos/{canonical}/branches/{branch}/protection/required_status_checks"), cwd, binary))?;
    for check in ruleset_checks(gh_api_get(&format!("repos/{canonical}/rules/branches/{branch}"), cwd, binary))? {
        if !checks.iter().any(|known| known.context == check.context && known.app_id == check.app_id) {
            checks.push(check);
        }
    }
    Ok(checks)
}
