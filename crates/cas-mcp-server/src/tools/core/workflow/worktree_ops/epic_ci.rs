//! Epic-close CI authority: required checks, or the exact merge's proven tree.

use super::{BRANCH_CI_LOOKUP_TIMEOUT, GhApiOutput, ci_git, fetch_branch_ci};
use cas_landing::required_checks::{RequiredCheck, required_checks};
use serde_json::Value;
use std::path::Path;

enum SkipPolicy {
    RejectSkipped,
    AcceptIntentionalSkips,
}

// gate-audit[skip_policy]: selector Parses target receipts for the exact-tree proof; a skipped required check still needs a matching successful source check before G-71 accepts.
fn completed_checks(
    output: GhApiOutput,
    sha: &str,
    skip_policy: SkipPolicy,
) -> Result<Vec<Value>, String> {
    let invalid =
        || format!("CI check-runs on exact SHA {sha} are missing, incomplete or unsuccessful");
    if !output.success {
        return Err(invalid());
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|_| invalid())?;
    let runs = value
        .get("check_runs")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if runs.is_empty()
        || value
            .get("total_count")
            .and_then(Value::as_u64)
            .is_some_and(|count| count > runs.len() as u64)
        || runs.iter().any(|run| {
            run.get("status").and_then(Value::as_str) != Some("completed")
                || run
                    .get("name")
                    .and_then(Value::as_str)
                    .is_none_or(|name| name.trim().is_empty())
                || run
                    .get("head_sha")
                    .and_then(Value::as_str)
                    .is_some_and(|head| head != sha)
                || !(conclusion(run) == Some("success")
                    || (matches!(skip_policy, SkipPolicy::AcceptIntentionalSkips)
                        && conclusion(run) == Some("skipped")))
        })
    {
        return Err(invalid());
    }
    Ok(runs.clone())
}

fn conclusion(run: &Value) -> Option<&str> {
    run.get("conclusion").and_then(Value::as_str)
}

fn matches_required(run: &Value, required: &RequiredCheck) -> bool {
    run.get("name").and_then(Value::as_str) == Some(required.context.as_str())
        && required
            .app_id
            .filter(|id| *id > 0)
            .is_none_or(|id| run.pointer("/app/id").and_then(Value::as_i64) == Some(id))
}

/// Every required context passed on `sha`. GitHub holds a context that has both
/// a check run and a commit status to both. A status names no app, so it cannot
/// meet an app's requirement. `runs` hold no failed or unfinished check.
fn require_contexts(
    sha: &str,
    runs: &[Value],
    required: &[RequiredCheck],
    canonical: &str,
    binary: &Path,
    cwd: &Path,
) -> Result<(), String> {
    if required.is_empty() { return Ok(()); }
    let statuses = cas_landing::branch_ci::commit_statuses(sha, cwd, canonical, binary)
        .ok_or_else(|| format!("commit statuses on exact SHA {sha} could not be read in full"))?;
    for check in required {
        let posted = statuses.iter().filter(|status| status.get("context").and_then(Value::as_str) == Some(check.context.as_str()))
            .map(|status| status.get("state").and_then(Value::as_str) == Some("success")).collect::<Vec<_>>();
        let proven = runs.iter().any(|run| matches_required(run, check))
            || (!posted.is_empty() && check.app_id.is_none_or(|id| id <= 0));
        if !proven || posted.contains(&false) {
            return Err(format!(
                "necessary CI check {:?} (app {:?}) is missing or unsuccessful",
                check.context, check.app_id
            ));
        }
    }
    Ok(())
}

/// cas-c46f: the proof of the first of `candidates` whose exact SHA has green
/// CI, else the first candidate's refusal.
pub(crate) fn epic_tip_ci_proof(
    candidates: &[String],
    branch: &str,
    default: &str,
    squash: Option<&str>,
    cwd: &Path,
) -> Result<String, String> {
    let binary = crate::github_repo::gh_binary();
    let repo = crate::github_repo::resolve_origin(cwd, &binary, BRANCH_CI_LOOKUP_TIMEOUT)?;
    let required = required_checks(&repo.canonical, default, cwd, &binary)?;
    let authority = if required.is_empty() {
        "none declared, so every check-run succeeded or was skipped".to_string()
    } else {
        required
            .iter()
            .map(|check| format!("{}@{:?}", check.context, check.app_id))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(landing) = candidates.first()
        && cas_landing::ci_triggers::runs_no_ci(cwd, &[landing], branch, default, default,
            cas_landing::ci_triggers::Landing::Landed { squash })
    {
        return Ok(format!("the repository runs no CI on {landing} and requires no check, so containment is the proof"));
    }
    let mut refusal = None;
    for sha in candidates {
        match exact_sha_ci_proof(sha, &required, &authority, &repo.canonical, &binary, cwd) {
            Ok(proof) => return Ok(proof),
            Err(reason) if refusal.is_none() => refusal = Some(reason),
            Err(_) => {}
        }
    }
    Err(refusal.unwrap_or_else(|| "no default-branch commit to read CI on".to_string()))
}

fn exact_sha_ci_proof(
    sha: &str,
    required: &[RequiredCheck],
    authority: &str,
    canonical: &str,
    binary: &Path,
    cwd: &Path,
) -> Result<String, String> {
    let target = completed_checks(
        fetch_branch_ci(sha, cwd, canonical, binary),
        sha,
        SkipPolicy::AcceptIntentionalSkips,
    )?;
    require_contexts(sha, &target, required, canonical, binary, cwd)?;
    if !target.iter().any(|run| conclusion(run) == Some("success")) {
        return Err(format!("CI on {sha} has no successful post-merge check"));
    }
    let required_skips = target
        .iter()
        .filter(|run| {
            conclusion(run) == Some("skipped")
                && required.iter().any(|check| matches_required(run, check))
        })
        .collect::<Vec<_>>();
    if required_skips.is_empty() {
        return Ok(format!(
            "CI check-runs on exact SHA {sha} passed required checks: {authority}"
        ));
    }

    // No ancestor search: only this merge's second parent may supply proof.
    // Tree equality includes the workflow definitions and all test/config bytes.
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    let merge = ci_git(
        cwd,
        &["show", "--no-patch", "--format=%P%n%T", sha],
        deadline,
    )?;
    let merge = String::from_utf8_lossy(&merge);
    let mut lines = merge.lines();
    let parents = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>();
    let tree = lines
        .next()
        .filter(|tree| !tree.is_empty())
        .ok_or("merge tree is unavailable")?;
    if parents.len() != 2 {
        return Err(format!(
            "CI skips on {sha} require an exact two-parent merge tree receipt"
        ));
    }
    let source = parents[1];
    let source_tree = ci_git(
        cwd,
        &["rev-parse", "--verify", &format!("{source}^{{tree}}")],
        deadline,
    )?;
    if String::from_utf8_lossy(&source_tree).trim() != tree {
        return Err(format!(
            "merge {sha} differs from source {source}; CI cannot cover changed code or workflow/config"
        ));
    }
    let proven = completed_checks(
        fetch_branch_ci(source, cwd, canonical, binary),
        source,
        SkipPolicy::RejectSkipped,
    )?;
    require_contexts(source, &proven, required, canonical, binary, cwd)?;
    for skipped in required_skips {
        let app = skipped
            .pointer("/app/id")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0);
        if app.is_none()
            || !proven.iter().any(|run| {
                run.get("name") == skipped.get("name")
                    && run.pointer("/app/id").and_then(Value::as_i64) == app
            })
        {
            return Err(format!(
                "skipped check {:?} has no successful source check with the same name/app identity",
                skipped.get("name")
            ));
        }
    }
    Ok(format!(
        "CI exact-tree receipt: merge={sha} source={source} tree={tree}; required checks passed: {authority}; every skipped required check covered by a successful source check with the same name/app identity"
    ))
}
