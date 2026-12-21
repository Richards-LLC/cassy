//! Low-frequency GitHub Actions failure watcher for live factory lanes.
//!
//! Active reminders and queued PRs use the fast cadence. Branch failure
//! monitoring continues independently after those subscriptions end.

use crate::factory::daemon::mcp_hooks::mcp;
use crate::gh_budget::{ci_cache_key, ci_host};
use crate::factory_ci_retry::DeliveryRun;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cas_store::{NotificationPriority, PromptQueueStore};
use serde::Deserialize;

use crate::bounded_process::{Command, Deadline, run_command};

mod delivery_wake;
mod git_wake;
#[cfg(any(test, feature = "test-support"))]
pub mod tests;

pub use delivery_wake::{
    CiCompleted, CiWake, DELIVERY_MERGE_CLOSE_GRACE, DeliveryPrObservation,
    EXTERNAL_CI_COMPLETED_EVENT, collect_delivery_pr_observations,
    local_workflow_defined, parse_ci_completed,
};
#[cfg(any(test, feature = "test-support"))]
pub use delivery_wake::{collect_ci_wakes, delivery_ci_rearms};
pub use git_wake::{
    EXTERNAL_BRANCH_CONTAINED_EVENT, EXTERNAL_TAG_EXISTS_EVENT, EXTERNAL_WAKE_INTERVAL,
    ExternalGitOutput, ExternalProbeKey, ExternalWakeCondition, ExternalWakeObservation,
    ExternalWakeProbe, external_filter_string, normalize_external_target_branch,
    parse_external_wake_condition, run_external_git_command,
};
#[cfg(any(test, feature = "test-support"))]
pub use git_wake::{external_wake_condition_observation, external_wake_condition_satisfied};

/// The normal GitHub Actions polling cadence.
pub const CI_WATCH_INTERVAL: Duration = Duration::from_secs(60);
/// The watcher's cadence while a `ci_completed` reminder is pending, so a
/// completed run wakes the supervisor within a minute.
pub const CI_WAKE_INTERVAL: Duration = Duration::from_secs(30);

/// cas-e369: poll at the faster wake cadence while a `ci_completed` reminder
/// is pending or a tracked PR sits in the merge queue, so an ejection reaches
/// the supervisor within 30 s.
pub fn ci_watch_interval(ci_wake_pending: bool, tracked_pr_queued: bool) -> Duration {
    if ci_wake_pending || tracked_pr_queued {
        CI_WAKE_INTERVAL
    } else {
        CI_WATCH_INTERVAL
    }
}
const GH_CALL_TIMEOUT: Duration = Duration::from_secs(8);
/// One open-PR merge-queue listing per repo per minute, machine-wide.
const MERGE_QUEUE_PROBE_TTL: Duration = Duration::from_secs(60);
pub const REQUIRED_PR_LANE_CHECK: &str = "Scoped Validation (factory/PR)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFailure {
    pub branch: String,
    pub head_sha: String,
    pub run_id: u64,
    pub delivery: Option<DeliveryRun>,
    pub run_url: String,
    pub failing_job: String,
    pub failing_test: Option<String>,
    /// Older failed runs on this branch that the current failure supersedes.
    /// They are retained only to make the one current alert explain what did
    /// not get replayed to the supervisor.
    suppressed_red_runs: Vec<SuppressedCiRun>,
    /// cas-6c13: the integration branch that already contains the red
    /// commit. A merged lane's red run is a blocker, not a routine notice.
    pub merged_into: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SuppressedCiRun {
    head_sha: String,
    run_id: u64,
}

impl CiFailure {
    pub fn dedupe_key(&self) -> String {
        format!("ci-red-run:{}:{}", self.branch, self.head_sha)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrLaneFailure {
    pub branch: String,
    pub delivery: Option<DeliveryRun>,
    pub task_id: String,
    pub worker: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub run_id: u64,
    pub run_url: String,
    pub check_name: String,
}

impl PrLaneFailure {
    pub fn dedupe_key(&self) -> String {
        format!("pr-lane-failed:{}:{}", self.pr_number, self.head_sha)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiWatchError {
    /// `gh` missing, unauthenticated, rate-limited, or otherwise unavailable.
    /// The daemon logs this only once per process and keeps running.
    Unavailable(String),
    /// The shared budget or a rate-limit hold deferred this probe.
    Deferred(String),
    Malformed(String),
}

impl std::fmt::Display for CiWatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) | Self::Deferred(reason) => write!(f, "{reason}"),
            Self::Malformed(reason) => write!(f, "{reason}"),
        }
    }
}

pub trait CiTransport {
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError>;
    /// The run's first job that actually failed (`failure` or `timed_out`),
    /// or `None` when no job did — a run whose jobs were only cancelled is not
    /// a red run (cas-c188).
    fn failing_job(&self, run_id: u64) -> Result<Option<String>, CiWatchError>;
    /// cas-c188: the branch's current tip on the forge, so a red run for an
    /// older commit is never relayed as the branch's state. `None` when the tip
    /// cannot be read; the watcher then keeps its previous behaviour.
    fn branch_tip(&self, _branch: &str) -> Result<Option<String>, CiWatchError> {
        Ok(None)
    }
    fn failed_log(&self, run_id: u64) -> Result<Option<String>, CiWatchError>;
    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError>;
    /// The listing read from GitHub now, never a shared cached snapshot: the
    /// confirming poll of a held queue exit must see whether the PR merged.
    fn merge_queue_pull_requests_fresh(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        self.merge_queue_pull_requests()
    }
    fn delivery_pull_requests(
        &self,
        branch: &str,
    ) -> Result<Vec<DeliveryPullRequest>, CiWatchError>;
    /// The PRs of every branch, newest first, in one read where the transport
    /// can (cas-a9eb): a poll asks once however many deliveries are parked.
    fn delivery_pull_requests_batch(
        &self,
        branches: &[&str],
    ) -> Result<BTreeMap<String, Vec<DeliveryPullRequest>>, CiWatchError> {
        branches
            .iter()
            .map(|branch| Ok(((*branch).to_string(), self.delivery_pull_requests(branch)?)))
            .collect()
    }
    /// cas-0f05: every run for one commit, whatever its status.
    fn runs_for_sha(&self, _sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(Vec::new())
    }
    /// cas-e845: the commit's check-runs (`check_runs` objects), or `None`
    /// when this transport cannot read them.
    fn check_runs_for_sha(
        &self,
        _sha: &str,
    ) -> Result<Option<Vec<serde_json::Value>>, CiWatchError> {
        Ok(None)
    }
    /// cas-e369: the run's first failed job and, when known, its failed step.
    fn failed_job_detail(&self, run_id: u64) -> Result<Option<FailedJob>, CiWatchError> {
        Ok(self.failing_job(run_id)?.map(|name| FailedJob { name, step: None }))
    }
    /// cas-dab7: annotation messages on the run's first failed job, where
    /// GitHub says "The hosted runner lost communication with the server".
    /// cas-e722: plus the timeout annotation of any job GitHub cancelled for
    /// exceeding its `timeout-minutes`.
    fn failed_job_annotations(&self, _run_id: u64) -> Result<Vec<String>, CiWatchError> {
        Ok(Vec::new())
    }
    /// cas-e722: the newest `merge_group` run of the PR still going, created
    /// within the last hour. A fail-fast run ejects its entry before the run
    /// completes.
    fn pending_merge_group_run(&self, _pr_number: u64) -> Result<Option<u64>, CiWatchError> {
        Ok(None)
    }
    /// cas-e722: which of `tests` an open `flaky` issue
    /// (scripts/ci-queue-flakes.py) saw fail in a run other than `run_id`
    /// that was not this PR's queue run.
    fn known_flaky_tests(
        &self,
        _run_id: u64,
        _pr_number: u64,
        _tests: &[String],
    ) -> Result<Vec<String>, CiWatchError> {
        Ok(Vec::new())
    }
    /// cas-503b: each test id and failed-attempt log from the run's
    /// `retry-passed-*` artifacts (scripts/ci-queue-flakes.py): tests that
    /// failed, then passed on their one merge-queue retry.
    fn retry_passed_tests(&self, _run_id: u64) -> Result<Vec<(String, String)>, CiWatchError> {
        Ok(Vec::new())
    }
}

/// cas-503b: a test that passed only on its merge-queue retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryFlake {
    pub test: String,
    pub log: String,
    pub run_url: String,
    pub run_created: Option<chrono::DateTime<chrono::Utc>>,
}

/// cas-e369: a failed job and the step inside it that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJob {
    pub name: String,
    pub step: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CiRun {
    pub id: u64,
    #[serde(default)]
    pub run_attempt: u64,
    #[serde(default)]
    pub workflow_id: Option<u64>,
    #[serde(default)]
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub name: String,
    pub head_branch: String,
    pub head_sha: String,
    pub html_url: String,
    pub status: String,
    pub conclusion: Option<String>,
    #[serde(default)]
    pub event: String,
    /// The run's check suite; its jobs are the check-runs that carry this id.
    #[serde(default)]
    pub check_suite_id: Option<u64>,
}

impl CiRun {
    fn delivery(&self) -> Option<DeliveryRun> {
        let repo = self.html_url.strip_prefix("https://github.com/")?
            .strip_suffix(&format!("/actions/runs/{}", self.id))?;
        Some(DeliveryRun {
            repo: repo.into(), workflow_id: self.workflow_id?, run: self.id,
            attempt: self.run_attempt, event: self.event.clone(),
        })
    }
}

/// The watcher's runs, as the deterministic-red check reads them.
impl crate::deterministic_red::WatchedRun for CiRun {
    fn completed_run(&self) -> crate::deterministic_red::CompletedRun {
        crate::deterministic_red::CompletedRun {
            id: self.id,
            run_attempt: self.run_attempt.max(1),
            name: self.name.clone(),
            head_branch: self.head_branch.clone(),
            head_sha: self.head_sha.clone(),
            html_url: self.html_url.clone(),
            conclusion: self.conclusion.clone(),
        }
    }
}

/// The watcher's runs, as delivery wakes read their CI evidence.
impl crate::factory_delivery_wake::CiRunEvidence for CiRun {
    fn delivery_evidence(&self) -> crate::factory_delivery_wake::DeliveryCiRun<'_> {
        crate::factory_delivery_wake::DeliveryCiRun {
            id: self.id,
            run_attempt: self.run_attempt.max(1),
            name: &self.name,
            event: &self.event,
            head_branch: &self.head_branch,
            head_sha: &self.head_sha,
            conclusion: self.conclusion.as_deref(),
            updated_at: self.updated_at,
        }
    }
}

/// The commit's runs once every one has completed; `None` while any is still
/// queued or running, or before the first run exists. Scheduled runs count
/// only when their workflow is named: they run on the default-branch tip on a
/// timer, and some sit queued for days.
pub fn ci_completed_runs(
    transport: &impl CiTransport,
    condition: &CiCompleted,
) -> Result<Option<Vec<CiRun>>, CiWatchError> {
    let runs = transport.runs_for_sha(&condition.sha)?;
    completed_selection(&runs, condition, || transport.check_runs_for_sha(&condition.sha))
}

fn completed_selection(
    runs: &[CiRun],
    condition: &CiCompleted,
    checks: impl FnOnce() -> Result<Option<Vec<serde_json::Value>>, CiWatchError>,
) -> Result<Option<Vec<CiRun>>, CiWatchError> {
    let runs: Vec<_> = runs.iter().filter(|run| condition.matches(run)).cloned().collect();
    let done = !runs.is_empty() && runs.iter().all(|run| run.status == "completed");
    if !done {
        return Ok(None);
    }
    // cas-e845: a run reports completed/success while one of its jobs is still
    // in_progress. Gate on merge admission's check-run rules, limited to these
    // runs' check suites so scheduled or unrelated workflows never hold the
    // wake. cas-ae6a: a failed check, or one cancelled with no rerun, settles.
    // Runs without a suite id keep run status.
    let suites: Option<Vec<u64>> = runs.iter().map(|run| run.check_suite_id).collect();
    if let Some(suites) = suites && let Some(checks) = checks()? {
        let suite_of = |check: &serde_json::Value| check.pointer("/check_suite/id").and_then(serde_json::Value::as_u64);
        let ours: Vec<serde_json::Value> = checks
            .into_iter()
            .filter(|check| suite_of(check).is_some_and(|suite| suites.contains(&suite)))
            .collect();
        if mcp().check_runs_still_running(&ours) {
            return Ok(None);
        }
        // Check runs gate readiness only. The workflow conclusion is GitHub's.
    }
    Ok(Some(runs))
}

/// The wake's overall verdict over its completed runs: `success`, `cancelled`
/// when nothing failed but a run was cancelled (cas-ae6a), else `failure`.
pub fn ci_outcome(runs: &[CiRun]) -> &'static str {
    let passed =
        |run: &CiRun| matches!(run.conclusion.as_deref(), Some("success" | "skipped" | "neutral"));
    let cancelled = |run: &CiRun| run.conclusion.as_deref() == Some("cancelled");
    if runs.iter().all(passed) {
        "success"
    } else if runs.iter().all(|run| passed(run) || cancelled(run)) {
        "cancelled"
    } else {
        "failure"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitingMergeDelivery {
    pub task_id: String,
    pub worker: String,
    pub branch: String,
    pub branch_tip: Option<String>,
    pub pr_number: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeliveryPullRequest {
    pub number: u64,
    #[serde(rename = "headRefName")]
    pub head_branch: String,
    #[serde(rename = "headRefOid")]
    pub head_sha: String,
    pub state: String,
    #[serde(rename = "mergedAt")]
    pub merged_at: Option<String>,
    #[serde(rename = "mergeCommit")]
    pub merge_commit: Option<DeliveryMergeCommit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeliveryMergeCommit {
    pub oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MergeQueuePullRequest {
    #[serde(default)]
    pub url: Option<String>,
    pub number: u64,
    #[serde(rename = "headRefName")]
    pub head_branch: String,
    #[serde(rename = "headRefOid")]
    pub head_sha: String,
    #[serde(rename = "isInMergeQueue")]
    pub is_in_merge_queue: bool,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "autoMergeRequest")]
    pub auto_merge_request: Option<AutoMergeRequest>,
    #[serde(rename = "statusCheckRollup")]
    pub status_check_rollup: Option<StatusCheckRollup>,
    /// cas-dab7: the PR's latest merge-queue removal.
    #[serde(rename = "timelineItems", default)]
    pub removals: Option<QueueRemovals>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QueueRemovals {
    pub nodes: Vec<QueueRemoval>,
}

/// GitHub's `RemovedFromMergeQueueEvent`; `reason` is e.g. `checks_timed_out`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct QueueRemoval {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AutoMergeRequest {
    #[serde(rename = "enabledAt")]
    pub enabled_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StatusCheckRollup {
    pub state: String,
}

impl MergeQueuePullRequest {
    fn auto_merge_armed(&self) -> bool {
        self.auto_merge_request.is_some()
    }

    fn checks_green(&self) -> bool {
        self.status_check_rollup
            .as_ref()
            .is_some_and(|rollup| rollup.state == "SUCCESS")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeQueueEjection {
    pub task_id: String,
    pub worker: String,
    pub pr_number: u64,
    pub failed_run_id: Option<u64>,
    pub occurrence: String,
    /// The PR head at the exit; a repair cycle is keyed on run and head.
    pub head_sha: String,
    /// cas-25ce: the merge-group entry this run was built on (GitHub names
    /// its commit in `pr-<n>-<base sha>`), which may be the real cause.
    pub ahead: AheadEntry,
    /// cas-dab7: GitHub's reason for the PR's latest queue removal.
    pub removal_reason: Option<String>,
    /// cas-dab7: set when the exit was runner loss or a check timeout, not
    /// the PR's code; the daemon requeues such an exit once per head.
    pub infra_cause: Option<String>,
}

/// cas-f2ea: what the merge-group entry ahead of a failed run shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AheadEntry {
    /// No entry ahead, or it did not fail.
    Clear,
    /// The entry ahead failed in this run.
    Failed(u64),
    /// The entry ahead is still running or could not be read.
    Unknown,
}

/// cas-f2ea: every run of the entry ahead, whatever its status, so a red
/// entry ahead still running is not mistaken for this PR's own failure.
fn ahead_entry(transport: &dyn CiTransport, failed: &CiRun, pr_number: u64) -> AheadEntry {
    let Some(base) = failed
        .head_branch
        .rsplit_once("/pr-")
        .and_then(|(_, suffix)| suffix.split_once('-'))
        .map(|(_, base)| base)
    else {
        return AheadEntry::Clear;
    };
    let Ok(runs) = transport.runs_for_sha(base) else {
        return AheadEntry::Unknown;
    };
    let ahead: Vec<_> = runs
        .iter()
        .filter(|run| {
            run.event == "merge_group"
                && merge_group_pr_number(&run.head_branch).is_some_and(|number| number != pr_number)
        })
        .collect();
    if let Some(run) = ahead.iter().find(|run| queue_run_failed(run)) {
        AheadEntry::Failed(run.id)
    } else if ahead.iter().any(|run| run.status != "completed") {
        AheadEntry::Unknown
    } else {
        AheadEntry::Clear
    }
}

/// cas-e369: a supervisor-owned PR (an open epic's `epic/` branch) that the
/// watcher tracks through the merge queue like a parked delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorPr {
    pub task_id: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergeQueuePoll {
    /// Reuse the bounded poll's actual PR records for read-only peer awareness.
    pub observed_prs: Option<Vec<crate::cloud::peers_detail::PeerPr>>,
    pub queued_prs: BTreeSet<u64>,
    pub ejections: Vec<MergeQueueEjection>,
    pub auto_merge_prs: BTreeSet<u64>,
    pub pr_lane_failures: Vec<PrLaneFailure>,
    /// cas-73fa: queue exits with no failed run, held for one confirming
    /// poll. A PR GitHub is merging can look dequeued for one poll.
    pub held_exits: BTreeSet<u64>,
}

#[derive(Deserialize)]
struct RunsResponse {
    workflow_runs: Vec<CiRun>,
}

#[derive(Deserialize)]
struct JobsResponse {
    jobs: Vec<CiJob>,
}

#[derive(Deserialize)]
struct CiJob {
    #[serde(default)]
    id: u64,
    name: String,
    conclusion: Option<String>,
    #[serde(default)]
    steps: Vec<CiStep>,
}

#[derive(Deserialize)]
struct CiStep {
    name: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Artifact {
    id: u64,
    name: String,
    size_in_bytes: u64,
    expired: bool,
}

#[derive(Deserialize)]
struct Artifacts {
    artifacts: Vec<Artifact>,
}

/// A job conclusion that makes a run red. `cancelled` and `skipped` do not:
/// a run whose jobs were all cancelled failed nothing (cas-c188).
fn job_conclusion_is_failure(conclusion: Option<&str>) -> bool {
    matches!(conclusion, Some("failure" | "timed_out"))
}

#[derive(Deserialize)]
struct BranchResponse {
    commit: BranchCommit,
}

#[derive(Deserialize)]
struct BranchCommit {
    sha: String,
}

#[derive(Deserialize)]
struct MergeQueueGraphqlResponse {
    data: MergeQueueGraphqlData,
}

#[derive(Deserialize)]
struct MergeQueueGraphqlData {
    repository: MergeQueueRepository,
}

#[derive(Deserialize)]
struct MergeQueueRepository {
    #[serde(rename = "pullRequests")]
    pull_requests: MergeQueuePullRequests,
}

#[derive(Deserialize)]
struct MergeQueuePullRequests {
    nodes: Vec<MergeQueuePullRequest>,
}

/// How a `ci_completed` workflow selector resolved against the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowSelection {
    Resolved(u64),
    Unknown,
    /// Several workflows match and the commit's runs do not single one out:
    /// `(workflow id, file path)` per candidate.
    Ambiguous(Vec<(u64, String)>),
}

/// Real, bounded `gh` transport.  The watcher intentionally uses the CLI so
/// it inherits the operator's normal `gh auth`/token setup without persisting
/// credentials in Cassy.
pub struct GhCiTransport {
    repo: String,
    cwd: PathBuf,
    gh_binary: PathBuf,
    /// cas-c24e: one completed-runs read per poll; two collectors share it.
    completed: std::sync::OnceLock<Vec<CiRun>>,
    /// cas-0bc1: the newest runs of every status, one read per poll; every
    /// commit looks itself up here instead of asking GitHub by sha.
    recent: std::sync::OnceLock<Result<RunPage, CiWatchError>>,
}

struct RunPage {
    runs: Vec<CiRun>,
    observed: SystemTime,
    // A SHA read can be newer than the shared page, even after a 304.
    off_page: std::sync::Mutex<BTreeMap<String, SystemTime>>,
}

impl GhCiTransport {
    pub fn from_project(project: &Path) -> Result<Self, CiWatchError> {
        let gh_binary = crate::github_repo::gh_binary();
        let repo = crate::github_repo::resolve_origin(project, &gh_binary, Duration::from_secs(2))
            .map_err(CiWatchError::Unavailable)?
            .canonical;
        Ok(Self {
            repo,
            cwd: project.to_path_buf(),
            gh_binary,
            completed: std::sync::OnceLock::new(),
            recent: std::sync::OnceLock::new(),
        })
    }

    /// Bind a selector to GitHub's workflow identity before persisting a wake.
    /// A display name shared by several workflows (one repository has three
    /// named "CI") binds to the one that ran for `sha`, the workflow its run
    /// reports by that name; otherwise the candidates are returned.
    pub fn resolve_workflow(
        &self,
        selector: &str,
        sha: &str,
    ) -> Result<WorkflowSelection, CiWatchError> {
        #[derive(Deserialize)]
        struct Workflow { id: u64, name: String, path: String }
        #[derive(Deserialize)]
        struct Page { workflows: Vec<Workflow> }
        let pages: Vec<Page> = self.gh_json(&[
            "api".into(), "-X".into(), "GET".into(),
            format!("repos/{}/actions/workflows", self.repo),
            "-f".into(), "per_page=100".into(), "--paginate".into(), "--slurp".into(),
        ])?;
        let matches: Vec<Workflow> = pages.into_iter().flat_map(|page| page.workflows).filter(|workflow| {
            if let Ok(id) = selector.parse::<u64>() {
                workflow.id == id
            } else {
                workflow.name == selector || workflow.path == selector
                    || workflow.path.rsplit('/').next() == Some(selector)
            }
        }).collect();
        if let [workflow] = matches.as_slice() {
            return Ok(WorkflowSelection::Resolved(workflow.id));
        }
        if matches.is_empty() {
            return Ok(WorkflowSelection::Unknown);
        }
        let ran: Vec<u64> = self.runs_for_sha(sha)?.into_iter().filter_map(|run| run.workflow_id).collect();
        let mut ran_matches = matches.iter().filter(|workflow| ran.contains(&workflow.id));
        if let (Some(workflow), None) = (ran_matches.next(), ran_matches.next()) {
            return Ok(WorkflowSelection::Resolved(workflow.id));
        }
        Ok(WorkflowSelection::Ambiguous(
            matches.into_iter().map(|workflow| (workflow.id, workflow.path)).collect(),
        ))
    }

    #[track_caller]
    fn gh_json<T: for<'de> Deserialize<'de>>(&self, args: &[String]) -> Result<T, CiWatchError> {
        let stdout = self.gh_bytes(args)?;
        serde_json::from_slice(&stdout)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))
    }

    #[track_caller]
    fn gh_bytes(&self, args: &[String]) -> Result<Vec<u8>, CiWatchError> {
        let output = self.gh_output(args)?;
        if !output.status.success() {
            return Err(Self::failed(&output));
        }
        Ok(output.stdout)
    }

    fn failed(output: &std::process::Output) -> CiWatchError {
        CiWatchError::Unavailable(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("gh CI watcher request failed")
                .to_string(),
        )
    }

    /// cas-2c0b8: a read that names the stored answer's ETag, so an unchanged
    /// resource answers 304 and costs no quota.
    #[track_caller]
    fn gh_conditional(&self, args: &[String], etag: Option<&str>) -> Result<crate::gh_budget::Conditional, CiWatchError> {
        let mut args = args.to_vec();
        args.push("--include".into());
        if let Some(etag) = etag {
            args.extend(["-H".into(), format!("If-None-Match: {etag}")]);
        }
        let output = self.gh_output(&args)?;
        // Another daemon can take the last slot between planning and the
        // locked reservation. Keep this subscriber's turn on a refusal.
        if let Some(reason) = crate::gh_budget::background_refusal(&output) {
            return Err(CiWatchError::Deferred(reason));
        }
        let (status, etag, body) = crate::gh_budget::included(&output.stdout);
        if status == Some(304) {
            return Ok(crate::gh_budget::Conditional::NotModified);
        }
        if !output.status.success() {
            return Err(Self::failed(&output));
        }
        Ok(crate::gh_budget::Conditional::Modified { body: body.to_vec(), etag })
    }

    #[track_caller]
    fn gh_output(&self, args: &[String]) -> Result<std::process::Output, CiWatchError> {
        // Avoid submitting a known-held probe for each subscriber. Cached
        // answers and the other quota remain usable during the hold.
        if let Some(wait) = crate::gh_budget::backoff_for(|| {
            crate::gh_budget::endpoint_class(&args.iter().map(|s| s.as_ref()).collect::<Vec<_>>())
        }) {
            return Err(CiWatchError::Deferred(format!("GitHub rate-limit backoff ({}s remaining)", wait.as_secs())));
        }
        let mut command = Command::new(&self.gh_binary);
        command.args(args).current_dir(&self.cwd).env("GH_HOST", ci_host());
        run_command(
            &mut command,
            Deadline::after(GH_CALL_TIMEOUT),
            GH_CALL_TIMEOUT,
        )
        .map_err(|error| {
            CiWatchError::Unavailable(match error {
                crate::bounded_process::BoundedCommandError::TimedOut => {
                    "gh CI watcher request timed out".to_string()
                }
                crate::bounded_process::BoundedCommandError::Io => {
                    "gh is unavailable for the CI watcher".to_string()
                }
            })
        })
    }

    /// Read the existing lane evidence, never the display/log attribution.
    /// The run and companion plan bind each caused test to this exact head.
    fn run_artifacts(&self, run_id: u64) -> Result<Vec<Artifact>, CiWatchError> {
        let response: Artifacts = serde_json::from_slice(&crate::gh_budget::shared_read(
            &ci_cache_key(&format!("run-artifacts {} {run_id}", self.repo)),
            RUN_EVIDENCE_TTL,
            || self.gh_bytes(&["api".into(), format!("repos/{}/actions/runs/{run_id}/artifacts?per_page=100", self.repo)]),
        )?)
        .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        Ok(response.artifacts)
    }

    fn lane_caused_tests(&self, run_id: u64, head: &str) -> Result<Vec<String>, CiWatchError> {
        let prefix = format!("lane-impact-{run_id}-");
        let mut names = Vec::new();
        for artifact in self.run_artifacts(run_id)?.into_iter().filter(|artifact| {
            !artifact.expired && artifact.size_in_bytes <= 64 * 1024 * 1024
                && artifact.name.strip_prefix(prefix.as_str()).is_some_and(|suffix|
                    suffix == "own" || ["ring-", "shard-"].iter().any(|kind| suffix.strip_prefix(kind)
                        .is_some_and(|shard| shard.parse::<u32>().is_ok())))
        }).take(8) {
            // Artifact IDs are immutable; repeated red polls reuse the bytes.
            let bytes = crate::gh_budget::shared_read(
                &ci_cache_key(&format!("lane-impact-{}-{}", self.repo, artifact.id)), Duration::from_secs(86400),
                || self.gh_bytes(&["api".into(), format!("repos/{}/actions/artifacts/{}/zip", self.repo, artifact.id)]),
            )?;
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
                .map_err(|error| CiWatchError::Malformed(format!("invalid lane evidence ZIP: {error}")))?;
            let mut matches_head = false;
            let mut caused = Vec::new();
            for index in 0..archive.len() {
                let Ok(mut file) = archive.by_index(index) else { continue };
                let name = Path::new(file.name()).file_name().and_then(|name| name.to_str()).unwrap_or("").to_string();
                if file.size() > 1024 * 1024 || !(name == "lane.json" || name.ends_with("-attribution.json")) { continue; }
                let Ok(data) = serde_json::from_reader::<_, serde_json::Value>(&mut file) else { continue };
                if name == "lane.json" {
                    matches_head = data["plan"]["head"].as_str() == Some(head);
                } else if let Some(rows) = data["caused"].as_array() {
                    caused.extend(rows.iter().filter_map(|row| row["test"].as_str())
                        .map(str::trim).filter(|name| !name.is_empty()).map(str::to_string));
                }
            }
            if matches_head {
                for name in caused {
                    if !names.contains(&name) { names.push(name); }
                }
            }
        }
        Ok(names)
    }

    fn merge_queue_listing(&self, fresh: bool) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        let repo = cas_runtime::git_evidence::RepoRef::from_owner_slash_repo(&self.repo)
            .ok_or_else(|| {
                CiWatchError::Unavailable(
                    "invalid GitHub repository for merge-queue watcher".to_string(),
                )
            })?;
        let query = "query($owner: String!, $name: String!) { repository(owner: $owner, name: $name) { pullRequests(first: 100, states: OPEN) { nodes { number url headRefName headRefOid isInMergeQueue updatedAt autoMergeRequest { enabledAt } statusCheckRollup { state } timelineItems(last: 1, itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) { nodes { ... on RemovedFromMergeQueueEvent { reason } } } } } } }";
        let args = [
            "api".to_string(),
            "graphql".to_string(),
            "-f".to_string(),
            format!("query={query}"),
            "-F".to_string(),
            format!("owner={}", repo.owner),
            "-F".to_string(),
            format!("name={}", repo.repo),
        ];
        // cas-c24e: every daemon on this machine shares one listing per repo
        // per minute instead of each polling it every 30 s.
        let bytes = crate::gh_budget::shared_read(
            &ci_cache_key(&format!("merge-queue-{}", self.repo)),
            if fresh { Duration::ZERO } else { MERGE_QUEUE_PROBE_TTL },
            || self.gh_bytes(&args),
        )?;
        let response: MergeQueueGraphqlResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid merge-queue JSON: {e}")))?;
        Ok(response.data.repository.pull_requests.nodes)
    }

    /// cas-dab7: put a PR back in the merge queue at exactly `head`, as
    /// delivery arms it.
    pub fn requeue(&self, pr: u64, head: &str) -> Result<(), CiWatchError> {
        let args = ["pr", "merge", &pr.to_string(), "--repo", &self.repo, "--auto", "--merge", "--match-head-commit", head];
        self.gh_bytes(&args.map(str::to_string)).map(drop)
    }

    #[track_caller]
    fn gh_text(&self, args: &[String]) -> Result<String, CiWatchError> {
        let output = self.gh_output(args)?;
        if !output.status.success() {
            return Ok(String::new()); // Test extraction is optional.
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

/// The runs read in one request. A shorter answer holds every run of the repo.
const RUNS_PAGE: usize = 100;

/// Whether the newest runs hold every run of the commit. They hold every run
/// newer than their oldest, so a commit is covered once its first run, the push
/// or merge group that created it, is among them; a commit with no listed run,
/// or only later ones (a schedule or a dispatch), may have older runs left out.
fn listing_covers(recent: &[CiRun], sha: &str) -> bool {
    recent.len() < RUNS_PAGE
        || recent.iter().filter(|run| run.head_sha == sha)
            .min_by_key(|run| run.id)
            .is_some_and(|first| matches!(first.event.as_str(), "push" | "merge_group"))
}

/// How long every daemon on the machine shares one repo's newest runs
/// (cas-2c0b8): under the 30 s wake cadence, so each poll reads fresh runs and
/// several daemons watching one repo read GitHub once between them.
const RECENT_RUNS_TTL: Duration = Duration::from_secs(25);

fn recent_runs_key(repo: &str) -> String {
    ci_cache_key(&format!("recent-runs {repo}"))
}

/// How long a failed run's jobs, log and artifact list are shared (cas-0bc1):
/// they change only by a rerun, and a red run was re-read on every poll.
const RUN_EVIDENCE_TTL: Duration = Duration::from_secs(600);

fn active_status(status: &str) -> bool {
    matches!(status, "queued" | "in_progress" | "waiting" | "requested" | "pending")
}

impl GhCiTransport {
    fn observe_runs(&self, sha: &str, runs: &[CiRun], observed: SystemTime) {
        let mut suites = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for run in runs.iter().filter(|run| run.head_sha == sha) {
            let suite = run.check_suite_id.unwrap_or_default();
            let valid = match run.conclusion.as_deref() {
                None => active_status(&run.status),
                Some("success" | "neutral" | "skipped") => run.status == "completed",
                _ => false,
            };
            if !valid || suite == 0 || run.id == 0 || run.run_attempt == 0
                || !ids.insert(run.id) || suites.insert(suite, run).is_some()
            {
                suites.clear();
                break;
            }
        }
        let attempts: Vec<_> = suites.iter().map(|(&suite, run)| (run.id, run.run_attempt, suite)).collect();
        crate::gh_budget::fence_check_runs(&self.repo, sha, observed, &attempts, |bytes| {
            let Ok(answer) = serde_json::from_slice::<serde_json::Value>(bytes) else { return false };
            let Some(checks) = answer["check_runs"].as_array() else { return false };
            let mut check_ids = BTreeSet::new();
            checks.iter().all(|check| {
                let Some(id) = check["id"].as_u64() else { return false };
                let Some(suite) = check["check_suite"]["id"].as_u64() else { return false };
                let Some(run) = suites.get(&suite) else { return false };
                id != 0 && check_ids.insert(id) && match check["status"].as_str() {
                    Some("completed") => matches!(check["conclusion"].as_str(), Some("success" | "neutral" | "skipped")),
                    Some(status) => active_status(status) && run.conclusion.is_none()
                        && check.get("conclusion").is_some_and(serde_json::Value::is_null),
                    None => false,
                }
            }) && mcp().check_runs_still_running(checks)
        });
    }

    fn read_runs(&self, sha: &str, admit: impl FnOnce() -> Result<(), CiWatchError>) -> Result<Vec<CiRun>, CiWatchError> {
        let page = self.page(SystemTime::UNIX_EPOCH)?;
        if listing_covers(&page.runs, sha) {
            return Ok(page.runs.iter().filter(|run| run.head_sha == sha).cloned().collect());
        }
        let (bytes, observed) = crate::gh_budget::conditional_read_since(
            &ci_cache_key(&format!("runs-by-sha {} {sha}", self.repo)),
            page.observed, |_| RECENT_RUNS_TTL,
            |etag| {
                admit()?;
                self.gh_conditional(&[
                    "api".into(), "-X".into(), "GET".into(),
                    format!("repos/{}/actions/runs", self.repo),
                    "-f".into(), format!("head_sha={sha}"),
                    "-f".into(), "per_page=100".into(),
                ], etag)
            },
        )?;
        let response: RunsResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        self.observe_runs(sha, &response.workflow_runs, observed);
        page.off_page.lock().unwrap_or_else(|e| e.into_inner()).insert(sha.into(), observed);
        Ok(response.workflow_runs)
    }

    fn read_checks(
        &self, sha: &str, admit: impl FnOnce() -> Result<(), CiWatchError>,
    ) -> Result<Option<Vec<serde_json::Value>>, CiWatchError> {
        let since = self.recent.get().and_then(|page| page.as_ref().ok()).and_then(|page| {
            if listing_covers(&page.runs, sha) {
                Some(page.observed)
            } else {
                page.off_page.lock().unwrap_or_else(|e| e.into_inner()).get(sha).copied()
            }
        }).unwrap_or_else(SystemTime::now);
        let (bytes, _) = crate::gh_budget::conditional_read_since(
            &crate::gh_budget::check_runs_key(&self.repo, sha, &ci_host()),
            since, |_| RECENT_RUNS_TTL,
            |etag| {
                admit()?;
                self.gh_conditional(&[
                    "api".to_string(),
                    "-X".to_string(),
                    "GET".to_string(),
                    format!("repos/{}/commits/{sha}/check-runs", self.repo),
                    "-f".to_string(),
                    "per_page=100".to_string(),
                ], etag)
            },
        )?;
        let response: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        response
            .get("check_runs")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .map(Some)
            .ok_or_else(|| {
                CiWatchError::Malformed("check-runs response omitted check_runs".to_string())
            })
    }

    fn run_jobs(&self, run_id: u64) -> Result<JobsResponse, CiWatchError> {
        let bytes = crate::gh_budget::shared_read(
            &ci_cache_key(&format!("run-jobs {} {run_id}", self.repo)),
            RUN_EVIDENCE_TTL,
            || self.gh_bytes(&[
                "api".to_string(),
                "-X".to_string(),
                "GET".to_string(),
                format!("repos/{}/actions/runs/{run_id}/jobs", self.repo),
            ]),
        )?;
        serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))
    }

    fn page(&self, since: SystemTime) -> Result<&RunPage, CiWatchError> {
        self.recent.get_or_init(|| self.fetch_recent_runs(since)).as_ref().map_err(Clone::clone)
    }

    fn recent_runs(&self) -> Result<&[CiRun], CiWatchError> {
        Ok(&self.page(SystemTime::UNIX_EPOCH)?.runs)
    }

    fn fetch_recent_runs(&self, since: SystemTime) -> Result<RunPage, CiWatchError> {
        // cas-2c0b8: one listing per repo per poll for every daemon on the
        // machine, and a 304 when no run changed.
        let args = [
            "api".to_string(),
            "-X".to_string(),
            "GET".to_string(),
            format!("repos/{}/actions/runs", self.repo),
            "-f".to_string(),
            format!("per_page={RUNS_PAGE}"),
        ];
        let (bytes, observed) = crate::gh_budget::conditional_read_since(&recent_runs_key(&self.repo), since, |_| RECENT_RUNS_TTL, |etag| {
            self.gh_conditional(&args, etag)
        })?;
        let response: RunsResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        // Registration reads checks independently of completion selection.
        // Fence every observed SHA even when it gets no probe this poll.
        for sha in response.workflow_runs.iter().map(|run| &run.head_sha).collect::<BTreeSet<_>>() {
            self.observe_runs(sha, &response.workflow_runs, observed);
        }
        Ok(RunPage { runs: response.workflow_runs, observed, off_page: Default::default() })
    }
}

/// The watcher's `gh` transport, for a red run's failed log.
impl crate::deterministic_red::FailedLogSource for GhCiTransport {
    fn failed_run_log(&self, run_id: u64) -> Result<Option<String>, String> {
        CiTransport::failed_log(self, run_id).map_err(|error| error.to_string())
    }
}

impl CiTransport for GhCiTransport {
    /// cas-5a84: filtered here, not by `status=completed`, which GitHub
    /// documents as a search parameter. With that listing as its only input,
    /// the watcher first acted on main's red run 55 min after it finished.
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        if let Some(runs) = self.completed.get() {
            return Ok(runs.clone());
        }
        let runs: Vec<CiRun> = self.recent_runs()?.iter()
            .filter(|run| run.status == "completed").cloned().collect();
        let _ = self.completed.set(runs.clone());
        Ok(runs)
    }

    fn failing_job(&self, run_id: u64) -> Result<Option<String>, CiWatchError> {
        let response = self.run_jobs(run_id)?;
        Ok(response
            .jobs
            .into_iter()
            .find(|job| job_conclusion_is_failure(job.conclusion.as_deref()))
            .map(|job| job.name))
    }

    fn branch_tip(&self, branch: &str) -> Result<Option<String>, CiWatchError> {
        // An unreadable tip (a deleted branch, a transient API error) keeps
        // the pre-cas-c188 behaviour rather than silencing a real red run.
        Ok(crate::gh_budget::conditional_read_by(
            &ci_cache_key(&format!("branch-tip {} {branch}", self.repo)),
            |_| Duration::from_secs(60),
            |etag| self.gh_conditional(&[
                "api".to_string(),
                "-X".to_string(),
                "GET".to_string(),
                format!("repos/{}/branches/{branch}", self.repo),
            ], etag),
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BranchResponse>(&bytes).ok())
        .map(|response| response.commit.sha)
        .filter(|sha| !sha.is_empty()))
    }

    fn failed_log(&self, run_id: u64) -> Result<Option<String>, CiWatchError> {
        let cached = crate::gh_budget::shared_read(
            &ci_cache_key(&format!("failed-log {} {run_id}", self.repo)),
            RUN_EVIDENCE_TTL,
            || match self.gh_text(&[
                "run".to_string(),
                "view".to_string(),
                run_id.to_string(),
                "--repo".to_string(),
                self.repo.clone(),
                "--log-failed".to_string(),
            ]) {
                Ok(log) if !log.is_empty() => Ok(log.into_bytes()),
                Ok(_) => Err(None),
                Err(error) => Err(Some(error)),
            },
        );
        match cached {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(None) => Ok(None),
            Err(Some(error)) => Err(error),
        }
    }

    fn runs_for_sha(&self, sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
        self.read_runs(sha, || Ok(()))
    }

    fn check_runs_for_sha(&self, sha: &str) -> Result<Option<Vec<serde_json::Value>>, CiWatchError> {
        self.read_checks(sha, || Ok(()))
    }

    fn failed_job_detail(&self, run_id: u64) -> Result<Option<FailedJob>, CiWatchError> {
        let response = self.run_jobs(run_id)?;
        Ok(response
            .jobs
            .into_iter()
            .find(|job| job_conclusion_is_failure(job.conclusion.as_deref()))
            .map(|job| FailedJob {
                step: job
                    .steps
                    .into_iter()
                    .find(|step| job_conclusion_is_failure(step.conclusion.as_deref()))
                    .map(|step| step.name),
                name: job.name,
            }))
    }

    fn failed_job_annotations(&self, run_id: u64) -> Result<Vec<String>, CiWatchError> {
        let jobs = self.run_jobs(run_id)?.jobs;
        let annotations = |job: &CiJob| -> Result<Vec<String>, CiWatchError> {
            let annotations: Vec<serde_json::Value> = self.gh_json(&[
                "api".to_string(),
                format!("repos/{}/check-runs/{}/annotations", self.repo, job.id),
            ])?;
            Ok(annotations.iter().filter_map(|a| a["message"].as_str().map(str::to_string)).collect())
        };
        let mut messages = match jobs.iter()
            .find(|job| job_conclusion_is_failure(job.conclusion.as_deref()) && job.id != 0)
        {
            Some(job) => annotations(job)?,
            None => Vec::new(),
        };
        // cas-e722: GitHub ends a timed-out job `cancelled`, like the siblings
        // a fail-fast cancel stopped; only its annotation tells them apart.
        for job in jobs.iter().filter(|job| job.conclusion.as_deref() == Some("cancelled") && job.id != 0) {
            messages.extend(annotations(job)?.into_iter().filter(|message| message.contains(JOB_TIMEOUT)));
        }
        Ok(messages)
    }

    fn pending_merge_group_run(&self, pr_number: u64) -> Result<Option<u64>, CiWatchError> {
        Ok(pending_queue_run(self.recent_runs()?, pr_number))
    }

    fn known_flaky_tests(
        &self,
        run_id: u64,
        pr_number: u64,
        tests: &[String],
    ) -> Result<Vec<String>, CiWatchError> {
        let issues: Vec<serde_json::Value> = self.gh_json(&[
            "api".to_string(), "-X".to_string(), "GET".to_string(),
            format!("repos/{}/issues", self.repo),
            "-f".to_string(), "labels=flaky".to_string(),
            "-f".to_string(), "state=open".to_string(),
            "-f".to_string(), "per_page=100".to_string(),
        ])?;
        let completed = self.completed_runs()?;
        // Another PR's queue run, or a run outside the queue, failed it too.
        let independent = |id: u64| {
            let run = completed.iter().find(|run| run.id == id).cloned().or_else(|| {
                self.gh_json::<CiRun>(&["api".to_string(), format!("repos/{}/actions/runs/{id}", self.repo)]).ok()
            });
            run.is_some_and(|run| run.event != "merge_group" || merge_group_pr_number(&run.head_branch) != Some(pr_number))
        };
        let mut known = Vec::new();
        for (test, runs) in issues.iter().filter_map(|issue| queue_flake(issue["body"].as_str()?)) {
            if tests.contains(&test) && !known.contains(&test)
                && runs.into_iter().any(|id| id != run_id && independent(id))
            {
                known.push(test);
            }
        }
        Ok(known)
    }

    fn retry_passed_tests(&self, run_id: u64) -> Result<Vec<(String, String)>, CiWatchError> {
        let mut tests = Vec::new();
        for artifact in self.run_artifacts(run_id)?.into_iter().filter(|artifact|
            !artifact.expired && artifact.size_in_bytes <= 1024 * 1024 && artifact.name.starts_with("retry-passed-"))
        {
            let bytes = self.gh_bytes(&["api".into(), format!("repos/{}/actions/artifacts/{}/zip", self.repo, artifact.id)])?;
            let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else { continue };
            for index in 0..archive.len() {
                let Ok(file) = archive.by_index(index) else { continue };
                let Ok(record) = serde_json::from_reader::<_, serde_json::Value>(file) else { continue };
                tests.extend(record["tests"].as_array().into_iter().flatten().filter_map(|test| {
                    Some((test["id"].as_str()?.to_string(), test["log"].as_str().unwrap_or_default().to_string()))
                }));
            }
        }
        Ok(tests)
    }

    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        self.merge_queue_listing(false)
    }

    fn merge_queue_pull_requests_fresh(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        self.merge_queue_listing(true)
    }

    fn delivery_pull_requests(
        &self,
        branch: &str,
    ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
        Ok(self.delivery_pull_requests_batch(&[branch])?.remove(branch).unwrap_or_default())
    }

    /// One GraphQL request for every branch, matched to its PRs locally
    /// (cas-a9eb). One `gh pr list` per parked delivery per poll, 111 a minute
    /// for train lanes that never get a PR, tripped GitHub's secondary limit
    /// and held every Cassy call in backoff for half an hour at a time. The
    /// branch names travel as variables, so none is spliced into the query.
    fn delivery_pull_requests_batch(
        &self,
        branches: &[&str],
    ) -> Result<BTreeMap<String, Vec<DeliveryPullRequest>>, CiWatchError> {
        let repo = cas_runtime::git_evidence::RepoRef::from_owner_slash_repo(&self.repo)
            .ok_or_else(|| CiWatchError::Unavailable("invalid GitHub repository for the delivery PR lookup".to_string()))?;
        let mut found = BTreeMap::new();
        for chunk in branches.chunks(DELIVERY_PR_BATCH) {
            let variables: String = (0..chunk.len()).map(|n| format!(", $h{n}: String!")).collect();
            let fields: String = (0..chunk.len()).map(|n| format!(
                " pr{n}: pullRequests(headRefName: $h{n}, states: [OPEN, CLOSED, MERGED], first: 20, orderBy: {{field: CREATED_AT, direction: DESC}}) {{ nodes {{ number headRefName headRefOid state mergedAt mergeCommit {{ oid }} }} }}"
            )).collect();
            let query = format!("query($owner: String!, $name: String!{variables}) {{ repository(owner: $owner, name: $name) {{{fields} }} }}");
            let mut args = vec![
                "api".to_string(), "graphql".to_string(),
                "-f".to_string(), format!("query={query}"),
                "-f".to_string(), format!("owner={}", repo.owner),
                "-f".to_string(), format!("name={}", repo.repo),
            ];
            for (n, branch) in chunk.iter().enumerate() {
                args.push("-f".to_string());
                args.push(format!("h{n}={branch}"));
            }
            // Alias positions belong to this exact ordered batch. Share
            // simultaneous reads and slow empty discovery to once a minute.
            let key = ci_cache_key(&format!("delivery-pr {} {chunk:?}", self.repo));
            let ttl = |bytes: &[u8]| {
                let empty = serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|answer| {
                    answer["data"]["repository"].as_object().is_some_and(|prs| {
                        prs.values().all(|pr| pr["nodes"].as_array().is_some_and(Vec::is_empty))
                    })
                });
                crate::gh_budget::jittered(if empty { CI_WATCH_INTERVAL } else { RECENT_RUNS_TTL }, &key)
            };
            let bytes = crate::gh_budget::shared_read_by(&key, ttl, || self.gh_bytes(&args))?;
            let answer: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|e| CiWatchError::Malformed(format!("invalid delivery PR JSON: {e}")))?;
            for (n, branch) in chunk.iter().enumerate() {
                let pulls = serde_json::from_value(answer["data"]["repository"][format!("pr{n}")]["nodes"].clone())
                    .map_err(|e| CiWatchError::Malformed(format!("invalid delivery PR JSON: {e}")))?;
                found.insert((*branch).to_string(), pulls);
            }
        }
        Ok(found)
    }
}

/// Branches asked in one request, so a poll reads at most one request per 150
/// watched branches. A query must stay bounded: 150 lookups of 20 PRs are 3,000
/// of GitHub's 500,000 nodes and well inside the command-line limit, so a
/// project's whole parked set (111 today) is one read; only a larger one takes
/// another.
const DELIVERY_PR_BATCH: usize = 150;

/// cas-e722: a queue run whose entry failed. A fail-fast job cancels the
/// rest of a red queue run, so the run ends `cancelled`, not `failure`.
fn queue_run_failed(run: &CiRun) -> bool {
    matches!(run.conclusion.as_deref(), Some("failure" | "cancelled"))
}

/// cas-e722: the PR's newest `merge_group` run still going. A run created
/// over an hour ago no longer holds an exit; the queue watchdog cancels
/// stale runs well before that.
fn pending_queue_run(runs: &[CiRun], pr_number: u64) -> Option<u64> {
    let horizon = chrono::Utc::now() - chrono::Duration::hours(1);
    runs.iter()
        .filter(|run| run.event == "merge_group" && run.status != "completed"
            && merge_group_pr_number(&run.head_branch) == Some(pr_number)
            && run.created_at.is_some_and(|created| created > horizon))
        .map(|run| run.id)
        .max()
}

/// GitHub's annotation on a job stopped by its `timeout-minutes`.
pub const JOB_TIMEOUT: &str = "exceeded the maximum execution time";

/// cas-e722: the Rust test and observed run ids in a flake issue body's
/// `<!-- cas-queue-flake: {json} -->` line (scripts/ci-queue-flakes.py).
fn queue_flake(body: &str) -> Option<(String, Vec<u64>)> {
    let state = body.lines().find_map(|line| line.strip_prefix("<!-- cas-queue-flake: ")?.strip_suffix(" -->"))?;
    let state: serde_json::Value = serde_json::from_str(state).ok()?;
    if state["test"]["runner"] != "rust" {
        return None;
    }
    let runs = state["runs"].as_array()?.iter().filter_map(|id| id.as_str()?.parse().ok()).collect();
    Some((state["test"]["name"].as_str()?.to_string(), runs))
}

fn merge_group_pr_number(branch: &str) -> Option<u64> {
    let (_, suffix) = branch.rsplit_once("/pr-")?;
    suffix.split_once('-')?.0.parse().ok()
}

/// The queue snapshot is intentionally small: one GraphQL open-PR listing and
/// the existing completed-runs listing per minute. A delivery is ejected when
/// its open PR leaves a previously-observed queue, or when a failed
/// `merge_group` run proves that ejection after a daemon restart.
#[cfg(any(test, feature = "test-support"))]
pub fn collect_merge_queue_ejections(
    transport: &dyn CiTransport,
    deliveries: &[AwaitingMergeDelivery],
    previously_queued: &BTreeSet<u64>,
) -> Result<MergeQueuePoll, CiWatchError> {
    collect_merge_queue_ejections_with_arm_state(
        transport,
        deliveries,
        previously_queued,
        &BTreeSet::new(),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn collect_merge_queue_ejections_with_arm_state(
    transport: &dyn CiTransport,
    deliveries: &[AwaitingMergeDelivery],
    previously_queued: &BTreeSet<u64>,
    previously_armed: &BTreeSet<u64>,
) -> Result<MergeQueuePoll, CiWatchError> {
    collect_tracked_merge_queue_ejections(
        transport,
        deliveries,
        &[],
        previously_queued,
        previously_armed,
        &BTreeSet::new(),
    )
}

/// One CI-watch poll's GitHub reads, without persisting anything.
#[derive(Default)]
pub struct GithubPoll {
    pub failures: Vec<CiFailure>,
    pub queue_poll: MergeQueuePoll,
    /// Each ejection with its failing job and whether the entry ahead of it
    /// may be the cause (cas-25ce/cas-f2ea).
    pub ejections: Vec<(MergeQueueEjection, Option<String>, bool)>,
    pub delivery_pr_observations: Vec<DeliveryPrObservation>,
    pub ci_wakes: (Vec<CiWake>, bool),
    pub ci_rearms: Vec<delivery_wake::Rearm>,
    /// cas-503b: tests that passed only on a merge-queue retry, from runs
    /// this watcher reads for the first time.
    pub retry_flakes: Vec<RetryFlake>,
    /// The completed-run listing the poll already read, for the
    /// deterministic-red check on shared branches.
    pub completed_runs: Vec<CiRun>,
}

/// Read the listing first. A completed run fences the shared pending checks
/// before an armed retry classifies it and before either failure relay runs.
/// A listing error must not prevent independent merge intents from progressing.
pub(super) async fn poll_and_retry(
    root: &Path,
    session: &str,
    poll: impl FnOnce() -> Result<GithubPoll, CiWatchError>,
) -> Result<GithubPoll, CiWatchError> {
    let result = poll();
    if let Err(error) = crate::factory_ci_retry::retry_pending(root, session).await {
        tracing::warn!(%error, "CI merge retry scan failed");
    }
    result
}

/// cas-c24e: the daemon's poll and `cas factory ci-watch-dry-run` share this
/// read, so the dry run spends exactly what one daemon poll spends.
pub fn read_github(
    cas_dir: &Path,
    project: &Path,
    session_name: &str,
    watched_branches: &BTreeSet<String>,
    previously_queued: &BTreeSet<u64>,
    previously_armed: &BTreeSet<u64>,
    previously_held: &BTreeSet<u64>,
    lookups: &super::merge_queue_ejection::FailedRunLookups,
) -> Result<GithubPoll, CiWatchError> {
    let _background = crate::gh_budget::background();
    let deliveries = super::merge_queue_ejection::awaiting_merge_deliveries(cas_dir);
    let supervisor_prs = super::merge_queue_ejection::supervisor_prs(cas_dir);
    let candidates = super::queue_and_events::ci_completed_candidates(cas_dir, session_name);
    // Train deliveries have lane CI even when their target is not main.
    // Keep their exact parked branch/anchor separate from the PR-only list.
    let tasks = crate::store::open_task_store_cached(cas_dir).ok();
    let mut lanes = tasks.as_ref().and_then(|store| store.list(Some(cas_types::TaskStatus::AwaitingMerge)).ok())
        .unwrap_or_default();
    lanes.retain(|task| !crate::factory_delivery_wake::published(task));
    let track_prs = !deliveries.is_empty() || !supervisor_prs.is_empty();
    let mut pending = crate::quality_ledger::estimates::pending_pipeline_subjects(cas_dir);
    if !track_prs && watched_branches.is_empty() && candidates.is_empty()
        && lanes.is_empty() && pending.is_empty()
    {
        return Ok(GithubPoll::default());
    }
    let turn = crate::gh_budget::ci_turn(&ci_cache_key(&format!("{cas_dir:?} {session_name}")));
    let transport = GhCiTransport::from_project(project)?;
    // A new subscription cannot be consumed using a pre-subscription page.
    let since = candidates.iter().map(|(row, _)| row.created_at).max()
        .map(SystemTime::from).unwrap_or(SystemTime::UNIX_EPOCH);
    let page = transport.page(since)?;
    let cursor = ci_cache_key(&format!("ci-next {} {cas_dir:?} {session_name}", transport.repo));
    let (wakes, ci_rearms) = delivery_wake::collect_subscriptions(
        &candidates, delivery_wake::rearm_candidates(cas_dir, session_name, &lanes),
        Some((&page.runs, &cursor)),
        |sha, admit| transport.read_runs(sha, admit),
        |sha, admit| transport.read_checks(sha, admit),
    );
    let waiting = wakes.len() < candidates.len() || !ci_rearms.is_empty();
    drop(turn);
    let ci_wakes = (wakes, waiting);
    let mut watched = watched_branches.clone();
    watched.extend(lanes.iter().filter_map(|task| task.deliverables.parked_branch.clone()));
    // Include completed main failures even if a newer run already superseded their wake.
    for run in transport.completed_runs()? {
        if run.head_branch == "main" && run.event == "push" && is_branch_ci_verdict(&run)
            && run.conclusion.as_deref() == Some("failure")
            && let Some(finished_at) = run.updated_at
        {
            crate::quality_ledger::main_breakage_after_inheritance(
                cas_dir, project, &run.head_sha, run.id, &run.html_url, finished_at,
            );
        }
    }
    let failures = match collect_failures(&transport, &watched) {
        Ok(failures) => mark_merged_failures(project, failures),
        Err(error) if !ci_wakes.0.is_empty() || !ci_rearms.is_empty() => {
            tracing::warn!(%error, "branch failure details deferred");
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    for failure in &failures {
        let matching: Vec<_> = lanes.iter().filter(|task|
            task.deliverables.parked_branch.as_deref() == Some(failure.branch.as_str())
                && task.deliverables.factory_branch_anchor.as_deref() == Some(failure.head_sha.as_str())).collect();
        if matching.is_empty() { continue; }
        match transport.lane_caused_tests(failure.run_id, &failure.head_sha) {
            Ok(names) => for task in matching {
                // A slow artifact read must not attach facts to a replacement delivery.
                if tasks.as_ref().and_then(|store| store.get(&task.id).ok()).is_some_and(|current|
                    current.status == cas_types::TaskStatus::AwaitingMerge
                        && !crate::factory_delivery_wake::published(&current)
                        && current.deliverables.parked_branch == task.deliverables.parked_branch
                        && current.deliverables.factory_branch_anchor == task.deliverables.factory_branch_anchor)
                {
                    mcp().record_failing_tests(cas_dir, &task.id, &names);
                }
            },
            Err(error) => tracing::debug!(run = failure.run_id, %error, "lane class-audit evidence unavailable"),
        }
    }
    // Parked branches augment evidence collection, not the caller's relay scope.
    let failures = failures.into_iter().filter(|failure| watched_branches.contains(&failure.branch)).collect();
    let mut queue_poll = if track_prs {
        // A GraphQL failure must neither erase queue history nor discard
        // completed REST subscriptions. Confirm exits on a successful read.
        collect_tracked_merge_queue_ejections(
            &transport, &deliveries, &supervisor_prs, previously_queued, previously_armed, previously_held,
        ).unwrap_or_else(|error| {
            tracing::debug!(%error, "merge queue probe deferred");
            MergeQueuePoll {
                queued_prs: previously_queued.clone(),
                auto_merge_prs: previously_armed.clone(),
                held_exits: previously_held.clone(),
                ..Default::default()
            }
        })
    } else {
        MergeQueuePoll::default()
    };
    // cas-fd0a: name each ejection's failing job for the wake.
    let ejections = std::mem::take(&mut queue_poll.ejections)
        .into_iter()
        .map(|mut ejection| {
            let job = lookups.failing_job(&transport, ejection.failed_run_id);
            // cas-bc25: keep the failing tests as data, so the repair verdict must name their class.
            mcp().record_failing_tests(
                cas_dir, &ejection.task_id, &lookups.failing_test_names(ejection.failed_run_id));
            let group_mate = lookups.ahead_may_be_cause(&transport, ejection.failed_run_id, ejection.ahead);
            ejection.infra_cause = lookups.infra_cause(&transport, &ejection);
            (ejection, job, group_mate)
        })
        .collect();
    let delivery_pr_observations = collect_delivery_pr_observations(&transport, &deliveries)
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "delivery PR probe deferred");
            Vec::new()
        });
    let retry_flakes = lookups.retry_flakes(&transport);
    // Settle outstanding promises from the poll's existing completed-run read.
    // Job timestamps are fetched only for a matching unsettled promise.
    let mut remaining=3;
    if !pending.is_empty() && let Some(runs)=transport.completed.get() {
        for run in runs.iter().filter(|run|run.conclusion.as_deref()==Some("success")) {
            let stage=match (run.name.as_str(),run.event.as_str()) {
                ("CI","push") if run.head_branch.starts_with("factory/")=>"lane_ci",
                ("CI","push") if run.head_branch.starts_with("epic/release-train-")=>"train_tip_suite",
                ("CI","workflow_dispatch") if run.head_branch.starts_with("epic/release-train-")=>"train_tip_suite",
                ("CI","merge_group")=>"merge_queue", ("Release","push")=>"release_publish", _=>continue,
            };
            if !pending.contains(&format!("{stage}:{}",run.head_sha)) { continue; }
            let Some(start)=run.created_at else { continue; };
            if remaining==0 { break; }
            remaining-=1;
            let jobs:Result<serde_json::Value,_>=transport.gh_json(&["api".into(),format!("repos/{}/actions/runs/{}/jobs?per_page=100",transport.repo,run.id)]);
            if let Ok(jobs)=jobs {
                if stage=="train_tip_suite" && !jobs["jobs"].as_array().into_iter().flatten()
                    .any(|j|j["name"].as_str().is_some_and(crate::quality_ledger::estimates::is_suite_job)) { continue; }
                if let Some(end)=jobs["jobs"].as_array().into_iter().flatten()
                .filter_map(|j|j["completed_at"].as_str().and_then(|s|chrono::DateTime::parse_from_rfc3339(s).ok()).map(|t|t.with_timezone(&chrono::Utc))).max() {
                crate::quality_ledger::estimates::record_pipeline_completion(cas_dir,stage,run.id,Some(&run.head_sha),start,end,Some(&run.html_url));
                pending.remove(&format!("{stage}:{}",run.head_sha));
                }
            }
        }
    }
    let completed_runs = transport.completed.get().cloned().unwrap_or_default();
    Ok(GithubPoll { failures, queue_poll, ejections, delivery_pr_observations, ci_wakes, ci_rearms, retry_flakes, completed_runs })
}

/// cas-e369: as above, also tracking supervisor-owned epic PRs. An epic PR
/// that leaves the queue unmerged wakes the supervisor exactly like a parked
/// delivery does; it has no worker to instruct.
// gate[W-44 watchdog]: Merge-queue ejection and repair cycle
pub fn collect_tracked_merge_queue_ejections(
    transport: &dyn CiTransport,
    deliveries: &[AwaitingMergeDelivery],
    supervisor_prs: &[SupervisorPr],
    previously_queued: &BTreeSet<u64>,
    previously_armed: &BTreeSet<u64>,
    previously_held: &BTreeSet<u64>,
) -> Result<MergeQueuePoll, CiWatchError> {
    // cas-c24e: a held exit's confirming poll reads GitHub itself; a shared
    // snapshot from before the PR merged would report a false ejection.
    let pulls = if previously_held.is_empty() {
        transport.merge_queue_pull_requests()?
    } else {
        transport.merge_queue_pull_requests_fresh()?
    };
    let runs = transport.completed_runs()?;
    let mut failed_runs = BTreeMap::<u64, &CiRun>::new();
    for run in &runs {
        if run.event == "merge_group"
            && queue_run_failed(run)
            && let Some(pr) = merge_group_pr_number(&run.head_branch)
        {
            failed_runs
                .entry(pr)
                .and_modify(|current| {
                    if run.id > current.id {
                        *current = run;
                    }
                })
                .or_insert(run);
        }
    }

    let mut poll = MergeQueuePoll::default();
    poll.observed_prs = Some(pulls.iter().map(|pr| crate::cloud::peers_detail::PeerPr {
        url: pr.url.clone(),
        head_sha: pr.head_sha.clone(),
        branch: pr.head_branch.clone(),
        number: pr.number,
        state: "OPEN".into(),
        in_merge_queue: pr.is_in_merge_queue,
    }).collect());
    let tracked = deliveries
        .iter()
        .map(|delivery| (&delivery.task_id, delivery.worker.as_str(), &delivery.branch))
        .chain(
            supervisor_prs
                .iter()
                .map(|epic| (&epic.task_id, "", &epic.branch)),
        );
    for (task_id, worker, branch) in tracked {
        let Some(pr) = pulls.iter().find(|pr| &pr.head_branch == branch) else {
            // A normally merged PR leaves the open-PR listing; it is never an ejection.
            continue;
        };
        if pr.auto_merge_armed() {
            poll.auto_merge_prs.insert(pr.number);
        }
        if pr.is_in_merge_queue {
            poll.queued_prs.insert(pr.number);
            continue;
        }
        let failed_run = failed_runs.get(&pr.number);
        let failed_run_id = failed_run.map(|run| run.id);
        let arm_vanished = pr.head_branch.starts_with("factory/")
            && previously_armed.contains(&pr.number)
            && !pr.auto_merge_armed()
            && pr.checks_green();
        if !previously_queued.contains(&pr.number) && failed_run_id.is_none() && !arm_vanished {
            continue;
        }
        // Use the same snapshot identity on the observed exit and on later
        // polls/restarts. Keying one path by queue-exit and the other by run
        // delivered the same failure twice. The PR update retains distinct
        // later queue exits even when GitHub still lists an older red run.
        let disarmed = arm_vanished && failed_run_id.is_none() && !previously_queued.contains(&pr.number);
        // cas-e722: a fail-fast run ejects its entry while the run is still
        // cancelling. Hold the exit until that run completes, so it is judged
        // by its own run rather than by none or an older one.
        let pending = transport.pending_merge_group_run(pr.number).ok().flatten();
        if !disarmed && pending.is_some_and(|run| failed_run_id.is_none_or(|failed| run > failed)) {
            poll.held_exits.insert(pr.number);
            poll.queued_prs.insert(pr.number);
            continue;
        }
        // cas-73fa: a PR GitHub is merging can look dequeued for one poll, and
        // its failed run can be listed a poll after the exit. Hold a run-less
        // exit for one confirming poll, and key the episode by the exit alone
        // so a run listed later is the same notice.
        if !disarmed && failed_run_id.is_none() && !previously_held.contains(&pr.number) {
            poll.held_exits.insert(pr.number);
            poll.queued_prs.insert(pr.number);
            continue;
        }
        let ahead = failed_run.map_or(AheadEntry::Clear, |run| ahead_entry(transport, run, pr.number));
        // cas-f2ea: an entry ahead still running gets one confirming poll
        // before this exit is judged; still unknown then, it is not counted.
        if ahead == AheadEntry::Unknown && !previously_held.contains(&pr.number) {
            poll.held_exits.insert(pr.number);
            poll.queued_prs.insert(pr.number);
            continue;
        }
        let occurrence = if disarmed {
            format!("auto-merge-disarmed:{}:{}", pr.head_sha, pr.updated_at)
        } else {
            format!("queue-exit:{}", pr.updated_at)
        };
        poll.ejections.push(MergeQueueEjection {
            task_id: task_id.clone(),
            worker: worker.to_string(),
            pr_number: pr.number,
            failed_run_id,
            occurrence,
            head_sha: pr.head_sha.clone(),
            ahead,
            removal_reason: pr.removals.as_ref()
                .and_then(|removals| removals.nodes.last()?.reason.clone()),
            infra_cause: None,
        });
    }
    poll.pr_lane_failures = collect_pr_lane_failures(transport, deliveries, &pulls, &runs)?;
    Ok(poll)
}

/// Find the latest failed required PR-lane run for each current delivery PR.
/// Factory PRs receive this check from their branch push event, so `event` is
/// deliberately not used as the discriminator; the required job name is the
/// stable check identity. Matching the current PR head prevents a stale red
/// run from waking a worker after a corrective push.
// gate[W-43 watchdog]: PR-lane failure (pr_lane_failed)
pub fn collect_pr_lane_failures(
    transport: &dyn CiTransport,
    deliveries: &[AwaitingMergeDelivery],
    pulls: &[MergeQueuePullRequest],
    runs: &[CiRun],
) -> Result<Vec<PrLaneFailure>, CiWatchError> {
    let mut latest = BTreeMap::<(u64, String), (&AwaitingMergeDelivery, &CiRun)>::new();
    for delivery in deliveries {
        let Some(pr) = pulls.iter().find(|pr| pr.head_branch == delivery.branch) else {
            continue;
        };
        if !pr.head_branch.starts_with("factory/") || pr.head_sha.is_empty() {
            continue;
        }
        for run in runs {
            if run.status != "completed"
                || run.conclusion.as_deref() != Some("failure")
                || run.head_branch != delivery.branch
                || run.head_sha != pr.head_sha
            {
                continue;
            }
            let key = (pr.number, run.head_sha.clone());
            let replace = latest.get(&key).is_none_or(|(_, current)| run.id > current.id);
            if replace {
                latest.insert(key, (delivery, run));
            }
        }
    }

    let mut failures = Vec::new();
    for ((pr_number, head_sha), (delivery, run)) in latest {
        let Some(check_name) = transport.failing_job(run.id)? else {
            continue;
        };
        if check_name != REQUIRED_PR_LANE_CHECK {
            continue;
        }
        failures.push(PrLaneFailure {
            branch: run.head_branch.clone(),
            delivery: run.delivery(),
            task_id: delivery.task_id.clone(),
            worker: delivery.worker.clone(),
            pr_number,
            head_sha,
            run_id: run.id,
            run_url: run.html_url.clone(),
            check_name,
        });
    }
    Ok(failures)
}

fn is_branch_ci_verdict(run: &CiRun) -> bool {
    run.name == "CI"
        && matches!(run.event.as_str(), "push" | "merge_group")
        && run.status == "completed"
}

/// Keep only the latest completed CI push/merge-group failure per watched branch.
///
/// GitHub Action run IDs increase monotonically.  Selecting the highest run ID
/// per branch makes the current completed conclusion authoritative: a newer
/// green run resolves an older failure, while a newer red run replaces it.  We
/// deliberately do this before looking up failed jobs/logs so a historical
/// backlog is both silent and cheap to scan.
// gate[W-42 watchdog]: CI red-run watcher
pub fn collect_failures(
    transport: &dyn CiTransport,
    watched_branches: &BTreeSet<String>,
) -> Result<Vec<CiFailure>, CiWatchError> {
    let runs = transport.completed_runs()?;
    let mut latest_by_branch = BTreeMap::<String, &CiRun>::new();

    for run in &runs {
        if !is_branch_ci_verdict(run) || !watched_branches.contains(&run.head_branch) {
            continue;
        }
        let replace = latest_by_branch
            .get(&run.head_branch)
            .is_none_or(|current| run.id > current.id);
        if replace {
            latest_by_branch.insert(run.head_branch.clone(), run);
        }
    }

    let mut failures = Vec::new();
    for (_, run) in latest_by_branch {
        if run.conclusion.as_deref() != Some("failure") {
            continue;
        }
        // cas-c188: a run for a commit the branch has moved past is history,
        // not the branch's state. Main can go weeks without a completed run of
        // its own (merge-queue receipts are reused), which made a seven-week-old
        // run the "latest" and relayed it as current.
        if let Some(tip) = transport.branch_tip(&run.head_branch)?
            && tip != run.head_sha
        {
            continue;
        }
        // A run whose jobs were cancelled, not failed, is not red; with no
        // failed job there is nothing to name or fix.
        let Some(failing_job) = transport.failing_job(run.id)? else {
            continue;
        };

        let mut suppressed_red_runs: Vec<_> = runs
            .iter()
            .filter(|older| {
                older.head_branch == run.head_branch
                    && older.id < run.id
                    && is_branch_ci_verdict(older)
                    && older.conclusion.as_deref() == Some("failure")
            })
            .map(|older| SuppressedCiRun {
                head_sha: older.head_sha.clone(),
                run_id: older.id,
            })
            .collect();
        suppressed_red_runs.sort_by_key(|older| older.run_id);

        let failing_test = transport
            .failed_log(run.id)?
            .as_deref()
            .and_then(first_failing_test);
        failures.push(CiFailure {
            branch: run.head_branch.clone(),
            head_sha: run.head_sha.clone(),
            run_id: run.id,
            delivery: run.delivery(),
            run_url: run.html_url.clone(),
            failing_job,
            failing_test,
            suppressed_red_runs,
            merged_into: None,
        });
    }
    Ok(failures)
}

/// cas-6c13: name, for each red factory-lane run, a non-factory branch that
/// already contains its commit (`git branch -a --contains`). Read-only Git.
pub fn mark_merged_failures(project: &Path, mut failures: Vec<CiFailure>) -> Vec<CiFailure> {
    for failure in failures
        .iter_mut()
        .filter(|f| f.branch.starts_with("factory/"))
    {
        let args = [
            "branch",
            "-a",
            "--format=%(refname:short)",
            "--contains",
            &failure.head_sha,
        ];
        let Ok(output) = run_external_git_command(project, &args.map(str::to_string)) else {
            continue;
        };
        failure.merged_into = output
            .stdout
            .lines()
            .map(|name| name.trim().trim_start_matches("origin/"))
            .find(|name| !name.is_empty() && !name.starts_with("factory/") && *name != "HEAD")
            .map(str::to_string);
    }
    failures
}

/// Extract the common Rust/nextest failure shape without treating log parsing
/// as authoritative.  Missing or unfamiliar logs simply omit the test name.
pub fn first_failing_test(log: &str) -> Option<String> {
    failing_tests(log).next()
}

/// Every failing test in log order, each once (cas-25ce). cas-503b: a test
/// that passed on its retry printed its first failure too; it is not one.
pub fn failing_tests(log: &str) -> impl Iterator<Item = String> + '_ {
    let flaky: std::collections::HashSet<String> = log.lines()
        .filter_map(|line| passed_on_retry(&log_text(line)))
        .collect();
    let mut seen = std::collections::HashSet::new();
    log.lines()
        .filter_map(|line| failing_test(&log_text(line)))
        .filter(move |name| !flaky.contains(name) && seen.insert(name.clone()))
}

/// The test a libtest `test <name> ... FAILED` line or a nextest
/// `FAIL [time] (n/m) <binary> <name>` line names; after a retry, nextest's
/// final failure reads `TRY 2 FAIL [time] ...` (cas-503b).
fn failing_test(text: &str) -> Option<String> {
    let text = text.trim();
    if let Some(test) = text.strip_prefix("test ") {
        let (name, outcome) = test.rsplit_once(" ... ")?;
        return outcome.contains("FAILED").then(|| name.trim().to_string());
    }
    let text = match text.strip_prefix("TRY ") {
        Some(retry) => retry.split_once(' ').filter(|(attempt, _)| attempt.parse::<u32>().is_ok_and(|n| n > 1))?.1,
        None => text,
    };
    text.strip_prefix("FAIL [")?.split_whitespace().last().map(str::to_string)
}

/// cas-503b: the test a nextest line reports passing on a retry: `TRY 2
/// PASS [time] ...` as it runs, `FLAKY 2/2 [time] ...` in the summary.
fn passed_on_retry(text: &str) -> Option<String> {
    let text = text.trim();
    let rest = match text.strip_prefix("FLAKY ") {
        Some(rest) => rest,
        None => text.strip_prefix("TRY ")?.split_once(' ')?.1.strip_prefix("PASS [")?,
    };
    rest.split_whitespace().last().map(str::to_string)
}

/// cas-d5f6: a `gh run view --log-failed` line is `job<TAB>step<TAB>timestamp
/// text`, with colour codes as ESC bytes or gh's caret form `^[[31;1m`.
/// Return the text alone.
pub fn log_text(line: &str) -> String {
    let mut text = line;
    let mut columns = line.splitn(3, '\t');
    if let (Some(_), Some(_), Some(rest)) = (columns.next(), columns.next(), columns.next()) {
        text = rest.split_once(' ')
            .filter(|(stamp, _)| chrono::DateTime::parse_from_rfc3339(stamp).is_ok())
            .map_or(rest, |(_, after)| after);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(['\u{1b}', '^']) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let code = tail.strip_prefix("\u{1b}[").or_else(|| tail.strip_prefix("^[[")).and_then(|body| {
            let end = body.find(|c: char| !c.is_ascii_digit() && c != ';')?;
            body[end..].starts_with('m').then(|| &body[end + 1..])
        });
        match code {
            Some(after) => rest = after,
            // A lone ESC or caret is ordinary text (both are one byte).
            None => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub fn relay_body(failure: &CiFailure) -> String {
    let test = failure
        .failing_test
        .as_deref()
        .map(|name| format!("\nFirst failing test: {name}"))
        .unwrap_or_default();
    let suppressed = failure
        .suppressed_red_runs
        .first()
        .zip(failure.suppressed_red_runs.last())
        .map(|(oldest, newest)| {
            format!(
                "\nSuppressed {} historical red run(s) on this branch ({} through {}).",
                failure.suppressed_red_runs.len(),
                oldest.head_sha,
                newest.head_sha,
            )
        })
        .unwrap_or_default();
    let next = match &failure.merged_into {
        Some(integration) => format!(
            "BLOCKER: this commit is already merged into {integration}. Fix or revert it there before {integration} is queued."
        ),
        None => "This red run is the branch's latest completed conclusion; inspect or fix it before merging further lanes.".to_string(),
    };
    format!(
        "<ci-red-run branch=\"{}\" head_sha=\"{}\" run_id=\"{}\">\nCI failed on branch {} at {}.\nRun: {}\nFailing job: {}{}{}\n{next}\n</ci-red-run>",
        failure.branch,
        failure.head_sha,
        failure.run_id,
        failure.branch,
        failure.head_sha,
        failure.run_url,
        failure.failing_job,
        test,
        suppressed,
    )
}

/// Durable prompt handoff.  The stable key makes repeated polls and daemon
/// restarts silent for the same `(branch, head_sha)` red run.
pub fn emit_failure(
    queue: &dyn PromptQueueStore,
    factory_session: &str,
    failure: &CiFailure,
) -> Result<bool, String> {
    let key = failure.dedupe_key();
    let source = format!("lifecycle-wake:{key}");
    let (summary, priority) = match &failure.merged_into {
        Some(integration) => (
            format!(
                "BLOCKER: merged lane {} is red in {integration}",
                failure.branch
            ),
            NotificationPriority::Critical,
        ),
        None => (
            format!("CI FAILED: {} ({})", failure.branch, failure.head_sha),
            NotificationPriority::High,
        ),
    };
    match queue
        .enqueue_idempotent(
            &source,
            "supervisor",
            &relay_body(failure),
            Some(factory_session),
            Some(&summary),
            Some(priority),
            &key,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map_err(|e| format!("could not enqueue CI red-run relay: {e}"))?
    {
        cas_store::EnqueueIdempotentResult::Created(_) => Ok(true),
        cas_store::EnqueueIdempotentResult::AlreadyExists(_) => Ok(false),
    }
}
