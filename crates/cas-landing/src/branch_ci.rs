//! A commit's CI as GitHub's check runs report it: the fetch, the classification
//! and the one-word answers a delivery tip is admitted on.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crate::bounded_process::Command;

/// A bounded response from the `gh api` invocation used by the merge receipt.
/// Keeping status, stdout, and stderr together lets classification distinguish
/// an empty/no-PR response from an authentication or transport failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GhApiOutput {
    pub success: bool,
    pub status: String,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// CI evidence at the tip when it validates code, otherwise at the latest code commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchCiState {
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

pub const BRANCH_CI_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const GH_TIMED_OUT: &str = "timed out";

impl GhApiOutput {
    /// GitHub gave no answer in time, as opposed to answering with an error.
    pub fn timed_out(&self) -> bool {
        !self.success && self.status == GH_TIMED_OUT
    }
}

impl BranchCiState {
    /// The commit this state describes.
    pub fn sha(&self) -> &str {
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

fn delivery_tip_ci_answer(sha: &str, cwd: &Path) -> Result<&'static str, String> {
    delivery_tip_ci_runs(sha, cwd).map(|(conclusion, _)| conclusion)
}

pub fn delivery_tip_ci_runs(sha: &str, cwd: &Path) -> Result<(&'static str, Vec<serde_json::Value>), String> {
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

/// The workflow run in a check-run's Actions URL, which is `.../actions/runs/<id>/job/<job>`.
pub fn check_run_workflow_id(run: &serde_json::Value) -> Option<&str> {
    let tail = run
        .get("html_url")
        .and_then(serde_json::Value::as_str)?
        .split_once("/actions/runs/")?
        .1;
    let id = tail.split('/').next()?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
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

thread_local! {
    static STANDING_CI_READS: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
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
    standing_ci_reads_within(crate::gh_budget::UNFINISHED_CHECK_RUNS_TTL, read)
}

/// [`standing_ci_reads`] whose answer for a commit with an unfinished check is
/// at most `unfinished` old.
pub fn standing_ci_reads_within<T>(unfinished: Duration, read: impl FnOnce() -> T) -> T {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            STANDING_CI_READS.with(|standing| standing.set(self.0));
        }
    }
    let _restore = Restore(STANDING_CI_READS.with(|standing| standing.replace(Some(unfinished))));
    // A standing poll is background for the GitHub budget too (cas-bd8f).
    let _background = crate::gh_budget::background();
    read()
}

pub const BRANCH_CI_HOST: &str = "github.com";

/// API endpoints bind the canonical repository explicitly; gh api has no -R.
/// Fresh unless the caller is inside [`standing_ci_reads`].
#[track_caller]
pub fn fetch_branch_ci(sha: &str, cwd: &Path, repo: &str, binary: &Path) -> GhApiOutput {
    fetch_branch_ci_within(sha, cwd, repo, binary, BRANCH_CI_LOOKUP_TIMEOUT)
}

/// [`fetch_branch_ci`] that waits up to `timeout` for a fresh check-runs answer.
#[track_caller]
pub fn fetch_branch_ci_within(sha: &str, cwd: &Path, repo: &str, binary: &Path, timeout: Duration) -> GhApiOutput {
    let mut output = fetch_branch_check_runs(sha, cwd, repo, binary, timeout);
    if output.success && names_another_commit(sha, &output.stdout) {
        output = GhApiOutput {
            success: false,
            status: "wrong commit".to_string(),
            stdout: Vec::new(),
            // No SHA here: the classifier reads "404" or "422" as a missing commit.
            stderr: b"GitHub's check runs name another commit".to_vec(),
        };
    }
    let standing = STANDING_CI_READS.with(std::cell::Cell::get).is_some();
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

/// Whether any of these check runs names a commit other than `sha`. One such
/// run makes the whole answer contradictory, so none of it is evidence for
/// `sha`. A run that names no commit is taken as the answer to the question.
fn names_another_commit(sha: &str, checks: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(checks).ok()
        .and_then(|response| response.get("check_runs")?.as_array().cloned())
        .is_some_and(|runs| runs.iter()
            .filter_map(|run| run.get("head_sha")?.as_str())
            .any(|head| head != sha))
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
fn fetch_branch_check_runs(sha: &str, cwd: &Path, repo: &str, binary: &Path, timeout: Duration) -> GhApiOutput {
    let endpoint = format!("repos/{repo}/commits/{sha}/check-runs");
    let Some(unfinished) = STANDING_CI_READS.with(std::cell::Cell::get) else {
        return gh_api_get_within(&endpoint, cwd, binary, timeout);
    };
    // Every parked delivery's tip was read again by each merge alert and
    // idle-relay lookup, 988 core calls an hour. A failure is not shared,
    // except the 422 for a commit GitHub does not have (cas-cf7d): a parked
    // candidate that was never pushed answered it on every pass.
    let key = crate::gh_budget::check_runs_key(repo, sha, BRANCH_CI_HOST);
    let missing_key = format!("{key} missing");
    let shared = crate::gh_budget::shared_read_by(
        &key,
        |bytes| crate::gh_budget::check_runs_ttl(bytes, unfinished),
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
pub fn gh_api_get(endpoint: &str, cwd: &Path, binary: &Path) -> GhApiOutput {
    gh_api_get_within(endpoint, cwd, binary, BRANCH_CI_LOOKUP_TIMEOUT)
}

#[track_caller]
fn gh_api_get_within(endpoint: &str, cwd: &Path, binary: &Path, timeout: Duration) -> GhApiOutput {
    let mut command = Command::new(binary);
    command
        .current_dir(cwd)
        .env("GH_HOST", BRANCH_CI_HOST)
        .args(["api", "--method", "GET"]);
    command.arg(endpoint).args(["-F", "per_page=100"]);
    match crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(timeout),
        timeout,
    ) {
        Ok(output) => GhApiOutput {
            success: output.status.success(),
            status: output.status.to_string(),
            stdout: output.stdout,
            stderr: output.stderr,
        },
        Err(crate::bounded_process::BoundedCommandError::TimedOut) => GhApiOutput {
            success: false,
            status: GH_TIMED_OUT.to_string(),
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

pub fn classify_branch_ci_response(_branch: &str, sha: &str, output: GhApiOutput) -> BranchCiState {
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
pub fn check_run_unfinished(run: &serde_json::Value) -> bool {
    run.get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status != "completed")
        || run.get("conclusion").and_then(serde_json::Value::as_str).is_none()
}

/// One check-run whose conclusion makes merge admission answer CI RED.
pub fn check_run_failed(run: &serde_json::Value) -> bool {
    matches!(
        run.get("conclusion").and_then(serde_json::Value::as_str),
        Some("failure" | "action_required" | "timed_out" | "stale" | "startup_failure")
    )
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
pub fn select_latest_check_runs(runs: &[serde_json::Value]) -> (Vec<&serde_json::Value>, bool) {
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
pub fn is_test_check_run(run: &serde_json::Value, name: &str) -> bool {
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

#[cfg(test)]
mod tests;
