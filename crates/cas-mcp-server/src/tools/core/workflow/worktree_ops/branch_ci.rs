//! Branch and delivery CI: GitHub check-run lookups, classification and the
//! merge-admission reading of a delivery tip.

use super::*;

mod failed_steps;
pub(super) use failed_steps::bind_delivery;

/// A bounded response from the `gh api` invocation used by the merge receipt.
/// Keeping status, stdout, and stderr together lets classification distinguish
/// an empty/no-PR response from an authentication or transport failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct GhApiOutput {
    pub(super) success: bool,
    pub(super) status: String,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// CI evidence at the tip when it validates code, otherwise at the latest code commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BranchCiState {
    Green {
        sha: String,
        url: Option<String>,
        test_checks: Vec<String>,
    },
    Red {
        sha: String,
        url: Option<String>,
        /// Name of the failing check run, when GitHub reported one.
        job: Option<String>,
    },
    Pending {
        sha: String,
        url: Option<String>,
        waiting_for_rerun: bool,
    },
    /// cas-6c13: a code delivery whose lane CI has not finished. Refused.
    CodePending {
        sha: String,
        url: Option<String>,
        waiting_for_rerun: bool,
    },
    NoChecks {
        sha: String,
        reason: String,
        stderr: Option<String>,
    },
    GhFailure {
        sha: String,
        status: String,
        stderr: String,
    },
    Unknown {
        sha: String,
        reason: String,
    },
    UnvalidatedCode {
        sha: String,
        reason: String,
    },
    CodeValidationUnconfirmed {
        sha: String,
        reason: String,
    },
    MissingCommit {
        sha: String,
        reason: String,
    },
}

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
pub(super) const BRANCH_CI_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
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

impl BranchCiState {
    /// The commit this state describes.
    pub(super) fn sha(&self) -> &str {
        match self {
            Self::Green { sha, .. }
            | Self::Red { sha, .. }
            | Self::Pending { sha, .. }
            | Self::CodePending { sha, .. }
            | Self::NoChecks { sha, .. }
            | Self::GhFailure { sha, .. }
            | Self::Unknown { sha, .. }
            | Self::UnvalidatedCode { sha, .. }
            | Self::CodeValidationUnconfirmed { sha, .. }
            | Self::MissingCommit { sha, .. } => sha,
        }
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

/// Match the docs-only policy in scripts/classify-ci-diff.sh. Embedded source
/// Markdown still affects compilation; unknown paths require code validation.
pub(super) fn ci_docs_path(path: &str) -> bool {
    !path.starts_with("cas-cli/src/") && (path.starts_with("docs/") || path.ends_with(".md"))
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
    let deadline = crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT);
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
        let paths = if fields.nth(1).is_some() {
            // A target-sync merge's first-parent diff includes code already
            // on the target. Compare with its common target ancestor instead,
            // keeping actual merge resolutions (including discarded target
            // edits) in the delivery's code-validation requirement.
            let target_ancestor_bytes = ci_git(cwd, &["merge-base", target, commit], deadline)?;
            let target_ancestor = String::from_utf8_lossy(&target_ancestor_bytes);
            ci_git(cwd, &["diff", "--name-only", "--no-renames", "-z", target_ancestor.trim(), commit], deadline)?
        } else {
            ci_git(
                cwd,
                &["show", "--format=", "--name-only", "--no-renames", "-z", commit],
                deadline,
            )?
        };
        if paths
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .any(|path| !ci_docs_path(&String::from_utf8_lossy(path)))
        {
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

/// A merge idle relay concerns this exact delivery tip. Missing checks,
/// lookup errors and any unfinished check all defer it, even if another
/// check is already red. Do not borrow an older code commit's green result.
pub fn delivery_tip_ci_conclusion(sha: &str, cwd: &Path) -> &'static str {
    delivery_tip_ci_reading(sha, cwd).0
}

/// cas-2421 (GH #2051): the conclusion plus, for "unknown", the check-runs
/// query it read and why that answer was not settled.
pub fn delivery_tip_ci_reading(sha: &str, cwd: &Path) -> (&'static str, String) {
    match delivery_tip_ci_answer(sha, cwd) {
        Ok(conclusion) => (conclusion, String::new()),
        Err(reason) => ("unknown", reason),
    }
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

fn delivery_tip_ci_answer(sha: &str, cwd: &Path) -> Result<&'static str, String> {
    delivery_tip_ci_runs(sha, cwd).map(|(conclusion, _)| conclusion)
}

fn delivery_tip_ci_runs(sha: &str, cwd: &Path) -> Result<(&'static str, Vec<serde_json::Value>), String> {
    let binary = crate::github_repo::gh_binary();
    let repo = crate::github_repo::resolve_origin(cwd, &binary, BRANCH_CI_LOOKUP_TIMEOUT)?;
    let query = format!("repos/{}/commits/{sha}/check-runs", repo.canonical);
    let output = fetch_branch_ci(sha, cwd, &repo.canonical, &binary);
    let observed = |reason: String| format!("{query}: {reason}");
    if !output.success {
        return Err(observed(format!("lookup failed ({}): {}", output.status, first_stderr_line(&output.stderr))));
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| observed(format!("invalid JSON: {error}")))?;
    let runs = parsed.get("check_runs").and_then(serde_json::Value::as_array)
        .ok_or_else(|| observed("response omitted check_runs".into()))?.clone();
    if runs.is_empty() { return Err(observed("no check runs for this commit".into())); }
    if runs.iter().any(|run| matches!(run.get("status").and_then(serde_json::Value::as_str),
        Some("queued" | "in_progress" | "requested" | "waiting" | "pending"))) {
        return Ok(("pending", runs));
    }
    if runs.iter().any(|run| {
        run.get("status").and_then(serde_json::Value::as_str) != Some("completed")
            || run.get("conclusion").and_then(serde_json::Value::as_str).is_none()
    }) { return Err(observed("a check run has no completed conclusion".into())); }
    match classify_branch_ci_response("", sha, output) {
        BranchCiState::Green { .. } => Ok(("success", runs)),
        BranchCiState::Red { .. } => Ok(("failure", runs)),
        BranchCiState::NoChecks { reason, .. }
        | BranchCiState::Unknown { reason, .. }
        | BranchCiState::MissingCommit { reason, .. }
        | BranchCiState::UnvalidatedCode { reason, .. }
        | BranchCiState::CodeValidationUnconfirmed { reason, .. } => Err(observed(reason)),
        BranchCiState::GhFailure { status, stderr, .. } => Err(observed(format!("lookup failed ({status}): {stderr}"))),
        // Every run completed: only cancelled runs or a classifier with no
        // test jobs remain, which has stayed unknown rather than pending.
        BranchCiState::Pending { .. } | BranchCiState::CodePending { .. } =>
            Err(observed("completed runs hold no test verdict (cancelled or classifier only)".into())),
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

/// The workflow run in a check-run's Actions URL, which is `.../actions/runs/<id>/job/<job>`.
fn check_run_workflow_id(run: &serde_json::Value) -> Option<&str> {
    let tail = run
        .get("html_url")
        .and_then(serde_json::Value::as_str)?
        .split_once("/actions/runs/")?
        .1;
    let id = tail.split('/').next()?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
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

/// Replace a cancelled workflow in full, or just the failed jobs after runner trouble.
pub fn rerun_workflow_run(cwd: &Path, repo: &str, run_id: &str, failed_only: bool) -> bool {
    let action = if failed_only { "rerun-failed-jobs" } else { "rerun" };
    let mut command = Command::new(crate::github_repo::gh_binary());
    command
        .current_dir(cwd)
        .env("GH_HOST", "github.com")
        .args(["api", "--method", "POST", &format!("repos/{repo}/actions/runs/{run_id}/{action}")]);
    crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT),
        BRANCH_CI_LOOKUP_TIMEOUT,
    )
    .is_ok_and(|output| output.status.success())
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

thread_local! {
    static STANDING_CI_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// cas-0bc1: run `read` as a standing poll, one whose answer only informs a
/// reminder, an alert or a hint, so its commit check reads may come from the
/// machine-wide shared answer (three minutes while a check is unfinished, ten
/// once all finished). Every other read of a commit's checks is fresh: merge
/// admission, release close, epic CI and the post-merge proof decide on the
/// exact commit and never see an older answer. A pending-CI merge retry asks
/// the shared answer only whether CI is still running ([`retry_ci_status`]).
/// The scope is the current thread; a read on a thread it did not start stays
/// fresh.
pub fn standing_ci_reads<T>(read: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            STANDING_CI_READS.with(|standing| standing.set(self.0));
        }
    }
    let _restore = Restore(STANDING_CI_READS.with(|standing| standing.replace(true)));
    // A standing poll is background for the GitHub budget too (cas-bd8f).
    let _background = crate::gh_budget::background();
    read()
}

const BRANCH_CI_HOST: &str = "github.com";

/// API endpoints bind the canonical repository explicitly; gh api has no -R.
/// Fresh unless the caller is inside [`standing_ci_reads`].
#[track_caller]
pub(super) fn fetch_branch_ci(sha: &str, cwd: &Path, repo: &str, binary: &Path) -> GhApiOutput {
    let mut output = fetch_branch_check_runs(sha, cwd, repo, binary);
    let standing = STANDING_CI_READS.with(std::cell::Cell::get);
    let read = |endpoint: String| {
        let fetch = || {
            let response = gh_api_get(&endpoint, cwd, binary);
            response.success.then_some(response.stdout).ok_or(())
        };
        if standing {
            let key = crate::gh_budget::ci_cache_key_for_host(&endpoint, BRANCH_CI_HOST);
            crate::gh_budget::shared_read(&key, crate::gh_budget::UNFINISHED_CHECK_RUNS_TTL, fetch).ok()
        } else {
            fetch().ok()
        }
    };
    if output.success
        && let Some(checks) = without_slot_probe_runs(&output.stdout, standing, || {
            read(format!("repos/{repo}/actions/workflows/{SLOT_PROBE_WORKFLOW}/runs?head_sha={sha}"))
        })
    {
        output.stdout = checks;
    }
    if output.success
        && let Some(checks) = reconcile_cancelled_workflow_checks(&output.stdout, standing, || {
            read(format!("repos/{repo}/actions/runs?head_sha={sha}&status=cancelled"))
        })
    {
        output.stdout = checks;
    }
    output
}

const SLOT_PROBE_WORKFLOW: &str = "mac-ci-runner-probe.yml";

fn without_slot_probe_runs(
    checks: &[u8],
    standing: bool,
    fetch_probe_runs: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut response: serde_json::Value = serde_json::from_slice(checks).ok()?;
    let runs = response.get_mut("check_runs")?.as_array_mut()?;
    if !runs.iter().any(|run| check_run_workflow_id(run).is_some()
        && (run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled")
            || !standing && check_run_failed(run)))
    {
        return None;
    }
    let probe: serde_json::Value = serde_json::from_slice(&fetch_probe_runs()?).ok()?;
    let ids: HashSet<u64> = probe.get("workflow_runs")?.as_array()?.iter()
        .filter_map(|run| run.get("id")?.as_u64())
        .collect();
    let listed = runs.len();
    runs.retain(|run| !check_run_workflow_id(run)
        .and_then(|id| id.parse::<u64>().ok())
        .is_some_and(|id| ids.contains(&id)));
    // The page total still counts the removed probes (GH #2958).
    let removed = (listed - runs.len()) as u64;
    if let Some(total) = response.get("total_count").and_then(serde_json::Value::as_u64) {
        response["total_count"] = total.saturating_sub(removed).into();
    }
    serde_json::to_vec(&response).ok()
}

// A cancelled workflow can have a failed rollup check. Its child checks
// cannot supply a verdict once GitHub confirms the workflow was cancelled.
fn reconcile_cancelled_workflow_checks(
    checks: &[u8],
    standing: bool,
    fetch_cancelled: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut response: serde_json::Value = serde_json::from_slice(checks).ok()?;
    let runs = response.get_mut("check_runs")?.as_array_mut()?;
    if !runs.iter().any(|run| check_run_failed(run) && check_run_workflow_id(run).is_some()) {
        return None;
    }
    // A standing read already has a verdict for an ordinary failed job. Probe
    // the parent only when a failed rollup or cancelled sibling makes it ambiguous.
    let (latest, _) = select_latest_check_runs(runs);
    if !latest.into_iter().filter(|run| check_run_failed(run)).any(|run| {
        let Some(id) = check_run_workflow_id(run) else { return false };
        !standing
            || run.get("name").and_then(serde_json::Value::as_str).is_some_and(|name| {
                name.rsplit_once('/').map_or(name, |(_, job)| job).trim() == "Fast Validation"
            })
            || runs.iter().any(|sibling| check_run_workflow_id(sibling) == Some(id)
                && sibling.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled"))
    }) {
        return None;
    }
    let cancelled: serde_json::Value = serde_json::from_slice(&fetch_cancelled()?).ok()?;
    let ids: HashSet<u64> = cancelled.get("workflow_runs")?.as_array()?.iter()
        .filter(|run| run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled"))
        .filter_map(|run| run.get("id")?.as_u64())
        .collect();
    if ids.is_empty() {
        return None;
    }
    for run in runs.iter_mut().filter(|run| {
        check_run_workflow_id(run)
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| ids.contains(&id))
    }) {
        run["status"] = "completed".into();
        run["conclusion"] = "cancelled".into();
    }
    serde_json::to_vec(&response).ok()
}

#[track_caller]
fn fetch_branch_check_runs(sha: &str, cwd: &Path, repo: &str, binary: &Path) -> GhApiOutput {
    let endpoint = format!("repos/{repo}/commits/{sha}/check-runs");
    if !STANDING_CI_READS.with(std::cell::Cell::get) {
        return gh_api_get(&endpoint, cwd, binary);
    }
    // Every parked delivery's tip was read again by each merge alert and
    // idle-relay lookup, 988 core calls an hour. A failure is not shared,
    // except the 422 for a commit GitHub does not have (cas-cf7d): a parked
    // candidate that was never pushed answered it on every pass.
    let key = crate::gh_budget::check_runs_key(repo, sha, BRANCH_CI_HOST);
    let missing_key = format!("{key} missing");
    let shared = crate::gh_budget::shared_read_by(
        &key,
        |bytes| crate::gh_budget::check_runs_ttl(bytes, crate::gh_budget::UNFINISHED_CHECK_RUNS_TTL),
        || {
            let remembered = crate::gh_budget::remembered(&missing_key, crate::gh_budget::UNFINISHED_CHECK_RUNS_TTL)
                .and_then(|bytes| serde_json::from_slice::<GhApiOutput>(&bytes).ok());
            if let Some(missing) = remembered {
                return Err(missing);
            }
            let output = gh_api_get(&endpoint, cwd, binary);
            if output.success {
                return Ok(output.stdout);
            }
            if names_missing_commit(&output)
                && let Ok(bytes) = serde_json::to_vec(&output)
            {
                crate::gh_budget::remember(&missing_key, &bytes);
            }
            Err(output)
        },
    );
    match shared {
        Ok(stdout) => GhApiOutput {
            success: true,
            status: "exit status: 0".to_string(),
            stdout,
            stderr: Vec::new(),
        },
        Err(failed) => failed,
    }
}

/// `gh api` for a commit GitHub does not have: HTTP 422 "No commit found for SHA".
fn names_missing_commit(output: &GhApiOutput) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    stderr.contains("422") && stderr.contains("no commit found")
}

#[track_caller]
pub(super) fn gh_api_get(endpoint: &str, cwd: &Path, binary: &Path) -> GhApiOutput {
    let mut command = Command::new(binary);
    command
        .current_dir(cwd)
        .env("GH_HOST", BRANCH_CI_HOST)
        .args(["api", "--method", "GET"]);
    command.arg(endpoint).args(["-F", "per_page=100"]);
    match crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(BRANCH_CI_LOOKUP_TIMEOUT),
        BRANCH_CI_LOOKUP_TIMEOUT,
    ) {
        Ok(output) => GhApiOutput {
            success: output.status.success(),
            status: output.status.to_string(),
            stdout: output.stdout,
            stderr: output.stderr,
        },
        Err(crate::bounded_process::BoundedCommandError::TimedOut) => GhApiOutput {
            success: false,
            status: "timed out".to_string(),
            stdout: Vec::new(),
            stderr: b"gh api timed out".to_vec(),
        },
        Err(crate::bounded_process::BoundedCommandError::Io) => GhApiOutput {
            success: false,
            status: "unavailable".to_string(),
            stdout: Vec::new(),
            stderr: b"gh api is unavailable".to_vec(),
        },
    }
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

pub(super) fn classify_branch_ci_response(_branch: &str, sha: &str, output: GhApiOutput) -> BranchCiState {
    if !output.success {
        let stderr = first_stderr_line(&output.stderr);
        let details =
            format!("{}\n{}", stderr, String::from_utf8_lossy(&output.stdout)).to_ascii_lowercase();
        if details.contains("422") || details.contains("404")
            || details.contains("no commit found") || details.contains("not found")
        {
            return BranchCiState::MissingCommit {
                sha: sha.to_string(),
                reason: format!("GitHub could not find the commit: {stderr}"),
            };
        }
        return BranchCiState::GhFailure {
            sha: sha.to_string(),
            status: output.status,
            stderr,
        };
    }

    let parsed: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(value) => value,
        Err(error) => {
            return BranchCiState::Unknown {
                sha: sha.to_string(),
                reason: format!("gh api returned invalid JSON: {error}"),
            };
        }
    };
    let Some(runs) = parsed
        .get("check_runs")
        .or_else(|| parsed.get("workflow_runs"))
        .and_then(serde_json::Value::as_array)
    else {
        return BranchCiState::Unknown {
            sha: sha.to_string(),
            reason: "gh api response omitted check_runs".to_string(),
        };
    };
    if runs.is_empty() {
        return BranchCiState::NoChecks {
            sha: sha.to_string(),
            reason: "no check runs for sha".to_string(),
            stderr: None,
        };
    }
    // GH #2958: a complete page of named deployment previews alone, once
    // finished, is confirmed absence of test CI. Any other check, an unnamed
    // run or a partial page is not.
    let previews_only = parsed.get("total_count").and_then(serde_json::Value::as_u64) == Some(runs.len() as u64)
        && runs.iter().all(|run| run.get("name").and_then(serde_json::Value::as_str)
            .is_some_and(|name| is_preview_check_run(run, name) && !names_validation(name)));

    // cas-5132: a re-push cancels a check and starts it again at the same
    // SHA. Per check name, the newest completed non-cancelled run is the verdict; a
    // check whose every run was cancelled is superseded (awaiting its
    // rerun), never red.
    let (runs, superseded) = select_latest_check_runs(runs);
    let waiting_for_rerun = superseded && !runs.iter().any(|run| check_run_unfinished(run));
    let mut pending = superseded;
    let mut url = None;
    let mut observed_checks = Vec::new();
    let mut test_checks = Vec::new();
    let mut passed_test_checks = Vec::new();
    let mut passed_test_url = None;
    for run in runs {
        if let Some(name) = run.get("name").and_then(serde_json::Value::as_str) {
            observed_checks.push(name.to_string());
            if is_test_check_run(run, name) {
                test_checks.push(name.to_string());
                if run.get("conclusion").and_then(serde_json::Value::as_str) == Some("success") {
                    passed_test_checks.push(name.to_string());
                    if let Some(run_url) = run.get("html_url").and_then(serde_json::Value::as_str) {
                        passed_test_url = Some(run_url.to_string());
                    }
                }
            }
        }
        if let Some(run_url) = run.get("html_url").and_then(serde_json::Value::as_str) {
            url = Some(run_url.to_string());
        }
        let conclusion = run.get("conclusion").and_then(serde_json::Value::as_str);
        if check_run_failed(run) {
            return BranchCiState::Red {
                sha: sha.to_string(),
                url: run
                    .get("html_url")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                job: run
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            };
        }
        if check_run_unfinished(run) {
            pending = true;
        } else if !matches!(conclusion, Some("success" | "neutral" | "skipped")) {
            return BranchCiState::Unknown {
                sha: sha.to_string(),
                reason: format!(
                    "check run has unsupported conclusion {}",
                    conclusion.unwrap_or("<missing>")
                ),
            };
        }
    }
    // cas-5132: only the change classifier (or another unfinished check) has
    // registered; the test jobs it fans out to have not appeared yet.
    if test_checks.is_empty()
        && (pending
            || observed_checks
                .iter()
                .any(|name| name.to_ascii_lowercase().contains("classify")))
    {
        return BranchCiState::Pending {
            sha: sha.to_string(),
            url,
            waiting_for_rerun,
        };
    }
    if test_checks.is_empty() {
        let sha = sha.to_string();
        let reason = format!(
            "no test check-runs found; observed: {}",
            if observed_checks.is_empty() {
                "unnamed checks".to_string()
            } else {
                observed_checks.join(", ")
            }
        );
        return if previews_only {
            BranchCiState::NoChecks { sha, reason, stderr: None }
        } else {
            BranchCiState::Unknown { sha, reason }
        };
    }
    if pending {
        BranchCiState::Pending {
            sha: sha.to_string(),
            url,
            waiting_for_rerun,
        }
    } else if passed_test_checks.is_empty() {
        BranchCiState::Unknown {
            sha: sha.to_string(),
            reason: format!(
                "test check-runs did not execute successfully: {}",
                test_checks.join(", ")
            ),
        }
    } else {
        BranchCiState::Green {
            sha: sha.to_string(),
            url: passed_test_url,
            test_checks: passed_test_checks,
        }
    }
}

/// One check-run still running: a non-`completed` status or no conclusion yet.
fn check_run_unfinished(run: &serde_json::Value) -> bool {
    run.get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status != "completed")
        || run.get("conclusion").and_then(serde_json::Value::as_str).is_none()
}

/// One check-run whose conclusion makes merge admission answer CI RED.
fn check_run_failed(run: &serde_json::Value) -> bool {
    matches!(
        run.get("conclusion").and_then(serde_json::Value::as_str),
        Some("failure" | "action_required" | "timed_out" | "stale" | "startup_failure")
    )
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

fn displaced_check_run(run: &serde_json::Value, runs: &[serde_json::Value]) -> bool {
    let suite = |run: &serde_json::Value| run.pointer("/check_suite/id").and_then(serde_json::Value::as_u64);
    let at = |run: &serde_json::Value, field: &str| {
        run.get(field).and_then(serde_json::Value::as_str)
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
    };
    let (Some(own), Some(cancelled_at)) = (suite(run), at(run, "completed_at")) else { return false };
    let cancelled = |other: &serde_json::Value| {
        other.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled")
    };
    if runs.iter().filter(|other| suite(*other) == Some(own) && cancelled(*other)).count() != 1 {
        return false;
    }
    runs.iter().any(|later| {
        suite(later) == Some(own)
            && later.get("conclusion").and_then(serde_json::Value::as_str) == Some("success")
            && later.get("name").and_then(serde_json::Value::as_str).is_some_and(|name| is_test_check_run(later, name))
            && at(later, "started_at").is_some_and(|started| started > cancelled_at)
    })
}

/// The verdict-bearing run of each check: the newest completed non-cancelled
/// run per name, falling back to its newest unfinished run. A queued duplicate
/// at the same SHA cannot erase a completed verdict. Unnamed runs pass through.
/// Returns whether any check had
/// only cancelled runs (superseded by a rerun that has not appeared yet).
fn select_latest_check_runs(runs: &[serde_json::Value]) -> (Vec<&serde_json::Value>, bool) {
    let cancelled = |run: &serde_json::Value| {
        run.get("conclusion").and_then(serde_json::Value::as_str) == Some("cancelled")
    };
    let id = |run: &serde_json::Value| run.get("id").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let mut latest: Vec<&serde_json::Value> = Vec::new();
    let mut superseded = false;
    let mut names: Vec<&str> = Vec::new();
    for run in runs {
        let Some(name) = run.get("name").and_then(serde_json::Value::as_str) else {
            if cancelled(run) {
                superseded = true;
            } else {
                latest.push(run);
            }
            continue;
        };
        if names.contains(&name) {
            continue;
        }
        names.push(name);
        let same = runs
            .iter()
            .filter(|other| other.get("name").and_then(serde_json::Value::as_str) == Some(name));
        match same.clone().filter(|run| !cancelled(run))
            .max_by_key(|run| (!check_run_unfinished(run), id(run))) {
            Some(run) => latest.push(run),
            None if same.clone().all(|run| displaced_check_run(run, runs)) => {}
            None => superseded = true,
        }
    }
    (latest, superseded)
}

/// A deployment preview is a check-run, but it is not test evidence. Require
/// a named validation job before a merge receipt can call CI green.
fn is_test_check_run(run: &serde_json::Value, name: &str) -> bool {
    !is_preview_check_run(run, name) && names_validation(name)
}

fn is_preview_check_run(run: &serde_json::Value, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    run.pointer("/app/slug").and_then(serde_json::Value::as_str) == Some("vercel")
        || lower.contains("vercel") || lower.contains("preview")
}

fn names_validation(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "test", "vitest", "jest", "playwright", "typescript", "typecheck", "lint", "eslint",
        "clippy", "cargo", "validation", "verify",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

fn first_stderr_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(redact_stderr_line)
        .unwrap_or_default()
}

/// Keep the first diagnostic line useful without allowing a gh token to enter
/// an MCP receipt. GitHub token prefixes are redacted as whole values; common
/// key/value and authorization forms are covered for test doubles and wrappers.
fn redact_stderr_line(line: &str) -> String {
    const TOKEN_PREFIXES: &[&str] = &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];
    const TOKEN_MARKERS: &[&str] = &[
        "GITHUB_TOKEN=",
        "GH_TOKEN=",
        "Authorization: Bearer ",
        "token ",
    ];
    let mut redacted = String::with_capacity(line.len());
    let mut cursor = 0;
    while cursor < line.len() {
        let remainder = &line[cursor..];
        if let Some(prefix) = TOKEN_PREFIXES
            .iter()
            .find(|prefix| remainder.starts_with(**prefix))
        {
            redacted.push_str("[REDACTED]");
            cursor += prefix.len();
            while cursor < line.len() {
                let character = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                    cursor += character.len_utf8();
                } else {
                    break;
                }
            }
            continue;
        }
        if let Some(marker) = TOKEN_MARKERS
            .iter()
            .find(|marker| remainder.starts_with(**marker))
        {
            redacted.push_str(marker);
            cursor += marker.len();
            while cursor < line.len() {
                let character = line[cursor..]
                    .chars()
                    .next()
                    .expect("cursor remains on a character boundary");
                if character.is_ascii_whitespace() || matches!(character, ',' | ';' | ')' | ']') {
                    break;
                }
                cursor += character.len_utf8();
            }
            redacted.push_str("[REDACTED]");
            continue;
        }
        let character = remainder
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        redacted.push(character);
        cursor += character.len_utf8();
    }
    redacted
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
