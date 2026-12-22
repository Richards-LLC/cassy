//! Branch and delivery CI: GitHub check-run lookups, classification and the
//! merge-admission reading of a delivery tip.

use super::*;

mod failed_steps;
pub(super) use failed_steps::bind_delivery;
pub use cas_landing::branch_ci::{delivery_tip_ci_conclusion, delivery_tip_ci_reading, rerun_workflow_run, standing_ci_reads};
pub(super) use cas_landing::branch_ci::{
    BRANCH_CI_HOST, BRANCH_CI_LOOKUP_TIMEOUT, BranchCiState, GhApiOutput, classify_branch_ci_response,
    fetch_branch_ci, gh_api_get, standing_ci_reads_within,
};
use cas_landing::branch_ci::{
    check_run_failed, check_run_unfinished, check_run_workflow_id, delivery_tip_ci_runs,
    is_test_check_run, select_latest_check_runs,
};

#[derive(Debug)]
pub(super) struct BranchCiLookup {
    pub(super) state: BranchCiState,
    pub(super) repo: Option<String>,
    pub(super) repository_lookup_attempted: bool,
    /// gh api timed out or failed before GitHub answered. Admission still
    /// reports `state`; an armed retry treats it as no answer yet.
    pub(super) gh_failed: bool,
    // A docs tip can be green while the code receipt names an earlier SHA.
    tip_green: bool,
}

const BRANCH_CI_ENDPOINT: &str = "repos/<unresolved-repository>/commits/{sha}/check-runs";
pub(super) const CI_ADVISORY_POLICY_NOTICE: &str = "Merge policy: merge proceeded because CI is advisory.\n\n";
pub(super) const CI_VALIDATED_POLICY_NOTICE: &str =
    "Merge policy: merge proceeded on successful validation.\n\n";

/// Decide admission from bounded evidence; never poll for pending CI.
// gate[G-108 merge-admission as-of]: Lane CI admission (code CI required, CI red, CI pending)
pub(super) fn admit_branch_ci(state: &BranchCiState) -> Result<(), String> {
    // Missing remote commits are not absent checks or a transport outage.
    // No override can turn an unpublished source into a CI-reviewed delivery.
    // gate[G-107 merge-admission integrity]: Push first (missing remote commit)
    if let BranchCiState::MissingCommit { sha, reason } = state {
        return Err(crate::gates::tag("G-107", format!(
            "PUSH FIRST: refusing worktree_merge for {sha}: {reason}. Push this commit first, confirm the origin repository and access, then retry after CI finishes. Missing-commit CI cannot be overridden. No merge was attempted."
        )));
    }
    if let BranchCiState::UnvalidatedCode { sha, reason } = state {
        return Err(crate::gates::tag("G-108", format!(
            "CODE CI REQUIRED: refusing worktree_merge for {sha}: {reason}. Require code CI or a local validation receipt for this code delivery. No merge was attempted."
        )));
    }
    if let BranchCiState::Red { sha, url, job } = state {
        return Err(crate::gates::tag("G-108", format!(
            "CI RED: refusing worktree_merge for {sha}. Failing job: {} ({}). Rerun CI if infrastructure failed, or repair the failure and wait for green CI. No merge was attempted.",
            job.as_deref().unwrap_or("unnamed"),
            url.as_deref().unwrap_or("run URL unavailable")
        )));
    }
    // cas-775e: an unfinished run can still fail, even on a docs-only tip.
    if let BranchCiState::Pending { sha, url, waiting_for_rerun }
        | BranchCiState::CodePending { sha, url, waiting_for_rerun } = state
    {
        let detail = if *waiting_for_rerun {
            "was cancelled and awaits a rerun"
        } else {
            "is still running"
        };
        return Err(crate::gates::tag("G-108", format!(
            "CI PENDING: refusing worktree_merge for {sha}: lane CI {detail} ({}). Retry when it finishes; pending CI cannot be overridden. No merge was attempted.",
            url.as_deref().unwrap_or("run URL unavailable")
        )));
    }
    Ok(())
}

pub(super) fn ci_refusal_reason(state: &BranchCiState) -> cas_store::DeliveryReason {
    use cas_store::DeliveryReason;
    match state {
        BranchCiState::Pending { .. } | BranchCiState::CodePending { .. } => DeliveryReason::CiPending,
        BranchCiState::Red { .. } => DeliveryReason::CiRed,
        BranchCiState::MissingCommit { .. } => DeliveryReason::held("G-107"),
        _ => DeliveryReason::held("G-108"),
    }
}

/// Reuse admission's exact commit/check classifier, never infer green from a
/// workflow completing, an empty response or an unavailable forge.
///
/// cas-ce88: every armed request asked GitHub about its commit on every 30 s
/// pass, 750 of the 1,560 core calls an hour at the Dec 4 peak. Whether CI is
/// still running is answered from the commit's shared check-runs answer, one
/// read per commit for every poll on the machine. Any other answer is read
/// again fresh before the retry acts on it.
pub fn retry_ci_status(lane: Option<&crate::fast_lane::FastLaneConfig>, delivery: Option<(&str, &crate::factory_ci_retry::DeliveryRun)>, sha: &str, target: &str, cwd: &Path, ci_sha: &str) -> crate::factory_ci_retry::CiStatus {
    use crate::factory_ci_retry::CiStatus;
    // An origin-only target has no local branch until the merge reconciles it.
    let fetched = crate::git_evidence::resolve_ref_commit_sha(cwd, &format!("refs/remotes/origin/{target}"));
    let read = || lane.and_then(|lane| fast_lane_ci(lane, sha, cwd))
        .unwrap_or_else(|| lookup_branch_ci(sha, fetched.as_deref().unwrap_or(target), cwd));
    // A green docs tip can leave its own delivery's code check outstanding.
    // Follow that result only when the request watched the exact source tip.
    let tracked = |lookup: &BranchCiLookup| [ci_sha, sha].contains(&lookup.state.sha())
        || (ci_sha == sha && lookup.tip_green);
    let shared = standing_ci_reads(&read);
    let waiting = shared.gh_failed
        || (matches!(shared.state,
            BranchCiState::Pending { waiting_for_rerun: false, .. } | BranchCiState::CodePending { waiting_for_rerun: false, .. })
            && tracked(&shared));
    let lookup = if waiting { shared } else { read() };
    // GH #1899: a timed-out or failed gh api call is no CI answer. Stay armed
    // for the next watch pass; the two-hour cap still bounds the wait.
    if lookup.gh_failed {
        tracing::warn!(%sha, state = ?lookup.state, "CI merge retry lookup failed; still waiting");
        return CiStatus::Pending;
    }
    if !tracked(&lookup) {
        return CiStatus::Stopped(format!("CI evidence moved to {}; request a fresh exact-SHA merge", lookup.state.sha()));
    }
    match lookup.state {
        BranchCiState::Green { .. } if ci_sha == sha && lookup.tip_green => CiStatus::Green { sha: sha.to_string() },
        BranchCiState::Green { sha, .. } => CiStatus::Green { sha },
        BranchCiState::Red { sha, url, .. } => {
            delivery.filter(|(_, run)| sha == ci_sha && lookup.repo.as_ref() == Some(&run.repo))
                .and_then(|(branch, run)| failed_steps::classify(cwd, run, branch, &sha, url.as_deref()?))
                .unwrap_or(CiStatus::Red { sha, detail: None })
        }
        BranchCiState::Pending { waiting_for_rerun: true, ref sha, .. }
        | BranchCiState::CodePending { waiting_for_rerun: true, ref sha, .. } => {
            let binary = crate::github_repo::gh_binary();
            let Some(repo) = lookup.repo else {
                return CiStatus::Stopped(crate::factory_ci_retry::CI_CANCELLED_STOP.into());
            };
            let output = fetch_branch_ci(sha, cwd, &repo, &binary);
            let (runs, checks) = cancelled_workflow_runs(&output, |run_id| {
                workflow_run_cancelled(run_id, cwd, &repo, &binary)
            });
            if runs.is_empty() {
                CiStatus::Stopped(crate::factory_ci_retry::CI_CANCELLED_STOP.into())
            } else {
                CiStatus::Cancelled { sha: sha.clone(), repo, runs, checks }
            }
        }
        BranchCiState::Pending { .. } | BranchCiState::CodePending { .. } => CiStatus::Pending,
        BranchCiState::NoChecks { reason, .. }
        | BranchCiState::Unknown { reason, .. }
        | BranchCiState::UnvalidatedCode { reason, .. }
        | BranchCiState::CodeValidationUnconfirmed { reason, .. }
        | BranchCiState::MissingCommit { reason, .. } => CiStatus::Stopped(reason),
        BranchCiState::GhFailure { .. } => CiStatus::Pending,
    }
}

pub(super) fn ci_git(
    cwd: &Path,
    args: &[&str],
    deadline: crate::bounded_process::Deadline,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command.current_dir(cwd).args(args);
    let subcommand = args.first().copied().unwrap_or("<unknown>");
    let output =
        crate::bounded_process::run_command(&mut command, deadline, BRANCH_CI_LOOKUP_TIMEOUT)
            .map_err(|error| {
                let cause = match error {
                    crate::bounded_process::BoundedCommandError::TimedOut => "timed out",
                    crate::bounded_process::BoundedCommandError::Io => "could not start or complete",
                };
                format!("git {subcommand} {cause} while inspecting delivery Git range")
            })?;
    if !output.status.success() {
        return Err(format!(
            "git {subcommand} failed while inspecting delivery Git range ({})",
            output.status
        ));
    }
    Ok(output.stdout)
}

/// Walk the complete delivery history, including merged side branches and
/// reverted edits. Topological order chooses a descendant before its parents.
pub(super) fn delivery_ci_commit(
    branch: &str,
    target: &str,
    cwd: &Path,
) -> Result<(String, Option<String>), String> {
    // One budget for the whole walk, so a long docs tail cannot multiply it.
    let deadline = crate::bounded_process::Deadline::after(crate::git_evidence::CI_CLASS_TIMEOUT);
    let tip = ci_git(
        cwd,
        &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
        deadline,
    )?;
    let tip = String::from_utf8_lossy(&tip).trim().to_string();
    let delivery_base_bytes = ci_git(cwd, &["merge-base", target, &tip], deadline)?;
    let delivery_base = String::from_utf8_lossy(&delivery_base_bytes);
    let range = format!("{}..{tip}", delivery_base.trim());
    let commits = ci_git(cwd, &["rev-list", "--topo-order", "--parents", &range], deadline)?;
    for line in String::from_utf8_lossy(&commits).lines() {
        let mut fields = line.split_whitespace();
        let Some(commit) = fields.next() else { continue };
        let Some(parent) = fields.next() else {
            return Ok((tip, Some(commit.to_string())));
        };
        let base = if fields.next().is_some() {
            // A target-sync merge's first-parent diff includes code already
            // on the target. Compare with its common target ancestor instead,
            // keeping actual merge resolutions (including discarded target
            // edits) in the delivery's code-validation requirement.
            let target_ancestor_bytes = ci_git(cwd, &["merge-base", target, commit], deadline)?;
            String::from_utf8_lossy(&target_ancestor_bytes).trim().to_string()
        } else {
            parent.to_string()
        };
        if !crate::git_evidence::docs_only_diff(cwd, &base, commit, deadline)? {
            return Ok((tip, Some(commit.to_string())));
        }
    }
    Ok((tip, None))
}

fn is_code_check_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !name.contains("docs") && !name.contains("documentation") && !name.contains("markdown")
}

/// Only executed/pending code checks at the push tip cover the delivery range.
/// A skipped validation job beside Docs Lint provides no code evidence.
fn has_code_check_runs(output: &GhApiOutput) -> bool {
    if !output.success {
        return false;
    }
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return false;
    };
    parsed
        .get("check_runs")
        .or_else(|| parsed.get("workflow_runs"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|runs| {
            runs.iter().any(|run| {
                run.get("name")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|name| {
                        is_test_check_run(run, name)
                            && is_code_check_name(name)
                            && !matches!(
                                run.get("conclusion").and_then(serde_json::Value::as_str),
                                Some("skipped" | "neutral")
                            )
                    })
            })
        })
}

/// A failed/skipped routing job can prevent every validation job from
/// running. It proves no code failure: retain the run link and require code
/// evidence or a supervisor's explicit review of a local validation receipt.
/// This classification applies only to deliveries with code in their history.
pub(super) fn classify_code_ci_response(branch: &str, sha: &str, output: GhApiOutput) -> BranchCiState {
    let unexecuted = || {
        if !output.success { return None; }
        let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        let (runs, superseded) = select_latest_check_runs(parsed.get("check_runs")?.as_array()?);
        if superseded { return None; }
        let is_classifier = |run: &serde_json::Value| {
            run.get("name").and_then(serde_json::Value::as_str) == Some("Classify CI diff")
        };
        let classifier = runs.iter().copied().find(|run| is_classifier(run))?;
        if check_run_unfinished(classifier) || !matches!(
            classifier.get("conclusion").and_then(serde_json::Value::as_str),
            Some("failure" | "skipped")
        ) { return None; }
        let code_check = |run: &serde_json::Value| {
            run.get("name").and_then(serde_json::Value::as_str).is_some_and(|name| {
                (is_test_check_run(run, name) && is_code_check_name(name)) || name == "Full lane"
            })
        };
        // An executed code check (successful or failed), or any other failed
        // job, keeps its existing verdict. Do not disguise genuine failures.
        if runs.iter().any(|run| {
            (!is_classifier(run) && check_run_failed(run))
                || (code_check(run) && !check_run_unfinished(run) && !matches!(
                    run.get("conclusion").and_then(serde_json::Value::as_str),
                    Some("skipped" | "neutral")
                ))
        }) { return None; }
        let url = classifier.get("html_url").and_then(serde_json::Value::as_str);
        if runs.iter().any(|run| code_check(run) && check_run_unfinished(run)) {
            return Some(BranchCiState::CodePending { sha: sha.to_string(), url: url.map(str::to_string), waiting_for_rerun: false });
        }
        if runs.iter().any(|run| check_run_unfinished(run)) { return None; }
        Some(BranchCiState::UnvalidatedCode {
            sha: sha.to_string(),
            reason: format!(
                "lane code never ran code CI (classifier failed/skipped); run: {}",
                url.unwrap_or("unavailable")
            ),
        })
    };
    unexecuted().unwrap_or_else(|| classify_branch_ci_response(branch, sha, output))
}

pub(super) fn require_code_validation(state: BranchCiState) -> BranchCiState {
    let (sha, reason) = match state {
        BranchCiState::Green {
            ref test_checks, ..
        } if test_checks.iter().any(|name| is_code_check_name(name)) => return state,
        BranchCiState::Red { .. }
        | BranchCiState::CodePending { .. }
        | BranchCiState::UnvalidatedCode { .. }
        | BranchCiState::MissingCommit { .. }
        | BranchCiState::CodeValidationUnconfirmed { .. } => return state,
        BranchCiState::Green { sha, .. } => {
            return BranchCiState::UnvalidatedCode {
                sha,
                reason: "only documentation checks succeeded".to_string(),
            };
        }
        BranchCiState::Pending { sha, url, waiting_for_rerun } => return BranchCiState::CodePending { sha, url, waiting_for_rerun },
        BranchCiState::NoChecks {
            sha,
            reason,
            stderr,
        } => (
            sha,
            format!(
                "{reason}{}",
                stderr
                    .map(|stderr| format!("; gh stderr: {stderr}"))
                    .unwrap_or_default(),
            ),
        ),
        // An empty check list is evidence of no checks. A failed read is not.
        BranchCiState::Unknown { sha, reason } => return BranchCiState::UnvalidatedCode { sha, reason },
        BranchCiState::GhFailure { sha, status, stderr } => return BranchCiState::UnvalidatedCode {
            sha, reason: format!("CI lookup failed ({status}): {stderr}"),
        },
    };
    BranchCiState::CodeValidationUnconfirmed { sha, reason }
}

/// cas-207e: whether a parked delivery's lane CI is still running, so the
/// supervisor-stall relay does not call it a ready merge (cas-6c13).
pub fn delivery_ci_pending(root: Option<&Path>, branch: &str, target: &str, cwd: &Path) -> bool {
    matches!(
        lookup_branch_ci(branch, target, cwd).state,
        BranchCiState::Pending { .. } | BranchCiState::CodePending { .. }
    )
}

/// GH #2320: the exact tip's lane CI verdict, and whether a lane job that
/// runs this delivery's Rust tests passed there (a slim lane's impact test
/// shard, its older own-tests job, or a full-suite shard). A lint, typecheck,
/// docs check or the impact build never counts.
pub(crate) fn delivery_tip_rust_tests(sha: &str, cwd: &Path) -> (&'static str, bool) {
    match delivery_tip_ci_runs(sha, cwd) {
        Ok((conclusion, runs)) => (conclusion, conclusion == "success" && runs.iter().any(|run|
            run.get("conclusion").and_then(serde_json::Value::as_str) == Some("success")
                && run.get("name").and_then(serde_json::Value::as_str).is_some_and(|name|
                    ["Scoped Validation — impact tests", "Scoped Validation — impact own tests", "Fast Validation — suite shard"]
                        .iter().any(|job| name.contains(job))))),
        Err(_) => ("unknown", false),
    }
}

/// Prefer tip CI that contains code checks: a multi-commit push runs CI there.
/// Otherwise query the latest code commit in merge-base..tip, falling back to
/// the newest run that includes it when it has none of its own, or Docs Lint
/// at the tip for a pure docs delivery. All lookups are bounded and never poll.
pub(super) fn lookup_branch_ci(branch: &str, target: &str, cwd: &Path) -> BranchCiLookup {
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Command,
        "gh branch CI lookup",
    );
    let (tip, code_sha) = match delivery_ci_commit(branch, target, cwd) {
        Ok(selected) => selected,
        Err(reason) => {
            return BranchCiLookup {
                state: BranchCiState::UnvalidatedCode {
                    sha: "unresolved".to_string(),
                    reason,
                },
                repo: None,
                repository_lookup_attempted: false,
                gh_failed: false,
                tip_green: false,
            };
        }
    };
    let binary = crate::github_repo::gh_binary();
    // Resolve once per merge lookup, shared by tip and latest-code requests.
    let repo = match crate::github_repo::resolve_origin(cwd, &binary, BRANCH_CI_LOOKUP_TIMEOUT) {
        Ok(repo) => repo.canonical,
        Err(reason) => {
            let unavailable = !matches!(crate::github_repo::origin_slug(cwd, BRANCH_CI_LOOKUP_TIMEOUT), Ok(None));
            return BranchCiLookup {
                state: match code_sha {
                    Some(sha) if unavailable => BranchCiState::UnvalidatedCode { sha, reason },
                    Some(sha) => BranchCiState::CodeValidationUnconfirmed { sha, reason },
                    None => BranchCiState::Unknown { sha: tip, reason },
                },
                repo: None,
                repository_lookup_attempted: true,
                gh_failed: unavailable,
                tip_green: false,
            };
        }
    };
    let tip_output = fetch_branch_ci(&tip, cwd, &repo, &binary);
    let mut gh_failed = false;
    let tip_has_code_checks = has_code_check_runs(&tip_output);
    let tip_state = if code_sha.is_some() {
        classify_code_ci_response(branch, &tip, tip_output)
    } else {
        classify_branch_ci_response(branch, &tip, tip_output)
    };
    let tip_green = matches!(tip_state, BranchCiState::Green { .. });
    let state = match code_sha {
        // An older green code receipt cannot clear a refusal on the push tip.
        _ if matches!(&tip_state, BranchCiState::MissingCommit { .. } | BranchCiState::Red { .. }
            | BranchCiState::UnvalidatedCode { .. }) => tip_state,
        None => tip_state,
        Some(code_sha) => {
            let state = if code_sha == tip || tip_has_code_checks {
                tip_state
            } else {
                let output = fetch_branch_ci(&code_sha, cwd, &repo, &binary);
                let settled = tip_green
                    .then(|| {
                        superseded_code_ci(branch, &code_sha, &output, |run_id| {
                            workflow_run_cancelled(run_id, cwd, &repo, &binary)
                        })
                    })
                    .flatten();
                let own = settled
                    .unwrap_or_else(|| classify_code_ci_response(branch, &code_sha, output));
                // A pending tip replaces a cancelled run (cas-f9bf), and an
                // earlier green run cannot clear a pending or unreadable tip.
                if matches!(own, BranchCiState::Red { .. }) {
                    own
                } else if matches!(tip_state, BranchCiState::Pending { .. } | BranchCiState::CodePending { .. }) {
                    tip_state
                } else if matches!(own, BranchCiState::NoChecks { .. }) {
                    covering_code_ci(branch, &code_sha, &tip, tip_state, cwd, &repo, &binary)
                        .unwrap_or(own)
                } else if matches!(tip_state, BranchCiState::GhFailure { .. } | BranchCiState::Unknown { .. }) {
                    tip_state
                } else {
                    own
                }
            };
            gh_failed = matches!(state, BranchCiState::GhFailure { .. });
            require_code_validation(state)
        }
    };
    BranchCiLookup {
        gh_failed: gh_failed || matches!(state, BranchCiState::GhFailure { .. }),
        tip_green,
        state,
        repo: Some(repo),
        repository_lookup_attempted: true,
    }
}

/// Bound on the descendant commits searched for a run covering the code commit.
const COVERING_CI_MAX_DESCENDANTS: usize = 8;

/// cas-e0509: CI runs on pushed tips only, so a code commit pushed together
/// with later commits has no runs of its own. The newest run that includes it
/// decides: the tip's, else the newest earlier-pushed descendant's. `None`
/// when no run covers the code, which stays advisory.
fn covering_code_ci(
    branch: &str,
    code_sha: &str,
    tip: &str,
    tip_state: BranchCiState,
    cwd: &Path,
    repo: &str,
    binary: &Path,
) -> Option<BranchCiState> {
    let covers = |state: &BranchCiState| {
        !matches!(
            state,
            BranchCiState::NoChecks { .. }
                | BranchCiState::GhFailure { .. }
                | BranchCiState::Unknown { .. }
                | BranchCiState::MissingCommit { .. }
        )
    };
    if covers(&tip_state) {
        return Some(tip_state);
    }
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
    let range = format!("{code_sha}..{tip}");
    let descendants = match ci_git(cwd, &["rev-list", "--topo-order", "--ancestry-path", &range], deadline) {
        Ok(commits) => commits,
        Err(reason) => return Some(BranchCiState::UnvalidatedCode { sha: tip.to_string(), reason }),
    };
    let mut failed = matches!(tip_state, BranchCiState::GhFailure { .. } | BranchCiState::Unknown { .. })
        .then_some(tip_state);
    for commit in String::from_utf8_lossy(&descendants)
        .lines()
        .filter(|commit| *commit != tip)
        .take(COVERING_CI_MAX_DESCENDANTS)
    {
        let output = fetch_branch_ci(commit, cwd, repo, binary);
        let state = classify_code_ci_response(branch, commit, output);
        // Keep looking for a pending or red run, but never let an older
        // success or an empty list erase a newer failed read.
        if matches!(state, BranchCiState::GhFailure { .. } | BranchCiState::Unknown { .. }) {
            failed.get_or_insert(state);
        } else if covers(&state) {
            return if matches!(state, BranchCiState::Green { .. }) { failed.or(Some(state)) } else { Some(state) };
        }
    }
    failed
}

/// A green docs tip cannot replace cancelled code checks. Reuse code evidence
/// from settled checks or wait for a replacement when no code check passed.
fn superseded_code_ci(
    branch: &str,
    sha: &str,
    output: &GhApiOutput,
    run_cancelled: impl Fn(&str) -> bool,
) -> Option<BranchCiState> {
    if !output.success {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut superseded = false;
    let mut kept = Vec::new();
    for run in parsed.get("check_runs")?.as_array()? {
        if run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled") {
            superseded = true;
        } else if check_run_unfinished(run) {
            // GitHub can keep listing a job of a cancelled run as in progress.
            if !check_run_workflow_id(run).is_some_and(&run_cancelled) {
                return None;
            }
            superseded = true;
        } else {
            kept.push(run.clone());
        }
    }
    if !superseded {
        return None;
    }
    let remaining = GhApiOutput {
        success: true,
        status: output.status.clone(),
        stdout: serde_json::json!({ "check_runs": kept }).to_string().into_bytes(),
        stderr: Vec::new(),
    };
    let executed_code_check = has_code_check_runs(&remaining);
    Some(match classify_branch_ci_response(branch, sha, remaining) {
        state @ BranchCiState::Red { .. } => state,
        state @ BranchCiState::Green { .. } if executed_code_check => state,
        _ => BranchCiState::CodePending {
            sha: sha.to_string(),
            url: None,
            waiting_for_rerun: true,
        },
    })
}

/// Workflow runs, and the ids of their cancelled check runs, for the checks
/// whose every run at this commit was cancelled.
fn cancelled_workflow_runs(output: &GhApiOutput, run_cancelled: impl Fn(&str) -> bool) -> (Vec<String>, Vec<u64>) {
    let parsed: Option<serde_json::Value> =
        output.success.then(|| serde_json::from_slice(&output.stdout).ok()).flatten();
    let Some(runs) = parsed.as_ref().and_then(|value| value.get("check_runs")).and_then(serde_json::Value::as_array) else {
        return Default::default();
    };
    let (latest, _) = select_latest_check_runs(runs);
    let (mut ids, mut checks): (Vec<String>, Vec<u64>) = Default::default();
    for run in runs {
        let replaced = latest.iter().any(|kept| !std::ptr::eq(*kept, run)
            && kept.get("name") == run.get("name") && run.get("name").is_some());
        if !replaced
            && let Some(id) = check_run_workflow_id(run)
            && let Some(check) = run.get("id").and_then(serde_json::Value::as_u64)
            && (run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled")
                || check_run_unfinished(run) && run_cancelled(id))
        {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
            checks.push(check);
        }
    }
    (ids, checks)
}

fn workflow_run_cancelled(run_id: &str, cwd: &Path, repo: &str, binary: &Path) -> bool {
    let output = gh_api_get(&format!("repos/{repo}/actions/runs/{run_id}"), cwd, binary);
    output.success
        && serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .is_ok_and(|run| run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled"))
}

/// cas-5ea7: an eligible fast-lane tip is judged on the lane's merge checks
/// only; `None` when GitHub cannot be read, so the normal lookup reports it.
pub(super) fn fast_lane_ci(lane: &crate::fast_lane::FastLaneConfig, sha: &str, cwd: &Path) -> Option<BranchCiLookup> {
    let binary = crate::github_repo::gh_binary();
    let repo = crate::github_repo::resolve_origin(cwd, &binary, BRANCH_CI_LOOKUP_TIMEOUT).ok()?.canonical;
    let output = fetch_branch_ci(sha, cwd, &repo, &binary);
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).ok().filter(|_| output.success)?;
    let sha = sha.to_string();
    let state = match crate::fast_lane::merge_gate(lane, &crate::fast_lane::check_runs(&response)) {
        crate::fast_lane::Gate::Green(test_checks) => BranchCiState::Green { sha, url: None, test_checks },
        crate::fast_lane::Gate::Pending(_) => BranchCiState::CodePending { sha, url: None, waiting_for_rerun: false },
        crate::fast_lane::Gate::Red { name, url } => BranchCiState::Red {
            sha,
            url,
            job: Some(name),
        },
    };
    Some(BranchCiLookup { tip_green: matches!(state, BranchCiState::Green { .. }), state, repo: Some(repo), repository_lookup_attempted: true, gh_failed: false })
}

/// Isolate response classification from process execution so its output
/// shapes can be tested with a mocked lookup rather than requiring GitHub.
#[cfg(test)]
pub(super) fn lookup_branch_ci_with<F>(branch: &str, sha: &str, fetch: F) -> BranchCiState
where
    F: FnOnce(&str, &str) -> GhApiOutput,
{
    classify_branch_ci_response(branch, sha, fetch(branch, sha))
}

/// cas-e845 / cas-ae6a: whether a `ci_completed` wake must keep waiting on a
/// commit's check-runs. It shares merge admission's per-check rules (latest
/// completed non-cancelled run per name; the same unfinished and red predicates), so a
/// wake never fires while one of those checks is still running. A failed
/// check settles at once, as admission answers CI RED. A check whose runs were
/// all cancelled has no rerun at this SHA: admission waits for one before it
/// merges, but a completion wake settles and reports the cancellation.
pub fn check_runs_still_running(runs: &[serde_json::Value]) -> bool {
    let (latest, _all_cancelled) = select_latest_check_runs(runs);
    !latest.iter().any(|run| check_run_failed(run))
        && latest.into_iter().any(check_run_unfinished)
}

pub fn check_suite_passed(runs: &[serde_json::Value]) -> bool {
    let (latest, superseded) = select_latest_check_runs(runs);
    !superseded
        && !latest.is_empty()
        && latest.iter().all(|run| {
            matches!(run.get("conclusion").and_then(serde_json::Value::as_str), Some("success" | "neutral" | "skipped"))
        })
}

pub(super) fn describe_branch_ci_state(branch: &str, state: &BranchCiState) -> String {
    let (sha, detail, admission_path, receipt_id) = match state {
        BranchCiState::Green {
            sha,
            url,
            test_checks,
        } => (
            sha,
            format!(
                "CI state: green — test checks for {sha} passed: {}{}.",
                test_checks.join(", "),
                url.as_deref()
                    .map(|url| format!(" ({url})"))
                    .unwrap_or_default()
            ),
            "CI check-run (green)",
            url.as_deref().unwrap_or("unavailable"),
        ),
        BranchCiState::Red { sha, url, .. } => (
            sha,
            format!(
                "⚠️ CI RED — checks for {sha} failed{}.",
                url.as_deref()
                    .map(|url| format!(": {url}"))
                    .unwrap_or_default()
            ),
            "CI check-run (red; merge gated)",
            url.as_deref().unwrap_or("unavailable"),
        ),
        BranchCiState::Pending { sha, url, waiting_for_rerun } => (
            sha,
            format!(
                "CI state: pending — checks for {sha} {}{}.",
                if *waiting_for_rerun { "were cancelled and await a rerun" } else { "are still running" },
                url.as_deref()
                    .map(|url| format!(": {url}"))
                    .unwrap_or_default()
            ),
            "CI check-run (pending; merge refused)",
            url.as_deref().unwrap_or("unavailable"),
        ),
        BranchCiState::CodePending { sha, url, waiting_for_rerun } => (
            sha,
            format!(
                "CI state: pending — code checks for {sha} {}{}.",
                if *waiting_for_rerun { "were cancelled and await a rerun" } else { "are still running" },
                url.as_deref()
                    .map(|url| format!(": {url}"))
                    .unwrap_or_default()
            ),
            "CI check-run (pending code; merge refused)",
            url.as_deref().unwrap_or("unavailable"),
        ),
        BranchCiState::NoChecks {
            sha,
            reason,
            stderr,
        } => (
            sha,
            format!(
                "no CI checks found for {sha} ({reason}){}",
                stderr
                    .as_deref()
                    .map(|stderr| format!(" gh stderr: {stderr}"))
                    .unwrap_or_default()
            ),
            "no CI receipt (advisory)",
            "none",
        ),
        BranchCiState::GhFailure {
            sha,
            status,
            stderr,
        } => (
            sha,
            format!("CI gh auth/transport failure ({status}); gh stderr: {stderr}"),
            "CI receipt unavailable (advisory)",
            "unavailable",
        ),
        BranchCiState::Unknown { sha, reason } => (
            sha,
            format!("CI state unknown: {reason}."),
            "CI receipt unknown (advisory)",
            "unavailable",
        ),
        BranchCiState::UnvalidatedCode { sha, reason } => (
            sha,
            format!("CI state: unconfirmed code validation for {sha}: {reason}."),
            "unconfirmed code CI (merge requires validation)",
            "unavailable",
        ),
        BranchCiState::CodeValidationUnconfirmed { sha, reason } => (
            sha,
            format!("code validation not confirmed for {sha}: {reason}."),
            "code CI receipt unconfirmed (advisory)",
            "unavailable",
        ),
        BranchCiState::MissingCommit { sha, reason } => (
            sha,
            reason.clone(),
            "commit not found (merge refused; push first)",
            "unavailable",
        ),
    };
    format!(
        "gh endpoint queried: GET {}\nCI SHA: {sha}\n{detail}\n\
         Branch: {branch}\nAdmission path: {admission_path}\nReceipt id: {receipt_id}\n\
         Merge policy: missing commits must be pushed first; pending CI must finish; rerun or repair red CI; unvalidated code requires validation. An empty check list remains advisory.\n\n",
        BRANCH_CI_ENDPOINT.replace("{sha}", sha)
    )
}

pub(super) fn describe_branch_ci_lookup(branch: &str, lookup: &BranchCiLookup) -> String {
    let receipt = describe_branch_ci_state(branch, &lookup.state);
    match lookup.repo.as_deref() {
        Some(repo) => receipt.replace("repos/<unresolved-repository>/", &format!("repos/{repo}/")),
        None if !lookup.repository_lookup_attempted => receipt.replace(
            "gh endpoint queried: GET",
            "gh endpoint not queried: delivery Git inspection failed; intended GET",
        ),
        None => match rate_limited_lookup(&lookup.state) {
            Some(reason) => receipt.replace(
                "gh endpoint queried: GET",
                &format!("gh endpoint deferred: {reason}; intended GET"),
            ),
            None => receipt.replace(
                "gh endpoint queried: GET",
                "gh endpoint unavailable: repository unresolved; intended GET",
            ),
        },
    }
}

/// The rate-limit refusal that stopped the repository lookup, if one did.
pub(super) fn rate_limited_lookup(state: &BranchCiState) -> Option<&str> {
    match state {
        BranchCiState::Unknown { reason, .. } | BranchCiState::CodeValidationUnconfirmed { reason, .. }
        | BranchCiState::UnvalidatedCode { reason, .. }
            if crate::gh_budget::names_rate_limit(reason) =>
        {
            Some(reason)
        }
        _ => None,
    }
}
