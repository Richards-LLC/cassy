//! Low-frequency GitHub Actions failure watcher for live factory lanes.
//!
//! The factory refreshes its local state every two seconds, but GitHub is
//! deliberately queried only once a minute.  That is at most sixty REST calls
//! per hour for the run list plus the occasional failed-run detail lookup.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

use cas_store::{NotificationPriority, PromptQueueStore};
use serde::Deserialize;

use crate::bounded_process::{Deadline, run_command};

/// The GitHub Actions polling cadence.  A factory uses at most 60 list calls
/// per hour; failed runs add one jobs call and one optional log lookup.
pub(crate) const CI_WATCH_INTERVAL: Duration = Duration::from_secs(60);
/// External reminder conditions use the same low-frequency cadence as the
/// GitHub watcher. Their state is the pending reminder row, so a daemon
/// restart simply evaluates the row again rather than losing an in-memory
/// edge detector.
pub(crate) const EXTERNAL_WAKE_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const EXTERNAL_BRANCH_CONTAINED_EVENT: &str = "branch_contained_in";
pub(crate) const EXTERNAL_TAG_EXISTS_EVENT: &str = "tag_exists";
/// cas-0f05: fires once every GitHub Actions run for a commit has completed.
pub(crate) const EXTERNAL_CI_COMPLETED_EVENT: &str = "ci_completed";
/// The watcher's cadence while a `ci_completed` reminder is pending, so a
/// completed run wakes the supervisor within a minute.
pub(crate) const CI_WAKE_INTERVAL: Duration = Duration::from_secs(30);

/// cas-e369: poll at the faster wake cadence while a `ci_completed` reminder
/// is pending or a tracked PR sits in the merge queue, so an ejection reaches
/// the supervisor within 30 s.
pub(crate) fn ci_watch_interval(ci_wake_pending: bool, tracked_pr_queued: bool) -> Duration {
    if ci_wake_pending || tracked_pr_queued {
        CI_WAKE_INTERVAL
    } else {
        CI_WATCH_INTERVAL
    }
}
const EXTERNAL_GIT_TIMEOUT: Duration = Duration::from_secs(2);
const GH_CALL_TIMEOUT: Duration = Duration::from_secs(8);
/// One open-PR merge-queue listing per repo per minute, machine-wide.
const MERGE_QUEUE_PROBE_TTL: Duration = Duration::from_secs(60);
pub(crate) const REQUIRED_PR_LANE_CHECK: &str = "Scoped Validation (factory/PR)";
pub(crate) const DELIVERY_MERGE_CLOSE_GRACE: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CiFailure {
    pub branch: String,
    pub head_sha: String,
    pub run_id: u64,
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
    pub(crate) fn dedupe_key(&self) -> String {
        format!("ci-red-run:{}:{}", self.branch, self.head_sha)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrLaneFailure {
    pub task_id: String,
    pub worker: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub run_id: u64,
    pub run_url: String,
    pub check_name: String,
}

impl PrLaneFailure {
    pub(crate) fn dedupe_key(&self) -> String {
        format!("pr-lane-failed:{}:{}", self.pr_number, self.head_sha)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CiWatchError {
    /// `gh` missing, unauthenticated, rate-limited, or otherwise unavailable.
    /// The daemon logs this only once per process and keeps running.
    Unavailable(String),
    Malformed(String),
}

impl std::fmt::Display for CiWatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "{reason}"),
            Self::Malformed(reason) => write!(f, "{reason}"),
        }
    }
}

pub(crate) trait CiTransport {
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
pub(crate) struct RetryFlake {
    pub test: String,
    pub log: String,
    pub run_url: String,
    pub run_created: Option<chrono::DateTime<chrono::Utc>>,
}

/// cas-e369: a failed job and the step inside it that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FailedJob {
    pub name: String,
    pub step: Option<String>,
}

/// A `ci_completed` reminder filter: `{"sha":"<sha>","workflow":"CI"}`, the
/// workflow being optional. GitHub's `head_sha` filter needs the full SHA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CiCompleted {
    pub sha: String,
    pub workflow: Option<String>,
}

pub(crate) fn parse_ci_completed(filter: &serde_json::Value) -> Result<CiCompleted, String> {
    let field = |name: &str| filter.get(name).and_then(serde_json::Value::as_str).map(str::trim);
    let sha = field("sha")
        .filter(|sha| sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or("ci_completed remind_filter requires `sha`, the full 40-character commit SHA")?;
    Ok(CiCompleted {
        sha: sha.to_ascii_lowercase(),
        workflow: field("workflow").filter(|w| !w.is_empty()).map(str::to_string),
    })
}

/// cas-be96: whether the checkout defines the workflow a `ci_completed`
/// selector names (display name, file path or file name), read from
/// `.github/workflows` with no GitHub call. A numeric ID was bound against
/// GitHub when the reminder was created, so it counts as defined.
pub(crate) fn local_workflow_defined(project: &Path, selector: &str) -> bool {
    if selector.parse::<u64>().is_ok() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(project.join(".github/workflows")) else { return false };
    entries.flatten().any(|entry| {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !(file.ends_with(".yml") || file.ends_with(".yaml")) {
            return false;
        }
        let path = format!(".github/workflows/{file}");
        let name = std::fs::read_to_string(entry.path()).ok().and_then(|text| {
            text.lines().find_map(|line| line.strip_prefix("name:"))
                .map(|name| name.split(" #").next().unwrap_or_default().trim().trim_matches(['"', '\'']).to_string())
        });
        // GitHub names a workflow without `name:` after its file path.
        selector == file || selector == path || name.as_deref().unwrap_or(&path) == selector
    })
}

/// The commit's runs once every one has completed; `None` while any is still
/// queued or running, or before the first run exists. Scheduled runs count
/// only when their workflow is named: they run on the default-branch tip on a
/// timer, and some sit queued for days.
pub(crate) fn ci_completed_runs(
    transport: &impl CiTransport,
    condition: &CiCompleted,
) -> Result<Option<Vec<CiRun>>, CiWatchError> {
    let mut runs: Vec<CiRun> = transport
        .runs_for_sha(&condition.sha)?
        .into_iter()
        .filter(|run| match &condition.workflow {
            Some(workflow) => match workflow.parse::<u64>() {
                Ok(id) => run.workflow_id == Some(id),
                Err(_) => &run.name == workflow, // Existing reminders retain name matching.
            },
            None => run.event != "schedule",
        })
        .collect();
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
    if let (Some(suites), Some(checks)) = (suites, transport.check_runs_for_sha(&condition.sha)?) {
        let suite_of = |check: &serde_json::Value| check.pointer("/check_suite/id").and_then(serde_json::Value::as_u64);
        let ours: Vec<serde_json::Value> = checks
            .into_iter()
            .filter(|check| suite_of(check).is_some_and(|suite| suites.contains(&suite)))
            .collect();
        if crate::mcp::tools::core::workflow::check_runs_still_running(&ours) {
            return Ok(None);
        }
        for run in runs.iter_mut().filter(|run| run.conclusion.as_deref() == Some("cancelled")) {
            let own: Vec<serde_json::Value> =
                ours.iter().filter(|check| suite_of(*check) == run.check_suite_id).cloned().collect();
            if crate::mcp::tools::core::workflow::check_suite_passed(&own) {
                run.conclusion = Some("success".to_string());
            }
        }
    }
    Ok(Some(runs))
}

/// Probe each pending `ci_completed` reminder once; a failed read leaves
/// the row pending for the next poll.
// gate[W-50 watchdog]: ci_completed reminder
pub(crate) fn collect_ci_wakes(
    transport: &impl CiTransport,
    candidates: &[(cas_store::Reminder, CiCompleted)],
) -> Vec<CiWake> {
    let wake = |(reminder, condition): &(cas_store::Reminder, CiCompleted)| {
        match ci_completed_runs(transport, condition) {
            Ok(runs) => runs.map(|runs| CiWake {
                reminder: reminder.clone(),
                condition: condition.clone(),
                runs,
            }),
            Err(error) => {
                tracing::warn!(reminder_id = reminder.id, %error, "ci_completed probe unavailable");
                None
            }
        }
    };
    candidates.iter().filter_map(wake).collect()
}

/// The wake's overall verdict over its completed runs: `success`, `cancelled`
/// when nothing failed but a run was cancelled (cas-ae6a), else `failure`.
pub(crate) fn ci_outcome(runs: &[CiRun]) -> &'static str {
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

/// A `ci_completed` reminder whose runs have all completed.
#[derive(Debug, Clone)]
pub(crate) struct CiWake {
    pub reminder: cas_store::Reminder,
    pub condition: CiCompleted,
    pub runs: Vec<CiRun>,
}

impl CiWake {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "sha": self.condition.sha,
            "workflow": self.condition.workflow,
            "outcome": ci_outcome(&self.runs),
            "runs": self.runs.iter().map(|run| serde_json::json!({
                "id": run.id, "attempt": run.run_attempt,
                "name": run.name, "conclusion": run.conclusion, "url": run.html_url,
                "head_branch": run.head_branch, "head_sha": run.head_sha,
                "status": run.status, "event": run.event,
            })).collect::<Vec<_>>(),
        })
    }


    pub(crate) fn description(&self) -> String {
        let run = |run: &CiRun| {
            let conclusion = run.conclusion.as_deref().unwrap_or("unknown");
            format!("{} {conclusion} {}", run.name, run.html_url)
        };
        let runs: Vec<String> = self.runs.iter().map(run).collect();
        format!("CI completed for {}: {}", &self.condition.sha[..12], runs.join("; "))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CiRun {
    pub id: u64,
    #[serde(default = "first_attempt")]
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

fn first_attempt() -> u64 { 1 }

/// Re-arm on a new GitHub run/attempt, including a rerun that completed
/// between polls. Fired rows are durable observation receipts, not a SHA ban.
pub(crate) fn delivery_ci_rearms(
    root: &Path, session: &str, transport: &impl CiTransport,
) -> Result<Vec<(cas_types::Agent, String, serde_json::Value)>, CiWatchError> {
    let probe = || -> anyhow::Result<Vec<(cas_types::Agent, String, serde_json::Value)>> {
        let mut rearms = Vec::new();
        let tasks = crate::store::open_task_store_local(root)?;
        let reminders = crate::store::open_reminder_store(root)?;
        for task in tasks.list(Some(cas_types::TaskStatus::AwaitingMerge))? {
            let Some(sha) = task.deliverables.factory_branch_anchor.as_deref() else { continue };
            let Some(owner) = crate::factory_delivery_wake::owner(root, &task, "")? else { continue };
            if owner.factory_session.as_deref() != Some(session) { continue; }
            let rows = reminders.list_for_task(&task.id)?;
            let ours = |row: &&cas_store::Reminder| row.owner_id == owner.id
                && row.trigger_event.as_deref() == Some("ci_completed")
                && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true)
                && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha")).and_then(serde_json::Value::as_str) == Some(sha);
            if rows.iter().filter(ours).any(|row| row.status == cas_store::ReminderStatus::Pending) { continue; }
            let Some(fired) = rows.iter().filter(ours).rev()
                .find(|row| row.status == cas_store::ReminderStatus::Fired) else { continue };
            let filter = fired.trigger_filter.as_ref().expect("filtered CI condition");
            let condition = parse_ci_completed(filter).map_err(anyhow::Error::msg)?;
            let runs: Vec<_> = transport.runs_for_sha(sha).map_err(|error| anyhow::anyhow!("{error}"))?.into_iter().filter(|run| {
                condition.workflow.as_ref().is_none_or(|workflow| match workflow.parse::<u64>() {
                    Ok(id) => run.workflow_id == Some(id), Err(_) => run.name == *workflow,
                })
            }).collect();
            let known: BTreeSet<_> = fired.fired_event.as_ref()
                .and_then(|event| event.pointer("/data/runs")).and_then(serde_json::Value::as_array)
                .into_iter().flatten().filter_map(|run| Some((run["id"].as_u64()?, run["attempt"].as_u64()?))).collect();
            let changed = if known.is_empty() {
                runs.iter().any(|run| run.status != "completed")
            } else {
                runs.iter().any(|run| !known.contains(&(run.id, run.run_attempt)))
            };
            if changed {
                rearms.push((owner, task.id, filter.clone()));
            }
        }
        Ok(rearms)
    };
    probe().map_err(|error| CiWatchError::Unavailable(error.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AwaitingMergeDelivery {
    pub task_id: String,
    pub worker: String,
    pub branch: String,
    pub branch_tip: Option<String>,
    pub pr_number: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct DeliveryPullRequest {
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
pub(crate) struct DeliveryMergeCommit {
    pub oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryPrObservation {
    pub task_id: String,
    pub worker: String,
    pub branch: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub merge_commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct MergeQueuePullRequest {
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
pub(crate) struct QueueRemovals {
    pub nodes: Vec<QueueRemoval>,
}

/// GitHub's `RemovedFromMergeQueueEvent`; `reason` is e.g. `checks_timed_out`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct QueueRemoval {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct AutoMergeRequest {
    #[serde(rename = "enabledAt")]
    pub enabled_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct StatusCheckRollup {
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
pub(crate) struct MergeQueueEjection {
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
pub(crate) enum AheadEntry {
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
pub(crate) struct SupervisorPr {
    pub task_id: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MergeQueuePoll {
    /// Reuse the bounded poll's actual PR records for read-only peer awareness.
    pub observed_prs: Vec<crate::cloud::peers_detail::PeerPr>,
    pub queued_prs: BTreeSet<u64>,
    pub ejections: Vec<MergeQueueEjection>,
    pub auto_merge_prs: BTreeSet<u64>,
    pub pr_lane_failures: Vec<PrLaneFailure>,
    /// cas-73fa: queue exits with no failed run, held for one confirming
    /// poll. A PR GitHub is merging can look dequeued for one poll.
    pub held_exits: BTreeSet<u64>,
}

/// A durable condition encoded in an event reminder's JSON filter. The
/// commit form is preferred for branch containment because a merge queue may
/// delete the source branch after landing; callers may still use a branch ref
/// in `commit` when that ref is intentionally retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExternalWakeCondition {
    BranchContained {
        commit: String,
        target_branch: String,
    },
    TagExists { tag: String },
}

/// The ref and commit that an external condition actually compared. Keeping
/// this separate from the user-supplied filter makes the fired reminder
/// explain which remote state caused the wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalWakeObservation {
    pub(crate) compared_ref: String,
    pub(crate) compared_sha: String,
    pub(crate) landed_sha: Option<String>,
}

impl ExternalWakeCondition {
    /// The remote read this condition depends on. Conditions sharing a key
    /// share one fetch or `ls-remote` per scan (GH #1208).
    pub(crate) fn probe_key(&self) -> ExternalProbeKey {
        match self {
            Self::BranchContained { target_branch, .. } => {
                ExternalProbeKey::Branch(target_branch.clone())
            }
            Self::TagExists { tag } => ExternalProbeKey::Tag(tag.clone()),
        }
    }

    pub(crate) fn event_type(&self) -> &'static str {
        match self {
            Self::BranchContained { .. } => EXTERNAL_BRANCH_CONTAINED_EVENT,
            Self::TagExists { .. } => EXTERNAL_TAG_EXISTS_EVENT,
        }
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        match self {
            Self::BranchContained {
                commit,
                target_branch,
            } => serde_json::json!({
                "commit": commit,
                "target_branch": target_branch,
            }),
            Self::TagExists { tag } => serde_json::json!({"tag": tag}),
        }
    }



    pub(crate) fn description_with_observation(
        &self,
        observation: &ExternalWakeObservation,
    ) -> String {
        match self {
            Self::BranchContained { commit, .. } => format!(
                "external condition satisfied: commit {commit} is contained in {}@{}",
                observation.compared_ref, observation.compared_sha
            ),
            Self::TagExists { tag } => format!(
                "external condition satisfied: tag {tag} exists at {}@{}",
                observation.compared_ref, observation.compared_sha
            ),
        }
    }
}

/// GH #1208: `target_branch` names a branch on origin. A remote-tracking
/// spelling (`origin/staging`, `refs/remotes/origin/staging`) or a full branch
/// ref (`refs/heads/staging`) becomes the bare branch name. Unnormalised, it
/// fetched `+refs/heads/origin/staging`, which fails on every probe, so the
/// reminder could never fire. One prefix is stripped; an empty result is the
/// caller's to reject.
pub(crate) fn normalize_external_target_branch(target: &str) -> &str {
    let target = target.trim();
    ["refs/remotes/origin/", "refs/heads/", "origin/"]
        .iter()
        .find_map(|prefix| target.strip_prefix(prefix))
        .unwrap_or(target)
}

/// Select the first usable alias, shared by reminder creation and execution.
/// A present but empty or malformed preferred key must not hide a valid alias.
pub(crate) fn external_filter_string(
    filter: &serde_json::Value,
    names: &[&str],
) -> Option<String> {
    let object = filter.as_object()?;
    names.iter().find_map(|name| {
        object
            .get(*name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace))
            .map(str::to_string)
    })
}

/// Parse the stable JSON contract accepted by `coordination.remind` for an
/// external condition. Keep this strict so a typo remains pending and visible
/// rather than silently becoming an always-true wake.
pub(crate) fn parse_external_wake_condition(
    event_type: &str,
    filter: &serde_json::Value,
) -> Result<ExternalWakeCondition, String> {
    filter
        .as_object()
        .ok_or_else(|| "external remind_filter must be a JSON object".to_string())?;
    let string_field = |name: &str| {
        external_filter_string(filter, &[name])
            .ok_or_else(|| format!("external remind_filter requires non-empty string field {name:?}"))
    };

    match event_type {
        EXTERNAL_BRANCH_CONTAINED_EVENT => {
            // `sha` names the commit for ci_completed and branch containment.
            let commit = external_filter_string(filter, &["commit", "branch_tip", "branch", "sha"])
                .ok_or_else(|| {
                    "branch_contained_in remind_filter requires string field `commit` (or `branch_tip`/`branch`/`sha`)".to_string()
                })?;
            let target_branch = external_filter_string(filter, &["target_branch", "target"])
                .ok_or_else(|| {
                    "branch_contained_in remind_filter requires string field `target_branch`".to_string()
                })?;
            let target_branch = normalize_external_target_branch(&target_branch).to_string();
            if target_branch.is_empty() {
                return Err(
                    "branch_contained_in target_branch must name a branch on origin".to_string(),
                );
            }
            if commit.starts_with('-') || target_branch.starts_with('-') {
                return Err("external git refs may not start with '-'".to_string());
            }
            Ok(ExternalWakeCondition::BranchContained {
                commit,
                target_branch,
            })
        }
        EXTERNAL_TAG_EXISTS_EVENT => {
            let tag = string_field("tag")?;
            if tag.starts_with('-') || tag.ends_with('/') {
                return Err("external tag must be a valid git ref name".to_string());
            }
            Ok(ExternalWakeCondition::TagExists { tag })
        }
        _ => Err(format!("unsupported external reminder event: {event_type}")),
    }
}

/// Evaluate one external condition using bounded git reads. Branch containment
/// refreshes the named origin branch, and tag existence queries origin directly,
/// so local refs cannot satisfy a reminder for unpublished state.
/// A normal non-zero git status means the condition is false (for example the
/// target branch or tag is not present yet); process failures/timeouts are
/// surfaced so the daemon can retain the pending row and retry on a later
/// cadence.
#[cfg(test)]
pub(crate) fn external_wake_condition_satisfied(
    project: &Path,
    condition: &ExternalWakeCondition,
) -> Result<bool, CiWatchError> {
    Ok(external_wake_condition_observation(project, condition)?.is_some())
}

/// Evaluate an external condition and return the exact ref/SHA that was
/// compared when it is satisfied. For branch conditions, the fetch is forced
/// into `refs/remotes/origin/<target>`; for tags, the remote is queried without
/// updating local refs. Failures return false without consulting local state.
#[cfg(test)]
pub(crate) fn external_wake_condition_observation(
    project: &Path,
    condition: &ExternalWakeCondition,
) -> Result<Option<ExternalWakeObservation>, CiWatchError> {
    ExternalWakeProbe::new(|args: &[String]| run_external_git_command(project, args))
        .observe(condition)
}

/// The remote read an external condition depends on: one origin branch or one
/// origin tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ExternalProbeKey {
    Branch(String),
    Tag(String),
}

impl std::fmt::Display for ExternalProbeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Branch(branch) => write!(f, "origin branch {branch}"),
            Self::Tag(tag) => write!(f, "origin tag {tag}"),
        }
    }
}

/// The parts of one bounded git invocation an external probe reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalGitOutput {
    pub(crate) success: bool,
    pub(crate) stdout: String,
}

/// What one scan learned about a remote ref.
#[derive(Debug, Clone)]
enum RemoteRead {
    /// The ref exists on origin at this commit or tag object.
    Tip(String),
    /// Origin answered and the ref is absent, or its name is invalid.
    Absent,
    /// The fetch or `ls-remote` exited non-zero, for example a missing
    /// remote branch or an unreachable origin.
    Unreachable,
    /// git timed out or could not run.
    Unavailable(CiWatchError),
}

impl RemoteRead {
    fn failed(&self) -> bool {
        matches!(self, Self::Unreachable | Self::Unavailable(_))
    }
}

/// One scan's view of origin (GH #1208). Each remote branch is fetched, and
/// each tag listed, at most once per probe however many reminders name it;
/// the per-reminder work after that is local (`rev-parse`, `merge-base`).
/// `run` executes one bounded git command in the project, so tests can count
/// and fail the network calls.
pub(crate) struct ExternalWakeProbe<R> {
    run: R,
    reads: BTreeMap<ExternalProbeKey, RemoteRead>,
}

impl<R> ExternalWakeProbe<R>
where
    R: FnMut(&[String]) -> Result<ExternalGitOutput, CiWatchError>,
{
    pub(crate) fn new(run: R) -> Self {
        Self {
            run,
            reads: BTreeMap::new(),
        }
    }

    fn git(&mut self, args: &[&str]) -> Result<ExternalGitOutput, CiWatchError> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        (self.run)(&args)
    }

    fn resolve_commit(&mut self, revision: &str) -> Result<Option<String>, CiWatchError> {
        let output = self.git(&["rev-parse", "--verify", "--quiet", &format!("{revision}^{{commit}}")])?;
        let sha = output.stdout.trim();
        Ok((output.success && !sha.is_empty()).then(|| sha.to_string()))
    }

    fn read_branch(&mut self, target_branch: &str) -> RemoteRead {
        match self.git(&["check-ref-format", "--branch", target_branch]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Absent,
            Ok(_) => {}
        }
        let target_ref = format!("refs/remotes/origin/{target_branch}");
        // Never fall back to an existing remote-tracking ref if the refresh
        // fails: that ref may be exactly the stale state that caused a false
        // positive such as reminder #1179.
        let refspec = format!("+refs/heads/{target_branch}:{target_ref}");
        match self.git(&["fetch", "--no-tags", "origin", &refspec]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Unreachable,
            Ok(_) => {}
        }
        match self.resolve_commit(&target_ref) {
            Err(error) => RemoteRead::Unavailable(error),
            Ok(None) => RemoteRead::Absent,
            Ok(Some(sha)) => RemoteRead::Tip(sha),
        }
    }

    fn read_tag(&mut self, tag: &str) -> RemoteRead {
        let tag_ref = format!("refs/tags/{tag}");
        let output = match self.git(&["ls-remote", "--tags", "--refs", "origin", &tag_ref]) {
            Err(error) => return RemoteRead::Unavailable(error),
            Ok(output) if !output.success => return RemoteRead::Unreachable,
            Ok(output) => output,
        };
        // ls-remote patterns can match suffixes and globs. Accept only the
        // exact ref requested, including for annotated tags.
        output
            .stdout
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find_map(|(sha, remote_ref)| {
                (remote_ref == tag_ref && !sha.is_empty()).then(|| sha.to_string())
            })
            .map_or(RemoteRead::Absent, RemoteRead::Tip)
    }

    fn remote_read(&mut self, key: &ExternalProbeKey) -> RemoteRead {
        if let Some(read) = self.reads.get(key) {
            return read.clone();
        }
        let read = match key {
            ExternalProbeKey::Branch(branch) => self.read_branch(branch),
            ExternalProbeKey::Tag(tag) => self.read_tag(tag),
        };
        self.reads.insert(key.clone(), read.clone());
        read
    }

    /// Evaluate one condition against this scan's view of origin. A normal
    /// non-zero git status means the condition is false (for example the
    /// target branch or tag is not present yet); timeouts and spawn failures
    /// are returned so the caller retains the pending row.
    pub(crate) fn observe(
        &mut self,
        condition: &ExternalWakeCondition,
    ) -> Result<Option<ExternalWakeObservation>, CiWatchError> {
        let compared_sha = match self.remote_read(&condition.probe_key()) {
            RemoteRead::Tip(sha) => sha,
            RemoteRead::Absent | RemoteRead::Unreachable => return Ok(None),
            RemoteRead::Unavailable(error) => return Err(error),
        };
        match condition {
            ExternalWakeCondition::BranchContained {
                commit,
                target_branch,
            } => {
                let Some(commit_sha) = self.resolve_commit(commit)? else {
                    return Ok(None);
                };
                let contained = self
                    .git(&["merge-base", "--is-ancestor", &commit_sha, &compared_sha])?
                    .success;
                Ok(contained.then(|| ExternalWakeObservation {
                    compared_ref: format!("refs/remotes/origin/{target_branch}"),
                    compared_sha,
                    landed_sha: None,
                }))
            }
            ExternalWakeCondition::TagExists { tag } => Ok(Some(ExternalWakeObservation {
                compared_ref: format!("refs/tags/{tag}"),
                compared_sha,
                landed_sha: None,
            })),
        }
    }

    /// First appearance of a delivery on the target's first-parent history,
    /// rather than a later target tip observed by the completion scan.
    pub(crate) fn delivery_landing(&mut self, commit: &str, target: &str) -> Result<String, CiWatchError> {
        let source = self.resolve_commit(commit)?.ok_or_else(|| CiWatchError::Unavailable("delivery commit unavailable".into()))?;
        if source == target { return Ok(source); }
        let output = self.git(&["rev-list", "--first-parent", "--reverse",
            "--ancestry-path", &format!("{source}..{target}")])?;
        let candidate = output.stdout.lines().next().filter(|_| output.success)
            .ok_or_else(|| CiWatchError::Unavailable("delivery landing unavailable".into()))?.trim().to_string();
        if self.resolve_commit(&format!("{candidate}^1"))?.as_deref() == Some(source.as_str()) {
            Ok(source)
        } else { Ok(candidate) }
    }

    /// Each remote read this probe made, and whether it failed (a fetch or
    /// `ls-remote` that exited non-zero, timed out or could not run).
    pub(crate) fn read_outcomes(&self) -> Vec<(ExternalProbeKey, bool)> {
        self.reads
            .iter()
            .map(|(key, read)| (key.clone(), read.failed()))
            .collect()
    }
}

/// Run one bounded git command for an external reminder probe.
pub(crate) fn run_external_git_command(
    project: &Path,
    args: &[String],
) -> Result<ExternalGitOutput, CiWatchError> {
    // Reported when it runs on a daemon lane (cas-4491f): the reminder tests
    // count these instead of timing the pass.
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Command,
        "git external reminder probe",
    );
    let mut command = Command::new("git");
    command.args(args).current_dir(project);
    run_command(
        &mut command,
        Deadline::after(EXTERNAL_GIT_TIMEOUT),
        EXTERNAL_GIT_TIMEOUT,
    )
    .map(|output| ExternalGitOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
    .map_err(|error| {
        CiWatchError::Unavailable(match error {
            crate::bounded_process::BoundedCommandError::TimedOut => {
                "git external reminder probe timed out".to_string()
            }
            crate::bounded_process::BoundedCommandError::Io => {
                "git is unavailable for external reminder probe".to_string()
            }
        })
    })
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
pub(crate) enum WorkflowSelection {
    Resolved(u64),
    Unknown,
    /// Several workflows match and the commit's runs do not single one out:
    /// `(workflow id, file path)` per candidate.
    Ambiguous(Vec<(u64, String)>),
}

/// Real, bounded `gh` transport.  The watcher intentionally uses the CLI so
/// it inherits the operator's normal `gh auth`/token setup without persisting
/// credentials in Cassy.
pub(crate) struct GhCiTransport {
    repo: String,
    cwd: PathBuf,
    gh_binary: PathBuf,
    /// cas-c24e: one completed-runs read per poll; two collectors share it.
    completed: std::sync::OnceLock<Vec<CiRun>>,
    /// cas-0bc1: the newest runs of every status, one read per poll; every
    /// commit looks itself up here instead of asking GitHub by sha.
    recent: std::sync::OnceLock<Vec<CiRun>>,
}

impl GhCiTransport {
    pub(crate) fn from_project(project: &Path) -> Result<Self, CiWatchError> {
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
    pub(crate) fn resolve_workflow(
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
        let mut command = Command::new(&self.gh_binary);
        command.args(args).current_dir(&self.cwd);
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
            &format!("run-artifacts {} {run_id}", self.repo),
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
                &format!("lane-impact-{}-{}", self.repo, artifact.id), Duration::from_secs(86400),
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
        let repo = crate::cli::integrate::github::RepoRef::from_owner_slash_repo(&self.repo)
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
            &format!("merge-queue-{}", self.repo),
            if fresh { Duration::ZERO } else { MERGE_QUEUE_PROBE_TTL },
            || self.gh_bytes(&args),
        )?;
        let response: MergeQueueGraphqlResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid merge-queue JSON: {e}")))?;
        Ok(response.data.repository.pull_requests.nodes)
    }

    /// cas-dab7: put a PR back in the merge queue at exactly `head`, as
    /// delivery arms it.
    pub(crate) fn requeue(&self, pr: u64, head: &str) -> Result<(), CiWatchError> {
        let args = ["pr", "merge", &pr.to_string(), "--repo", &self.repo, "--auto", "--merge", "--match-head-commit", head];
        self.gh_bytes(&args.map(str::to_string)).map(drop)
    }

    #[track_caller]
    fn gh_text(&self, args: &[String]) -> Result<String, CiWatchError> {
        let mut command = Command::new(&self.gh_binary);
        command.args(args).current_dir(&self.cwd);
        let output = run_command(
            &mut command,
            Deadline::after(GH_CALL_TIMEOUT),
            GH_CALL_TIMEOUT,
        )
        .map_err(|_| CiWatchError::Unavailable("gh log lookup unavailable".to_string()))?;
        if !output.status.success() {
            return Ok(String::new()); // Test extraction is optional.
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

/// How long the run list of a commit the newest runs do not cover is reused
/// while the newest runs show the same runs of it (cas-0bc1). A finished commit
/// changes only by a rerun of an old run, which the newest runs cannot show; 30
/// minutes bounds that miss at 2 requests an hour per commit.
const OUTSIDE_LISTING_RUNS_TTL: Duration = Duration::from_secs(1800);

/// The runs read in one request. A shorter answer holds every run of the repo.
const RUNS_PAGE: usize = 100;

/// Whether the newest runs hold every run of the commit. They hold every run
/// newer than their oldest, so a commit is covered once its first run, the push
/// or merge group that created it, is among them; a commit with no listed run,
/// or only later ones (a schedule or a dispatch), may have older runs left out.
fn listing_covers(recent: &[CiRun], listed: &[CiRun]) -> bool {
    recent.len() < RUNS_PAGE
        || listed
            .iter()
            .min_by_key(|run| run.id)
            .is_some_and(|first| matches!(first.event.as_str(), "push" | "merge_group"))
}

/// The runs of one commit by id, attempt and status, so a new run, a rerun or
/// a finished run changes it.
fn runs_signature(runs: &[CiRun]) -> String {
    let mut parts: Vec<String> =
        runs.iter().map(|run| format!("{}:{}:{}", run.id, run.run_attempt, run.status)).collect();
    parts.sort();
    parts.join(",")
}

/// A commit whose runs changed since this daemon last looked has new checks,
/// so its shared check-runs answer is dropped (cas-0bc1).
fn note_runs_signature(repo: &str, sha: &str, signature: &str) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = seen
        .get_or_insert_with(Default::default)
        .insert(format!("{repo} {sha}"), signature.to_string());
    if previous.is_some_and(|previous| previous != signature) {
        crate::gh_budget::invalidate(&crate::gh_budget::check_runs_key(repo, sha));
    }
}

/// How long every daemon on the machine shares one repo's newest runs
/// (cas-2c0b8): under the 30 s wake cadence, so each poll reads fresh runs and
/// several daemons watching one repo read GitHub once between them.
const RECENT_RUNS_TTL: Duration = Duration::from_secs(25);

fn recent_runs_key(repo: &str) -> String {
    format!("recent-runs {repo}")
}

/// How long a failed run's jobs, log and artifact list are shared (cas-0bc1):
/// they change only by a rerun, and a red run was re-read on every poll.
const RUN_EVIDENCE_TTL: Duration = Duration::from_secs(600);

impl GhCiTransport {
    fn run_jobs(&self, run_id: u64) -> Result<JobsResponse, CiWatchError> {
        let bytes = crate::gh_budget::shared_read(
            &format!("run-jobs {} {run_id}", self.repo),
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

    fn recent_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        if let Some(runs) = self.recent.get() {
            return Ok(runs.clone());
        }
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
        let bytes = crate::gh_budget::conditional_read_by(&recent_runs_key(&self.repo), |_| RECENT_RUNS_TTL, |etag| {
            self.gh_conditional(&args, etag)
        })?;
        let response: RunsResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        let _ = self.recent.set(response.workflow_runs.clone());
        Ok(response.workflow_runs)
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
        let runs: Vec<CiRun> = self.recent_runs()?.into_iter()
            .filter(|run| run.status == "completed").collect();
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
            &format!("branch-tip {} {branch}", self.repo),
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
            &format!("failed-log {} {run_id}", self.repo),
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

    /// Every run of the commit. The newest runs answer it when a run is still
    /// going (all a pending `ci_completed` reminder waits on) or when they hold
    /// every run of the commit. Only a commit they cut off is read by its own
    /// request, and re-read when its newest runs changed or 30 minutes passed:
    /// at most 2 requests an hour for a parked delivery, not one a poll
    /// (cas-0bc1: 4,319 core calls an hour exhausted the quota).
    fn runs_for_sha(&self, sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
        let recent = self.recent_runs()?;
        let listed: Vec<CiRun> = recent.iter().filter(|run| run.head_sha == sha).cloned().collect();
        let signature = runs_signature(&listed);
        note_runs_signature(&self.repo, sha, &signature);
        if listed.iter().any(|run| run.status != "completed") || listing_covers(&recent, &listed) {
            return Ok(listed);
        }
        let key = format!("runs {} {sha}", self.repo);
        let fresh = |cached: &[u8]| {
            let same = serde_json::from_slice::<serde_json::Value>(cached)
                .is_ok_and(|entry| entry["signature"] == signature.as_str());
            if same { crate::gh_budget::jittered(OUTSIDE_LISTING_RUNS_TTL, &key) } else { Duration::ZERO }
        };
        let bytes = crate::gh_budget::shared_read_by(&key, fresh, || {
            let answer = self.gh_bytes(&[
                "api".to_string(),
                "-X".to_string(),
                "GET".to_string(),
                format!("repos/{}/actions/runs", self.repo),
                "-f".to_string(),
                format!("head_sha={sha}"),
                "-f".to_string(),
                "per_page=100".to_string(),
            ])?;
            let response: serde_json::Value = serde_json::from_slice(&answer)
                .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
            Ok(serde_json::json!({"signature": signature, "response": response}).to_string().into_bytes())
        })?;
        let entry: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))?;
        serde_json::from_value::<RunsResponse>(entry["response"].clone())
            .map(|response| response.workflow_runs)
            .map_err(|e| CiWatchError::Malformed(format!("invalid GitHub Actions JSON: {e}")))
    }

    fn check_runs_for_sha(
        &self,
        sha: &str,
    ) -> Result<Option<Vec<serde_json::Value>>, CiWatchError> {
        // cas-0bc1: one answer per commit for every reader on the machine.
        let bytes = crate::gh_budget::conditional_read_by(
            &crate::gh_budget::check_runs_key(&self.repo, sha),
            crate::gh_budget::check_runs_ttl,
            |etag| {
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
        Ok(pending_queue_run(&self.recent_runs()?, pr_number))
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
        let repo = crate::cli::integrate::github::RepoRef::from_owner_slash_repo(&self.repo)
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
            let answer: serde_json::Value = self.gh_json(&args)?;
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
pub(crate) const JOB_TIMEOUT: &str = "exceeded the maximum execution time";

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

/// Match each parked delivery to its PR and retain the merge commit when the
/// PR has landed. The task's recorded PR number wins after discovery; before
/// discovery, the branch tip anchor prevents an older PR on a reused factory
/// branch from being attributed to the current task.
pub(crate) fn collect_delivery_pr_observations(
    transport: &dyn CiTransport,
    deliveries: &[AwaitingMergeDelivery],
) -> Result<Vec<DeliveryPrObservation>, CiWatchError> {
    let mut observations = Vec::new();
    let branches: BTreeSet<&str> = deliveries.iter().map(|delivery| delivery.branch.as_str()).collect();
    let pulls = transport.delivery_pull_requests_batch(&branches.into_iter().collect::<Vec<_>>())?;
    for delivery in deliveries {
        let candidate = pulls
            .get(&delivery.branch)
            .into_iter()
            .flatten()
            .filter(|pull| pull.head_branch == delivery.branch)
            .filter(|pull| {
                if let Some(number) = delivery.pr_number {
                    number == pull.number
                } else {
                    delivery
                        .branch_tip
                        .as_deref()
                        .is_none_or(|tip| tip == pull.head_sha)
                }
            })
            .max_by_key(|pull| pull.number)
            .cloned();
        let Some(pull) = candidate else {
            continue;
        };
        let merged = pull.merged_at.is_some() || pull.state.eq_ignore_ascii_case("MERGED");
        observations.push(DeliveryPrObservation {
            task_id: delivery.task_id.clone(),
            worker: delivery.worker.clone(),
            branch: delivery.branch.clone(),
            pr_number: pull.number,
            head_sha: pull.head_sha,
            merge_commit: merged
                .then(|| pull.merge_commit)
                .flatten()
                .map(|commit| commit.oid),
        });
    }
    Ok(observations)
}

/// The queue snapshot is intentionally small: one GraphQL open-PR listing and
/// the existing completed-runs listing per minute. A delivery is ejected when
/// its open PR leaves a previously-observed queue, or when a failed
/// `merge_group` run proves that ejection after a daemon restart.
#[cfg(test)]
pub(crate) fn collect_merge_queue_ejections(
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

#[cfg(test)]
pub(crate) fn collect_merge_queue_ejections_with_arm_state(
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
pub(crate) struct GithubPoll {
    pub failures: Vec<CiFailure>,
    pub queue_poll: MergeQueuePoll,
    /// Each ejection with its failing job and whether the entry ahead of it
    /// may be the cause (cas-25ce/cas-f2ea).
    pub ejections: Vec<(MergeQueueEjection, Option<String>, bool)>,
    pub delivery_pr_observations: Vec<DeliveryPrObservation>,
    pub ci_wakes: (Vec<CiWake>, bool),
    pub ci_rearms: Vec<(cas_types::Agent, String, serde_json::Value)>,
    /// cas-503b: tests that passed only on a merge-queue retry, from runs
    /// this watcher reads for the first time.
    pub retry_flakes: Vec<RetryFlake>,
    /// The completed-run listing the poll already read, for the
    /// deterministic-red check on shared branches.
    pub completed_runs: Vec<CiRun>,
}

/// cas-c24e: the daemon's poll and `cas factory ci-watch-dry-run` share this
/// read, so the dry run spends exactly what one daemon poll spends.
pub(crate) fn read_github(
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
    let transport = GhCiTransport::from_project(project)?;
    let ci_rearms = delivery_ci_rearms(cas_dir, session_name, &transport)?;
    let candidates = super::queue_and_events::ci_completed_candidates(cas_dir, session_name);
    let ci_wakes = (collect_ci_wakes(&transport, &candidates), !candidates.is_empty() || !ci_rearms.is_empty());
    // Train deliveries have lane CI even when their target is not main.
    // Keep their exact parked branch/anchor separate from the PR-only list.
    let tasks = crate::store::open_task_store_cached(cas_dir).ok();
    let lanes = tasks.as_ref().and_then(|store| store.list(Some(cas_types::TaskStatus::AwaitingMerge)).ok())
        .unwrap_or_default();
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
    let failures = mark_merged_failures(project, collect_failures(&transport, &watched)?);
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
                        && current.deliverables.parked_branch == task.deliverables.parked_branch
                        && current.deliverables.factory_branch_anchor == task.deliverables.factory_branch_anchor)
                {
                    crate::mcp::tools::core::task::repair_class::record_failing_tests(cas_dir, &task.id, &names);
                }
            },
            Err(error) => tracing::debug!(run = failure.run_id, %error, "lane class-audit evidence unavailable"),
        }
    }
    // Parked branches augment evidence collection, not the caller's relay scope.
    let failures = failures.into_iter().filter(|failure| watched_branches.contains(&failure.branch)).collect();
    let mut queue_poll = collect_tracked_merge_queue_ejections(
        &transport,
        &deliveries,
        &supervisor_prs,
        previously_queued,
        previously_armed,
        previously_held,
    )?;
    // cas-fd0a: name each ejection's failing job for the wake.
    let ejections = std::mem::take(&mut queue_poll.ejections)
        .into_iter()
        .map(|mut ejection| {
            let job = lookups.failing_job(&transport, ejection.failed_run_id);
            // cas-bc25: keep the failing tests as data, so the repair verdict must name their class.
            crate::mcp::tools::core::task::repair_class::record_failing_tests(
                cas_dir, &ejection.task_id, &lookups.failing_test_names(ejection.failed_run_id));
            let group_mate = lookups.ahead_may_be_cause(&transport, ejection.failed_run_id, ejection.ahead);
            ejection.infra_cause = lookups.infra_cause(&transport, &ejection);
            (ejection, job, group_mate)
        })
        .collect();
    let delivery_pr_observations = collect_delivery_pr_observations(&transport, &deliveries)?;
    let retry_flakes = lookups.retry_flakes(&transport);
    // Settle outstanding promises from the poll's existing completed-run read.
    // Job timestamps are fetched only for a matching unsettled promise.
    let mut pending=crate::quality_ledger::estimates::pending_pipeline_subjects(cas_dir);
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
pub(crate) fn collect_tracked_merge_queue_ejections(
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
    poll.observed_prs = pulls.iter().map(|pr| crate::cloud::peers_detail::PeerPr {
        url: pr.url.clone(),
        head_sha: pr.head_sha.clone(),
        branch: pr.head_branch.clone(),
        number: pr.number,
        state: "OPEN".into(),
        in_merge_queue: pr.is_in_merge_queue,
    }).collect();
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
pub(crate) fn collect_pr_lane_failures(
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
pub(crate) fn collect_failures(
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
pub(crate) fn mark_merged_failures(project: &Path, mut failures: Vec<CiFailure>) -> Vec<CiFailure> {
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
pub(crate) fn first_failing_test(log: &str) -> Option<String> {
    failing_tests(log).next()
}

/// Every failing test in log order, each once (cas-25ce). cas-503b: a test
/// that passed on its retry printed its first failure too; it is not one.
pub(crate) fn failing_tests(log: &str) -> impl Iterator<Item = String> + '_ {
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
pub(crate) fn log_text(line: &str) -> String {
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

pub(crate) fn relay_body(failure: &CiFailure) -> String {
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
pub(crate) fn emit_failure(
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

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::SqlitePromptQueueStore;
    use std::cell::Cell;

    struct FakeTransport {
        runs: Vec<CiRun>,
        pulls: Vec<MergeQueuePullRequest>,
        delivery_pulls: Vec<DeliveryPullRequest>,
        job: String,
        log: Option<String>,
        calls: Cell<u8>,
    }

    impl CiTransport for FakeTransport {
        fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
            Ok(self.runs.clone())
        }
        fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            self.calls.set(self.calls.get() + 1);
            Ok(Some(self.job.clone()))
        }
        fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            Ok(self.log.clone())
        }
        fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
            Ok(self.pulls.clone())
        }
        fn delivery_pull_requests(
            &self,
            _: &str,
        ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
            Ok(self.delivery_pulls.clone())
        }
        fn runs_for_sha(&self, sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
            Ok(self.runs.iter().filter(|run| run.head_sha == sha).cloned().collect())
        }
        fn pending_merge_group_run(&self, pr_number: u64) -> Result<Option<u64>, CiWatchError> {
            Ok(pending_queue_run(&self.runs, pr_number))
        }
    }

    #[test]
    fn cas_cd42_reuses_actual_poll_records_without_inventing_missing_pr_urls() {
        let mut unknown_url = pull(42, "epic/release", true, "2026-10-16T12:00:00Z");
        unknown_url.url = None;
        let transport = FakeTransport {
            runs: Vec::new(), pulls: vec![unknown_url], delivery_pulls: Vec::new(),
            job: "unused".into(), log: None, calls: Cell::new(0),
        };
        let poll = collect_tracked_merge_queue_ejections(
            &transport, &[], &[], &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new(),
        ).unwrap();
        assert_eq!(poll.observed_prs.len(), 1);
        assert_eq!(poll.observed_prs[0].head_sha, "deadbeef");
        assert!(poll.observed_prs[0].in_merge_queue);
        assert!(poll.observed_prs[0].url.is_none());
        assert_eq!(transport.calls.get(), 0, "inventory must not add detail lookups");
    }

    /// cas-0f05: GitHub's runs for fba7a3365 (push, merge_group and
    /// scheduled), recorded 2026-10-14 and trimmed to the fields read.
    const FIXTURE_SHA: &str = "fba7a3365eb0cb6403be9d708e8f03151fc42054";

    /// The recorded runs, with the push `CI` run set to `status`/`conclusion`.
    fn recorded_runs(status: &str, conclusion: Option<&str>) -> FakeTransport {
        let page: RunsResponse =
            serde_json::from_str(include_str!("fixtures/ci-runs-fba7a336.json")).unwrap();
        let mut runs = page.workflow_runs;
        for run in runs.iter_mut().filter(|run| run.name == "CI" && run.event == "push") {
            run.status = status.to_string();
            run.conclusion = conclusion.map(str::to_string);
        }
        FakeTransport {
            runs,
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        }
    }

    fn ci_completed(workflow: Option<&str>) -> CiCompleted {
        parse_ci_completed(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": workflow})).unwrap()
    }

    #[test]
    fn ci_completed_is_pending_until_every_run_completes() {
        let running = recorded_runs("in_progress", None);
        assert!(ci_completed_runs(&running, &ci_completed(None)).unwrap().is_none());
        assert!(ci_completed_runs(&running, &ci_completed(Some("CI"))).unwrap().is_none());
        // No runs yet for a just-pushed commit: pending, not vacuously done.
        let other = CiCompleted { sha: "0".repeat(40), workflow: None };
        assert!(ci_completed_runs(&running, &other).unwrap().is_none());

        let done = recorded_runs("completed", Some("success"));
        let runs = ci_completed_runs(&done, &ci_completed(None))
            .unwrap()
            .expect("all recorded runs completed");
        assert!(runs.iter().all(|run| run.event != "schedule"));
        assert!(runs.iter().any(|run| run.event == "merge_group"));
    }

    #[test]
    fn same_sha_rerun_arms_a_new_completion_once_cas_f16b() {
        use super::super::queue_and_events::{self, ReminderTriggerContext};
        let env = crate::test_support::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
        std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let mut owner = cas_types::Agent::new_with_role("rerun-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.factory_session = Some("rerun-session".into());
        crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
        let mut task = cas_types::Task::new("cas-f16b-rerun".into(), "CI retry".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(owner.id.clone());
        task.deliverables.factory_branch_anchor = Some(FIXTURE_SHA.into());
        task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
        crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
        crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let records = crate::store::open_supervisor_queue_store(&root).unwrap();
        let names = std::collections::HashMap::from([(owner.id.clone(), owner.name.clone())]);
        let fire = |transport: &FakeTransport| {
            let candidates = queue_and_events::ci_completed_candidates(&root, "rerun-session");
            let wakes = collect_ci_wakes(transport, &candidates);
            assert_eq!(wakes.len(), 1);
            for _ in 0..2 {
                let wake = &wakes[0];
                queue_and_events::fire_reminder(&wake.reminder, &reminders, &Some(records.clone()), &Some(prompts.clone()),
                    "rerun-session", "supervisor", &names, Some(&ReminderTriggerContext::ci(wake)), &root);
            }
        };
        let mut transport = recorded_runs("completed", Some("success"));
        // The fixture also has a default-branch push at the same SHA.
        transport.runs.retain(|run| run.id == 38603274883);
        assert_eq!(transport.runs.len(), 1);
        fire(&transport);
        reminders.create_with_scope(&owner.id, None, "unrelated workflow", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": "Release"})),
            0, Some("rerun-session"), None, true, Some(&task.id)).unwrap();
        for (attempt, status) in [(2, "in_progress"), (3, "completed")] {
            assert!(delivery_ci_rearms(&root, "rerun-session", &transport).unwrap().is_empty());
            transport.runs[0].run_attempt = attempt;
            transport.runs[0].status = status.into();
            let rearms = delivery_ci_rearms(&root, "rerun-session", &transport).unwrap();
            assert_eq!(rearms.len(), 1);
            if attempt == 2 {
                crate::factory_ci_retry::arm(&root, &crate::factory_ci_retry::Retry {
                    task: task.id.clone(), worktree: "worker".into(), branch: "factory/worker".into(),
                    sha: FIXTURE_SHA.into(), ci_sha: FIXTURE_SHA.into(), target: "main".into(),
                    repo: project.clone(), supervisor: owner.id.clone(), session: "rerun-session".into(),
                    force: false, allow_trunk: false, cleanup: None, armed_at: Some(chrono::Utc::now()), ci_rerun: Vec::new(), fast_lane: false, gate_hold: None, unparked: None,
                }).unwrap();
            }
            for _ in 0..2 {
                let (supervisor, id, filter) = &rearms[0];
                crate::factory_delivery_wake::arm_event(&root, supervisor, id, "ci_completed", filter, true).unwrap();
            }
            assert!(delivery_ci_rearms(&root, "rerun-session", &transport).unwrap().is_empty());
            if status == "in_progress" {
                let candidates = queue_and_events::ci_completed_candidates(&root, "rerun-session");
                assert!(collect_ci_wakes(&transport, &candidates).is_empty());
            }
            transport.runs[0].status = "completed".into();
            fire(&transport);
        }
        let history = reminders.list_for_task(&task.id).unwrap();
        let fired: Vec<_> = history.iter().filter(|row| row.status == cas_store::ReminderStatus::Fired).collect();
        assert_eq!(fired.len(), 3);
        assert_eq!(fired.iter().map(|row| row.fired_event.as_ref().unwrap()["data"]["runs"][0]["attempt"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(prompts.peek_all(20).unwrap().len(), 3);
    }

    #[test]
    fn replaced_delivery_ci_watch_ends_but_explicit_reminder_stays_cas_33fb() {
        use super::super::queue_and_events;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
        std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let mut owner = cas_types::Agent::new_with_role("replaced-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.factory_session = Some("replaced-session".into());
        crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
        let mut task = cas_types::Task::new("cas-33fb-replaced".into(), "Replaced delivery".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(owner.id.clone());
        task.deliverables.factory_branch_anchor = Some(FIXTURE_SHA.into());
        task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        tasks.add(&task).unwrap();
        crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        reminders.create_with_scope(&owner.id, None, "manual", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": "CI"})),
            0, Some("replaced-session"), None, true, Some(&task.id)).unwrap();
        let candidates = || queue_and_events::ci_completed_candidates(&root, "replaced-session");
        assert_eq!(candidates().len(), 2);

        let replacement = "b".repeat(40);
        task.deliverables.historical_factory_branch_anchors = vec![FIXTURE_SHA.into()];
        task.deliverables.factory_branch_anchor = Some(replacement.clone());
        tasks.update(&task).unwrap();
        crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();

        let mut live: Vec<_> = candidates().into_iter()
            .map(|(row, condition)| (condition.sha, row.trigger_filter.unwrap()["delivery_wake"] == true))
            .collect();
        live.sort();
        assert_eq!(live, [(replacement, true), (FIXTURE_SHA.to_string(), false)]);
        assert!(reminders.list_for_task(&task.id).unwrap().iter().any(|row| row.status == cas_store::ReminderStatus::Cancelled
            && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true && filter["sha"] == FIXTURE_SHA)));
    }

    /// cas-be96: domdms has no workflow named CI and its parked deliveries
    /// were already on staging; each armed a CI watch that polled GitHub every
    /// 30 s forever, re-armed by the watchdog after a manual cancel.
    #[test]
    fn delivery_wake_arms_no_ci_watch_that_cannot_fire_cas_be96() {
        use super::super::queue_and_events;
        let env = crate::test_support::TestEnvGuard::temp_home();
        let project = env.home().join("downstream");
        std::fs::create_dir_all(&project).unwrap();
        git(&project, &["init", "-q", "-b", "staging"]);
        git(&project, &["config", "user.email", "test@example.com"]);
        git(&project, &["config", "user.name", "Test"]);
        git(&project, &["commit", "--allow-empty", "-qm", "merged delivery"]);
        let merged = git_output(&project, &["rev-parse", "HEAD"]);
        git(&project, &["checkout", "-qb", "factory/worker"]);
        git(&project, &["commit", "--allow-empty", "-qm", "parked delivery"]);
        let parked = git_output(&project, &["rev-parse", "HEAD"]);
        let root = crate::store::init_cas_dir(&project).unwrap();
        let mut owner = cas_types::Agent::new_with_role("be96-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.factory_session = Some("be96".into());
        crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        let arm = |id: &str, sha: &str| {
            let mut task = cas_types::Task::new(id.into(), "Downstream delivery".into());
            task.status = cas_types::TaskStatus::AwaitingMerge;
            task.assignee = Some(owner.id.clone());
            task.deliverables.factory_branch_anchor = Some(sha.into());
            task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "staging".into() });
            if tasks.get(id).is_err() { tasks.add(&task).unwrap(); }
            crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
            let rows = reminders.list_for_task(id).unwrap();
            assert!(rows.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")), "{id}");
            rows.iter().filter(|row| row.trigger_event.as_deref() == Some("ci_completed")).count()
        };
        // No workflow named CI: the delivery keeps only its landing watch.
        assert_eq!(arm("cas-be96-parked", &parked), 0);
        std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
        std::fs::write(project.join(".github/workflows/pr.yml"), "name: Pull request CI\non: pull_request\n").unwrap();
        assert_eq!(arm("cas-be96-parked", &parked), 0, "a name containing CI is not CI");
        // The incident's pre-existing watch, and two daemon ticks over it:
        // GitHub sees no per-commit run read for either delivery.
        crate::factory_delivery_wake::arm_event(&root, &owner, "cas-be96-legacy", "ci_completed",
            &serde_json::json!({"sha": merged, "workflow": "CI"}), false).unwrap();
        struct Counting(std::cell::Cell<u32>);
        impl CiTransport for Counting {
            fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> { Ok(Vec::new()) }
            fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> { Ok(None) }
            fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> { Ok(None) }
            fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> { Ok(Vec::new()) }
            fn delivery_pull_requests(&self, _: &str) -> Result<Vec<DeliveryPullRequest>, CiWatchError> { Ok(Vec::new()) }
            fn runs_for_sha(&self, _: &str) -> Result<Vec<CiRun>, CiWatchError> {
                self.0.set(self.0.get() + 1);
                Ok(Vec::new())
            }
        }
        let github = Counting(std::cell::Cell::new(0));
        for _ in 0..2 {
            delivery_ci_rearms(&root, "be96", &github).unwrap();
            collect_ci_wakes(&github, &queue_and_events::ci_completed_candidates(&root, "be96"));
        }
        assert_eq!(github.0.get(), 0);
        std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI # lane\non: push\n").unwrap();
        assert_eq!(arm("cas-be96-merged", &merged), 0, "already on the target");
        assert_eq!(arm("cas-be96-parked", &parked), 1);
        // A watch already armed for a workflow the repo lacks is never probed.
        crate::factory_delivery_wake::arm_event(&root, &owner, "cas-be96-parked", "ci_completed",
            &serde_json::json!({"sha": parked, "workflow": "main-build"}), false).unwrap();
        let probed: Vec<_> = queue_and_events::ci_completed_candidates(&root, "be96").into_iter()
            .map(|(_, condition)| condition.workflow).collect();
        assert_eq!(probed, [Some("CI".to_string()), Some("CI".to_string())], "main-build is never probed");
    }

    /// cas-0bc1 (soundwave and prowl, Nov 22): each pending `ci_completed`
    /// reminder and each parked delivery cost one run read per commit per 30 s
    /// poll, and exhausted the shared quota (4,319 core calls an hour). Forty
    /// commits over ten polls cost one run list a poll; a commit the list cuts
    /// off costs one read of its own per cache lifetime, counted across the
    /// expiry; a finished commit's check-runs are read once until its runs change.
    #[test]
    fn parked_commits_cost_one_run_list_a_poll_not_one_read_each_cas_0bc1() {
        use super::super::queue_and_events;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let project = env.home().join("project");
        std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
        std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let mut owner = cas_types::Agent::new_with_role("bc1-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.factory_session = Some("bc1".into());
        crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
        const PARKED: usize = 40;
        const POLLS: usize = 10;
        let shas: Vec<String> = (1..=PARKED).map(|n| format!("{n:040x}")).collect();
        for (n, sha) in shas.iter().enumerate() {
            crate::factory_delivery_wake::arm_event(&root, &owner, &format!("cas-0bc1-{n}"), "ci_completed",
                &serde_json::json!({"sha": sha, "workflow": "CI"}), false).unwrap();
        }
        let dir = env.home().join("gh");
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, body: serde_json::Value| std::fs::write(dir.join(name), body.to_string()).unwrap();
        write("runs.json", serde_json::json!({"workflow_runs": []}));
        write("by-sha.json", serde_json::json!({"workflow_runs": []}));
        write("checks.json", serde_json::json!({"check_runs": []}));
        let gh = dir.join("gh");
        crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\necho \"$@\" >> '{dir}/calls.log'\ncase \"$4\" in\nrepos/org/repo/actions/runs) case \"$*\" in *head_sha=*) cat '{dir}/by-sha.json' ;; *) cat '{dir}/runs.json' ;; esac ;;\nrepos/org/repo/commits/*/check-runs) cat '{dir}/checks.json' ;;\nrepos/org/repo/actions/runs/7/jobs) cat '{dir}/jobs.json' ;;\nrepos/org/repo/branches/*) cat '{dir}/branch.json' ;;\n*) exit 97 ;;\nesac\n",
            dir = dir.display(),
        ));
        let calls = || std::fs::read_to_string(dir.join("calls.log")).map_or(0, |log| log.lines().count());
        // Polls are 30 s apart, past the shared run list's lifetime (cas-2c0b8).
        let transport = || {
            crate::gh_budget::invalidate(&recent_runs_key("org/repo"));
            GhCiTransport {
                repo: "org/repo".to_string(), cwd: project.clone(), gh_binary: gh.clone(),
                completed: Default::default(), recent: Default::default(),
            }
        };
        // A poll builds its own transport. Nothing has run yet for any commit.
        let poll = |count: usize| {
            for _ in 0..count {
                let candidates = queue_and_events::ci_completed_candidates(&root, "bc1");
                assert_eq!(candidates.len(), PARKED);
                assert!(collect_ci_wakes(&transport(), &candidates).is_empty());
            }
        };
        poll(POLLS);
        assert!(calls() <= POLLS + 1, "{} core calls for {PARKED} commits over {POLLS} polls", calls());

        // Its runs finish: the first look reads the run list and its checks (the
        // list holds every run of the repo, so it is the commit's runs too); four
        // more polls add only their run lists.
        let sha = &shas[0];
        let run = |attempt: u64, status: &str| serde_json::json!({"workflow_runs": [{"id": 7, "run_attempt": attempt,
            "name": "CI", "head_branch": "factory/x", "head_sha": sha, "html_url": "https://github.test/runs/7",
            "status": status, "conclusion": (status == "completed").then_some("success"), "event": "push", "check_suite_id": 7}]});
        write("checks.json", serde_json::json!({"check_runs": [{"id": 1, "name": "CI", "status": "completed",
            "conclusion": "success", "check_suite": {"id": 7}}]}));
        write("runs.json", run(1, "completed"));
        let before = calls();
        for _ in 0..5 {
            let transport = transport();
            assert_eq!(transport.runs_for_sha(sha).unwrap().len(), 1);
            assert_eq!(transport.check_runs_for_sha(sha).unwrap().unwrap().len(), 1);
        }
        assert_eq!(calls() - before, 2 + 4);

        // A rerun is seen in the run list, and the finished checks are read again.
        write("runs.json", run(2, "in_progress"));
        assert!(transport().runs_for_sha(sha).unwrap().iter().any(|run| run.status != "completed"));
        write("runs.json", run(2, "completed"));
        let before = calls();
        let polled = transport();
        polled.runs_for_sha(sha).unwrap();
        polled.check_runs_for_sha(sha).unwrap();
        assert_eq!(calls() - before, 2);

        // A red run's failing job and its branch tip are read once while it stays red.
        write("jobs.json", serde_json::json!({"jobs": [{"name": "Scoped Validation", "conclusion": "failure", "steps": []}]}));
        write("branch.json", serde_json::json!({"commit": {"sha": "abc"}}));
        let before = calls();
        for _ in 0..5 {
            let polled = transport();
            assert_eq!(polled.failing_job(7).unwrap().as_deref(), Some("Scoped Validation"));
            assert_eq!(polled.branch_tip("factory/x").unwrap().as_deref(), Some("abc"));
        }
        assert_eq!(calls() - before, 2);

        // Now the newest 100 runs cut every parked commit off. Each is read by its
        // own request once, not once a poll, and again only after its cache
        // expires: the recurring refresh is counted across the expiry.
        let others: Vec<_> = (0..100u64).map(|n| serde_json::json!({"id": 1000 + n, "run_attempt": 1,
            "name": "CI", "head_branch": "main", "head_sha": format!("{:040x}", 5000 + n),
            "html_url": "https://github.test/runs/x", "status": "completed", "conclusion": "success",
            "event": "push", "check_suite_id": 1000 + n})).collect();
        write("runs.json", serde_json::json!({"workflow_runs": others}));
        let before = calls();
        poll(POLLS);
        assert_eq!(calls() - before, POLLS + PARKED, "one run list a poll, one read of its own per cut-off commit");
        let before = calls();
        poll(POLLS);
        assert_eq!(calls() - before, POLLS, "no cut-off commit is read again before its cache expires");
        for entry in std::fs::read_dir(env.home().join(".cas/gh-cache")).unwrap().flatten() {
            let aged = std::time::SystemTime::now() - Duration::from_secs(40 * 60);
            let _ = std::fs::File::options().write(true).open(entry.path()).and_then(|file| file.set_modified(aged));
        }
        let before = calls();
        poll(POLLS);
        assert_eq!(calls() - before, POLLS + PARKED, "expiry costs one read per cut-off commit, not one a poll");
    }

    /// cas-e845 / cas-ae6a: `ci_completed` waits only while a check-run of the
    /// selected runs is still running. A check cancelled with no rerun at the
    /// SHA, or any failed check, settles the wake. Driven through the real
    /// gh transport (runs + check-runs) with check_suite ids in the fixtures.
    #[test]
    fn ci_completed_settles_on_check_runs_through_gh_cas_ae6a() {
        let sha = "39612776866aaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let check = |id: u64, name: &str, suite: u64, status: &str, conclusion: Option<&str>| {
            serde_json::json!({"id": id, "name": name, "status": status,
                "conclusion": conclusion, "check_suite": {"id": suite}})
        };
        // A queued job of an unselected suite never holds the wake.
        let other_suite = check(90, "watchdog", 999, "queued", None);
        let incident = |second_cancel: Option<&str>| -> Vec<serde_json::Value> {
            let fixture: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../../tests/fixtures/ci_displaced_job/run-47460159236-check-runs.json"
            )).unwrap();
            let mut checks = fixture["check_runs"].as_array().unwrap().clone();
            for check in &mut checks {
                check["check_suite"]["id"] = 7.into();
                if check["name"].as_str() == second_cancel {
                    check["conclusion"] = "cancelled".into();
                }
            }
            checks
        };
        let rows: [(&str, &str, Vec<serde_json::Value>, Option<&str>); 6] = [
            (
                "a run cancelled only by a displaced job wakes as success (cas-7dd2d)",
                "cancelled",
                incident(None),
                Some("success"),
            ),
            (
                "a second cancelled job keeps the run cancelled (cas-7dd2d)",
                "cancelled",
                incident(Some("Full lane / Scoped Validation (fast)")),
                Some("cancelled"),
            ),
            (
                "a completed run with an in_progress job still waits (cas-e845)",
                "success",
                vec![
                    check(1, "Classify CI diff", 7, "completed", Some("success")),
                    check(2, "Scoped Validation (fast)", 7, "in_progress", None),
                ],
                None,
            ),
            (
                "a run cancelled with no rerun wakes as cancelled",
                "cancelled",
                vec![
                    check(1, "Classify CI diff", 7, "completed", Some("cancelled")),
                    check(2, "Scoped Validation (fast)", 7, "completed", Some("cancelled")),
                ],
                Some("cancelled"),
            ),
            (
                "one failed and one cancelled check wakes as failure",
                "failure",
                vec![
                    check(1, "Scoped Validation (fast)", 7, "completed", Some("failure")),
                    check(2, "Docs Lint", 7, "completed", Some("cancelled")),
                ],
                Some("failure"),
            ),
            (
                "a cancelled check whose rerun is running still waits",
                "success",
                vec![
                    check(1, "Scoped Validation (fast)", 7, "completed", Some("cancelled")),
                    check(5, "Scoped Validation (fast)", 7, "in_progress", None),
                ],
                None,
            ),
        ];
        for (name, run_conclusion, mut checks, expected) in rows {
            checks.push(other_suite.clone());
            let temp = tempfile::TempDir::new().unwrap();
            let runs = serde_json::json!({"workflow_runs": [{"id": 39612776866_u64, "name": "CI",
                "head_branch": "factory/x", "head_sha": sha,
                "html_url": "https://github.test/runs/39612776866", "status": "completed",
                "conclusion": run_conclusion, "event": "push", "check_suite_id": 7}]});
            std::fs::write(temp.path().join("runs.json"), runs.to_string()).unwrap();
            let checks = serde_json::json!({"check_runs": checks});
            std::fs::write(temp.path().join("checks.json"), checks.to_string()).unwrap();
            let gh = temp.path().join("gh");
            crate::test_paths::warm_stub(
                &gh,
                &format!(
                    "#!/bin/sh\ncase \"$4\" in\nrepos/org/repo/actions/runs) cat '{dir}/runs.json' ;;\nrepos/org/repo/commits/{sha}/check-runs) cat '{dir}/checks.json' ;;\n*) exit 97 ;;\nesac\n",
                    dir = temp.path().display(),
                ),
            );
            let transport = GhCiTransport {
                repo: "org/repo".to_string(),
                cwd: temp.path().to_path_buf(),
                gh_binary: gh,
                completed: Default::default(),
                recent: Default::default(),
            };
            let condition = CiCompleted { sha: sha.to_string(), workflow: Some("CI".to_string()) };
            let runs = ci_completed_runs(&transport, &condition).unwrap();
            assert_eq!(runs.as_deref().map(ci_outcome), expected, "{name}");
        }
    }

    #[test]
    fn ci_completed_carries_a_failure_conclusion() {
        let failed = recorded_runs("completed", Some("failure"));
        let runs = ci_completed_runs(&failed, &ci_completed(Some("CI"))).unwrap().unwrap();
        assert!(runs.iter().any(|run| run.conclusion.as_deref() == Some("failure")));
    }

    #[test]
    fn ci_completed_filter_needs_the_full_sha() {
        assert!(parse_ci_completed(&serde_json::json!({"sha": "fba7a3365"})).is_err());
        assert!(parse_ci_completed(&serde_json::json!({"workflow": "CI"})).is_err());
    }

    /// One watcher interval plus one daemon refresh tick plus the bounded
    /// origin, run-list and (cas-e845) check-runs `gh` calls stay inside the
    /// 60 s contract.
    #[test]
    fn ci_completed_wakes_within_a_minute() {
        let tick = super::super::lifecycle::DAEMON_REFRESH_INTERVAL;
        let worst = CI_WAKE_INTERVAL + tick + 3 * GH_CALL_TIMEOUT;
        assert!(worst <= Duration::from_secs(60), "{worst:?}");
    }

    fn run(branch: &str, conclusion: Option<&str>) -> CiRun {
        run_with(branch, "deadbeef", 42, conclusion)
    }

    fn run_with(branch: &str, head_sha: &str, id: u64, conclusion: Option<&str>) -> CiRun {
        CiRun {
            id,
            run_attempt: 1,
            workflow_id: None,
            created_at: None,
            updated_at: None,
            name: "CI".to_string(),
            head_branch: branch.to_string(),
            head_sha: head_sha.to_string(),
            html_url: format!("https://github.test/org/repo/actions/runs/{id}"),
            status: "completed".to_string(),
            conclusion: conclusion.map(str::to_string),
            event: "push".to_string(),
            check_suite_id: None,
        }
    }

    fn pull(number: u64, branch: &str, queued: bool, updated_at: &str) -> MergeQueuePullRequest {
        MergeQueuePullRequest {
            url: Some(format!("https://github.com/acme/widgets/pull/{number}")),
            number,
            head_branch: branch.to_string(),
            head_sha: "deadbeef".to_string(),
            is_in_merge_queue: queued,
            updated_at: updated_at.to_string(),
            auto_merge_request: None,
            status_check_rollup: None,
            removals: None,
        }
    }

    fn armed_pull(
        number: u64,
        branch: &str,
        head_sha: &str,
        queued: bool,
        updated_at: &str,
    ) -> MergeQueuePullRequest {
        MergeQueuePullRequest {
            url: Some(format!("https://github.com/acme/widgets/pull/{number}")),
            number,
            head_branch: branch.to_string(),
            head_sha: head_sha.to_string(),
            is_in_merge_queue: queued,
            updated_at: updated_at.to_string(),
            auto_merge_request: Some(AutoMergeRequest { enabled_at: None }),
            status_check_rollup: Some(StatusCheckRollup {
                state: "SUCCESS".to_string(),
            }),
            removals: None,
        }
    }

    fn delivery_pull(
        number: u64,
        branch: &str,
        head_sha: &str,
        merged_at: Option<&str>,
        merge_commit: Option<&str>,
    ) -> DeliveryPullRequest {
        DeliveryPullRequest {
            number,
            head_branch: branch.to_string(),
            head_sha: head_sha.to_string(),
            state: if merged_at.is_some() {
                "MERGED".to_string()
            } else {
                "OPEN".to_string()
            },
            merged_at: merged_at.map(str::to_string),
            merge_commit: merge_commit.map(|oid| DeliveryMergeCommit {
                oid: oid.to_string(),
            }),
        }
    }

    #[test]
    fn merged_delivery_pr_observation_carries_pr_and_merge_commit() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-7ea6".to_string(),
            worker: "calm-octopus-51".to_string(),
            branch: "factory/calm-octopus-51".to_string(),
            branch_tip: Some("worker-tip".to_string()),
            pr_number: None,
        };
        let transport = FakeTransport {
            runs: Vec::new(),
            pulls: Vec::new(),
            delivery_pulls: vec![delivery_pull(
                932,
                &delivery.branch,
                "worker-tip",
                Some("2026-09-21T12:00:00Z"),
                Some("merge-tip"),
            )],
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };

        let observations =
            collect_delivery_pr_observations(&transport, std::slice::from_ref(&delivery)).unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].pr_number, 932);
        assert_eq!(observations[0].merge_commit.as_deref(), Some("merge-tip"));
    }

    #[cfg(unix)]
    #[test]
    fn ci_watch_moved_origin_ignores_upstream_cas_28c8() {
        let mut env = crate::test_support::TestEnvGuard::new();
        let temp = tempfile::TempDir::new().unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:pippenz/cas.git"],
            vec![
                "remote",
                "add",
                "upstream",
                "https://github.com/codingagentsystem/cas.git",
            ],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(temp.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(
            &gh,
            "#!/bin/sh\ncase \"$1 $2 $3\" in\n'repo view pippenz/cas') printf '%s' '{\"nameWithOwner\":\"Richards-LLC/cassy\"}' ;;\n'api -X GET') [ \"$4\" = 'repos/Richards-LLC/cassy/actions/runs' ] || exit 97; printf '%s' '{\"workflow_runs\":[]}' ;;\n*) exit 98 ;;\nesac\n",
        );
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let transport = GhCiTransport::from_project(temp.path()).unwrap();
        assert_eq!(transport.repo, "Richards-LLC/cassy");
        assert!(transport.completed_runs().unwrap().is_empty());
    }

    /// cas-5a84: main's run 46933146451 went red at 17:33:51Z and was first
    /// acted on 55 min later. A status-filtered listing that still shows only
    /// the green run before it must not hide the red one.
    #[cfg(unix)]
    #[test]
    fn main_red_is_seen_on_the_first_poll_cas_5a84() {
        let temp = tempfile::TempDir::new().unwrap();
        let run = |id: u64, sha: &str, conclusion: &str| serde_json::json!({"id": id, "name": "CI",
            "head_branch": "main", "head_sha": sha, "html_url": format!("https://github.test/runs/{id}"),
            "status": "completed", "conclusion": conclusion, "event": "push"});
        let red_sha = "dda5d3c1c1".repeat(4);
        let green = run(46932542324, &"b772d99e96".repeat(4), "success");
        let red = run(46933146451, &red_sha, "failure");
        let write = |name: &str, body: serde_json::Value| std::fs::write(temp.path().join(name), body.to_string()).unwrap();
        write("searched.json", serde_json::json!({"workflow_runs": [green.clone()]}));
        write("runs.json", serde_json::json!({"workflow_runs": [red, green]}));
        write("branch.json", serde_json::json!({"commit": {"sha": red_sha}}));
        write("jobs.json", serde_json::json!({"jobs": [{"name": "Fast Validation", "conclusion": "failure"}]}));
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\ncase \"$4\" in\nrepos/org/repo/actions/runs) case \"$*\" in *status=completed*) cat '{dir}/searched.json' ;; *) cat '{dir}/runs.json' ;; esac ;;\nrepos/org/repo/branches/main) cat '{dir}/branch.json' ;;\nrepos/org/repo/actions/runs/46933146451/jobs) cat '{dir}/jobs.json' ;;\n*) exit 97 ;;\nesac\n",
            dir = temp.path().display(),
        ));
        let transport = GhCiTransport {
            repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
            completed: Default::default(), recent: Default::default(),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
        assert_eq!(failures.iter().map(|failure| failure.run_id).collect::<Vec<_>>(), [46933146451]);
    }

    #[test]
    fn gh_delivery_pull_request_query_parses_stubbed_gh_output() {
        let temp = tempfile::TempDir::new().unwrap();
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(
            &gh,
            "#!/bin/sh\nprintf '%s' '{\"data\":{\"repository\":{\"pr0\":{\"nodes\":[{\"number\":932,\"headRefName\":\"factory/calm-octopus-51\",\"headRefOid\":\"worker-tip\",\"state\":\"MERGED\",\"mergedAt\":\"2026-09-21T12:00:00Z\",\"mergeCommit\":{\"oid\":\"merge-tip\"}}]}}}}'\n",
        );
        let transport = GhCiTransport {
            repo: "org/repo".to_string(),
            cwd: temp.path().to_path_buf(),
            gh_binary: gh,
            completed: Default::default(),
            recent: Default::default(),
        };

        let pulls = transport
            .delivery_pull_requests("factory/calm-octopus-51")
            .unwrap();
        assert_eq!(pulls.len(), 1);
        assert_eq!(pulls[0].number, 932);
        assert_eq!(pulls[0].merge_commit.as_ref().unwrap().oid, "merge-tip");
    }

    /// cas-e722: a fail-fast queue run ends `cancelled`, as does a job its
    /// `timeout-minutes` stopped; only the timeout's annotation is an infra
    /// cause. A red test is a known flake when its open `flaky` issue saw it
    /// fail in a run other than this PR's own queue runs.
    #[test]
    fn gh_reads_job_timeouts_and_known_flakes_cas_e722() {
        let temp = tempfile::TempDir::new().unwrap();
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\ncase \"$2\" in -X) path=\"$4\" ;; *) path=\"$2\" ;; esac\ncat '{}/'\"$(printf '%s' \"$path\" | tr / _)\" || exit 97\n",
            temp.path().display(),
        ));
        let write = |path: &str, body: serde_json::Value| {
            std::fs::write(temp.path().join(path.replace('/', "_")), body.to_string()).unwrap()
        };
        const TIMEOUT: &str = "The job running on runner GitHub Actions 12 has exceeded the maximum execution time of 15 minutes.";
        write("repos/org/repo/actions/runs/9/jobs", serde_json::json!({"jobs": [
            {"id": 1, "name": "Rust Suite", "conclusion": "cancelled"},
            {"id": 2, "name": "suite archive build", "conclusion": "cancelled"}]}));
        write("repos/org/repo/check-runs/1/annotations", serde_json::json!([{"message": "The operation was canceled."}]));
        write("repos/org/repo/check-runs/2/annotations", serde_json::json!([{"message": TIMEOUT}]));
        let run = |id: u64, event: &str, branch: &str| serde_json::json!({"id": id, "head_branch": branch,
            "head_sha": "s", "html_url": "u", "status": "completed", "conclusion": "failure", "event": event});
        write("repos/org/repo/actions/runs", serde_json::json!({"workflow_runs": [
            run(100, "push", "main"), run(101, "merge_group", "gh-readonly-queue/main/pr-2667-a")]}));
        write("repos/org/repo/actions/runs/102", run(102, "merge_group", "gh-readonly-queue/main/pr-2700-b"));
        let flake = |name: &str, runner: &str, runs: &[&str]| serde_json::json!({"body": format!(
            "Observed runs\n\n<!-- cas-queue-flake: {} -->\n",
            serde_json::json!({"schema": 1, "runs": runs, "test": {"runner": runner, "binary": "cas-cli", "name": name}}),
        )});
        write("repos/org/repo/issues", serde_json::json!([
            flake("on_main", "rust", &["9", "100"]),
            flake("only_in_this_pr", "rust", &["9", "101"]),
            flake("in_another_queue_entry", "rust", &["102"]),
            flake("browser", "playwright", &["100"]),
        ]));
        let transport = GhCiTransport {
            repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
            completed: Default::default(), recent: Default::default(),
        };
        assert_eq!(transport.failed_job_annotations(9).unwrap(), [TIMEOUT]);
        let tests = ["on_main", "only_in_this_pr", "in_another_queue_entry", "browser", "unfiled"].map(str::to_string);
        assert_eq!(transport.known_flaky_tests(9, 2667, &tests).unwrap(), ["on_main", "in_another_queue_entry"]);
    }

    /// cas-503b: a test that failed, then passed on its one queue retry gets
    /// one P0 deletion task, whichever runs saw it. Each run is read once;
    /// a closed task is refiled only by a run newer than it.
    #[test]
    fn retry_passed_test_files_one_deletion_task_cas_503b() {
        use std::io::Write;
        const TEST: &str = "cas::integration_cli hub_clean_home_test::healthy_current_hub_with_unresolvable_public_url_keeps_its_pid";
        let temp = tempfile::TempDir::new().unwrap();
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\ncase \"$2\" in -X) path=\"$4\" ;; *) path=\"$2\" ;; esac\ncat '{}/'\"$(printf '%s' \"$path\" | tr / _)\" || exit 97\n",
            temp.path().display(),
        ));
        let write = |path: &str, body: &[u8]| std::fs::write(temp.path().join(path.replace('/', "_")), body).unwrap();
        let run = |id: u64, event: &str, created: &str| serde_json::json!({"id": id, "name": "CI", "head_branch": "b",
            "head_sha": "s", "html_url": format!("https://github.com/org/repo/actions/runs/{id}"), "status": "completed",
            "conclusion": "success", "event": event, "created_at": created});
        write("repos/org/repo/actions/runs", serde_json::json!({"workflow_runs": [
            run(8, "merge_group", "2026-11-30T21:00:00Z"), run(7, "merge_group", "2026-11-30T20:00:00Z"),
            run(6, "push", "2026-11-30T19:00:00Z")]}).to_string().as_bytes());
        for (run_id, artifact) in [(8, 58), (7, 57)] {
            write(&format!("repos/org/repo/actions/runs/{run_id}/artifacts?per_page=100"), serde_json::json!({"artifacts": [
                {"id": artifact, "name": "retry-passed-rust-2", "size_in_bytes": 900, "expired": false},
                {"id": 1, "name": "queue-flakes-rust-2", "size_in_bytes": 9_000_000, "expired": false}]}).to_string().as_bytes());
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            zip.start_file("retry-passed.json", zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(serde_json::json!({"schema": 1, "run_id": run_id.to_string(), "shard": "2/3",
                "tests": [{"id": TEST, "log": "thread panicked: hub pid changed"}]}).to_string().as_bytes()).unwrap();
            write(&format!("repos/org/repo/actions/artifacts/{artifact}/zip"), &zip.finish().unwrap().into_inner());
        }
        let transport = GhCiTransport {
            repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
            completed: Default::default(), recent: Default::default(),
        };
        let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
        let deletions = || store.list(None).unwrap().into_iter()
            .filter(|task| task.external_ref.as_deref() == Some(format!("flaky-test:{TEST}").as_str())).collect::<Vec<_>>();
        let lookups = super::super::merge_queue_ejection::FailedRunLookups::default();
        let flakes = lookups.retry_flakes(&transport);
        assert_eq!(flakes.iter().map(|flake| (flake.test.as_str(), flake.run_url.as_str())).collect::<Vec<_>>(), [
            (TEST, "https://github.com/org/repo/actions/runs/8"), (TEST, "https://github.com/org/repo/actions/runs/7")]);
        assert!(lookups.retry_flakes(&transport).is_empty(), "a run is read once");
        for _ in 0..2 {
            super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &flakes);
        }
        let [mut task] = deletions().try_into().unwrap();
        assert_eq!((task.title.as_str(), task.priority, task.task_type),
            (format!("Delete flaky test {TEST}").as_str(), cas_types::Priority::CRITICAL, cas_types::TaskType::Chore));
        task.status = cas_types::TaskStatus::Closed;
        store.update(&task).unwrap();
        super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &flakes);
        assert_eq!(deletions().len(), 1, "runs older than the closed task are covered by it");
        let later = RetryFlake { run_created: Some(chrono::Utc::now() + chrono::Duration::hours(1)), ..flakes[0].clone() };
        super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &[later]);
        assert_eq!(deletions().len(), 2, "a flake after the closed task is filed again");
    }

    /// cas-a9eb: 111 parked deliveries, nearly all train lanes that never get a
    /// PR, were each looked up on every 60 s poll and tripped GitHub's secondary
    /// limit. A poll now asks GitHub once for all of them, however many there
    /// are and whatever a cache holds; a PR opening between polls is seen on the
    /// next poll, and its merge on the one after.
    #[test]
    fn parked_deliveries_cost_one_pr_read_a_poll_however_many_cas_a9eb() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let dir = env.home().join("gh");
        std::fs::create_dir_all(&dir).unwrap();
        let gh = dir.join("gh");
        // GitHub for this test: every read of PRs is one logged call; a batched
        // query answers each `h<i>=<branch>` variable as `pr<i>` from
        // `<branch with / as _>.json` (no PRs when absent).
        crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
echo "$1 $2" >> 'DIR/calls.log'
case "$1 $2" in
'pr list') echo '[]' ;;
'api graphql')
  out=''; sep=''
  for a in "$@"; do case "$a" in h[0-9]*=*)
    i=${a%%=*}; i=${i#h}; f="DIR/$(echo "${a#*=}" | tr / _).json"; nodes='[]'; [ -f "$f" ] && nodes=$(cat "$f")
    out="$out$sep\"pr$i\":{\"nodes\":$nodes}"; sep=,;; esac; done
  printf '{"data":{"repository":{%s}}}' "$out" ;;
*) exit 97 ;;
esac
"#.replace("DIR", &dir.display().to_string()));
        let pull = |branch: &str, state: &str| serde_json::json!([{"number": 9, "headRefName": branch, "headRefOid": "tip",
            "state": state, "mergedAt": (state == "MERGED").then_some("2026-11-23T01:00:00Z"),
            "mergeCommit": (state == "MERGED").then(|| serde_json::json!({"oid": "merge-tip"}))}]).to_string();
        let calls = || std::fs::read_to_string(dir.join("calls.log")).map_or(0, |log| log.lines().count());
        const PARKED: usize = 111;
        const POLLS: usize = 10;
        let deliveries: Vec<AwaitingMergeDelivery> = (0..PARKED).map(|n| AwaitingMergeDelivery {
            task_id: format!("cas-{n}"), worker: format!("w{n}"), branch: format!("factory/w{n}-cas-{n}"),
            branch_tip: None, pr_number: None,
        }).collect();
        let poll = || collect_delivery_pr_observations(&GhCiTransport {
            repo: "org/repo".to_string(), cwd: dir.clone(), gh_binary: gh.clone(),
            completed: Default::default(), recent: Default::default(),
        }, &deliveries).unwrap();

        let mut per_poll = Vec::new();
        for _ in 0..POLLS {
            let before = calls();
            assert!(poll().is_empty());
            per_poll.push(calls() - before);
        }
        assert_eq!(per_poll, [1; POLLS], "PR reads per poll for {PARKED} parked deliveries, the first included");

        let lane = deliveries[7].branch.clone();
        std::fs::write(dir.join(format!("{}.json", lane.replace('/', "_"))), pull(&lane, "OPEN")).unwrap();
        let seen = poll();
        assert_eq!(seen.iter().map(|o| (o.task_id.as_str(), o.pr_number, o.merge_commit.as_deref())).collect::<Vec<_>>(), [("cas-7", 9, None)]);
        std::fs::write(dir.join(format!("{}.json", lane.replace('/', "_"))), pull(&lane, "MERGED")).unwrap();
        assert_eq!(poll().iter().map(|o| o.merge_commit.as_deref()).collect::<Vec<_>>(), [Some("merge-tip")]);
        assert_eq!(calls(), POLLS + 2, "a PR's opening and its merge are each seen on the next poll, still one read");

        // Run lists cached together do not expire together, and none outlives its lifetime.
        let expiry = |sha: &str| crate::gh_budget::jittered(OUTSIDE_LISTING_RUNS_TTL, &format!("runs org/repo {sha}"));
        let (a, b) = (expiry(&format!("{:040x}", 1)), expiry(&format!("{:040x}", 2)));
        assert_ne!(a, b);
        assert!(a.max(b) <= OUTSIDE_LISTING_RUNS_TTL && a.min(b) >= OUTSIDE_LISTING_RUNS_TTL.mul_f64(0.9));
    }

    #[test]
    fn two_daemons_share_one_merge_queue_listing_per_repo_per_minute_cas_c24e() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let temp = tempfile::TempDir::new().unwrap();
        let gh = temp.path().join("gh");
        let calls = temp.path().join("calls");
        crate::test_paths::warm_stub(
            &gh,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nprintf '%s' '{{\"data\":{{\"repository\":{{\"pullRequests\":{{\"nodes\":[{{\"number\":5,\"headRefName\":\"epic/train\",\"headRefOid\":\"tip\",\"isInMergeQueue\":true,\"updatedAt\":\"2026-11-06T01:00:00Z\"}}]}}}}}}}}'\n",
                calls.display()
            ),
        );
        let daemon = || GhCiTransport {
            repo: "org/repo".to_string(),
            cwd: temp.path().to_path_buf(),
            gh_binary: gh.clone(),
            completed: Default::default(),
            recent: Default::default(),
        };
        for transport in [daemon(), daemon()] {
            let pulls = transport.merge_queue_pull_requests().unwrap();
            assert!(pulls[0].is_in_merge_queue);
        }
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    }

    /// cas-2c0b8: the shared quota hit 0 three times on Dec 8, the run list
    /// read by every daemon on every poll its top spender. Two daemons with a
    /// subscriber each on one commit read GitHub once between them, and the
    /// next poll of unchanged runs is a 304, which GitHub does not count.
    #[test]
    fn two_subscribers_on_one_sha_cost_one_fetch_and_a_304_costs_no_quota_cas_2c0b8() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let dir = env.home().join("gh");
        std::fs::create_dir_all(&dir).unwrap();
        let sha = "2c0b8".repeat(8);
        std::fs::write(dir.join("runs.json"), serde_json::json!({"workflow_runs": [{"id": 7, "name": "CI",
            "head_branch": "factory/x", "head_sha": sha, "html_url": "https://github.test/runs/7", "status": "completed",
            "conclusion": "success", "event": "push", "check_suite_id": 7}]}).to_string()).unwrap();
        std::fs::write(dir.join("checks.json"), serde_json::json!({"check_runs": [{"id": 1, "name": "CI",
            "status": "completed", "conclusion": "success", "check_suite": {"id": 7}}]}).to_string()).unwrap();
        // GitHub as `gh api --include` shows it: an ETag per resource, and a
        // 304 on stdout and stderr, exit 1, for a matching If-None-Match.
        let gh = dir.join("gh");
        crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
echo "$4" >> 'DIR/calls.log'
case "$4" in */check-runs) body='DIR/checks.json'; tag='"c1"' ;; */actions/runs) body='DIR/runs.json'; tag='W/"r1"' ;; *) exit 97 ;; esac
case "$*" in *"If-None-Match: $tag"*) printf 'HTTP/2.0 304 Not Modified
Etag: %s

' "$tag"; echo 'gh: HTTP 304' >&2; exit 1 ;; esac
printf 'HTTP/2.0 200 OK
Etag: %s

' "$tag"; cat "$body"
"#.replace("DIR", &dir.display().to_string()));
        let calls = || std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
        let daemon = || GhCiTransport {
            repo: "org/repo".to_string(), cwd: dir.clone(), gh_binary: gh.clone(),
            completed: Default::default(), recent: Default::default(),
        };
        let subscriber = CiCompleted { sha: sha.clone(), workflow: None };
        let wake = || ci_outcome(&ci_completed_runs(&daemon(), &subscriber).unwrap().expect("CI completed"));
        assert_eq!([wake(), wake()], ["success"; 2]);
        let check_runs = format!("repos/org/repo/commits/{sha}/check-runs");
        assert_eq!(calls().lines().collect::<Vec<_>>(), vec!["repos/org/repo/actions/runs", check_runs.as_str()], "one fetch each");

        // Both answers expire; nothing changed, so GitHub answers 304 to each.
        for entry in std::fs::read_dir(env.home().join(".cas/gh-cache")).unwrap().flatten() {
            let aged = std::time::SystemTime::now() - Duration::from_secs(40 * 60);
            let _ = std::fs::File::options().write(true).open(entry.path()).and_then(|file| file.set_modified(aged));
        }
        assert_eq!(wake(), "success", "a 304 serves the stored answer");
        assert_eq!(calls().lines().count(), 4);
        let usage = crate::gh_budget::usage(Duration::from_secs(3600), 10);
        assert_eq!((usage.total, usage.not_modified), (2, 2), "the 304s cost no quota");
    }

    #[test]
    fn a_held_exit_confirms_against_github_not_the_shared_snapshot_cas_c24e() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let temp = tempfile::TempDir::new().unwrap();
        let (gh, listing) = (temp.path().join("gh"), temp.path().join("listing.json"));
        crate::test_paths::warm_stub(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$2\" in graphql) cat '{}' ;; *) printf '%s' '{{\"workflow_runs\":[]}}' ;; esac\n",
                listing.display()
            ),
        );
        let open = |nodes: &str| {
            std::fs::write(&listing, format!(r#"{{"data":{{"repository":{{"pullRequests":{{"nodes":[{nodes}]}}}}}}}}"#)).unwrap()
        };
        let daemon = || GhCiTransport {
            repo: "org/repo".to_string(),
            cwd: temp.path().to_path_buf(),
            gh_binary: gh.clone(),
            completed: Default::default(),
            recent: Default::default(),
        };
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-held".to_string(),
            worker: "w".to_string(),
            branch: "factory/w".to_string(),
            branch_tip: None,
            pr_number: Some(5),
        };
        // GitHub is merging PR 5: it looks dequeued for one poll, so it is held.
        open(r#"{"number":5,"headRefName":"factory/w","headRefOid":"tip","isInMergeQueue":false,"updatedAt":"2026-11-06T01:00:00Z"}"#);
        let empty = BTreeSet::new();
        let held = collect_tracked_merge_queue_ejections(
            &daemon(), std::slice::from_ref(&delivery), &[], &BTreeSet::from([5]), &empty, &empty,
        )
        .unwrap();
        assert_eq!(held.held_exits, BTreeSet::from([5]));
        // It merged within the shared listing's lifetime: no longer open.
        open("");
        let confirmed = collect_tracked_merge_queue_ejections(
            &daemon(), std::slice::from_ref(&delivery), &[], &held.queued_prs, &empty, &held.held_exits,
        )
        .unwrap();
        assert!(confirmed.ejections.is_empty(), "a merged PR is never ejected: {:?}", confirmed.ejections);
    }

    #[test]
    fn delivery_pr_observation_ignores_stale_head_from_a_reused_branch() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-7ea6".to_string(),
            worker: "calm-octopus-51".to_string(),
            branch: "factory/calm-octopus-51".to_string(),
            branch_tip: Some("current-tip".to_string()),
            pr_number: None,
        };
        let transport = FakeTransport {
            runs: Vec::new(),
            pulls: Vec::new(),
            delivery_pulls: vec![delivery_pull(
                931,
                &delivery.branch,
                "old-tip",
                Some("2026-09-21T11:00:00Z"),
                Some("old-merge"),
            )],
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        assert!(
            collect_delivery_pr_observations(&transport, std::slice::from_ref(&delivery))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn failed_completed_live_lane_emits_a_relay_with_job_and_test() {
        let transport = FakeTransport {
            runs: vec![run("factory/bright-otter", Some("failure"))],
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: "Fast Validation".to_string(),
            log: Some("test contract_conflict_regression ... FAILED".to_string()),
            calls: Cell::new(0),
        };
        let watched = BTreeSet::from(["main".to_string(), "factory/bright-otter".to_string()]);
        let failures = collect_failures(&transport, &watched).unwrap();
        assert_eq!(failures.len(), 1);
        let body = relay_body(&failures[0]);
        assert!(body.contains("branch=\"factory/bright-otter\""));
        assert!(body.contains("Failing job: Fast Validation"));
        assert!(body.contains("First failing test: contract_conflict_regression"));
        assert!(crate::prompt_revalidation::parse_ci_red_run_envelope(&body));
        assert_eq!(transport.calls.get(), 1);
    }

    /// cas-c188: a transport that knows the branch tip and the run's failed
    /// job (or that the run only had cancelled jobs).
    struct TipTransport {
        runs: Vec<CiRun>,
        tip: Option<&'static str>,
        failed_job: Option<&'static str>,
        job_lookups: Cell<u8>,
    }

    impl CiTransport for TipTransport {
        fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
            Ok(self.runs.clone())
        }
        fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            self.job_lookups.set(self.job_lookups.get() + 1);
            Ok(self.failed_job.map(str::to_string))
        }
        fn branch_tip(&self, _: &str) -> Result<Option<String>, CiWatchError> {
            Ok(self.tip.map(str::to_string))
        }
        fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            Ok(None)
        }
        fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
            Ok(Vec::new())
        }
        fn delivery_pull_requests(
            &self,
            _: &str,
        ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn cas_233e_watchdog_failure_is_not_main_ci_and_enqueues_no_relay() {
        let mut watchdog = run("main", Some("failure"));
        watchdog.name = "Stale queued-run watchdog".to_string();
        watchdog.event = "schedule".to_string();
        let transport = TipTransport {
            runs: vec![watchdog], tip: Some("deadbeef"),
            failed_job: Some("Cancel stale non-merge-group queued runs"), job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        for failure in &failures { emit_failure(&queue, "factory-session", failure).unwrap(); }
        assert!(queue.peek_all(10).unwrap().is_empty(), "housekeeping must never claim CI failed on main");
        assert_eq!(transport.job_lookups.get(), 0);
    }

    #[test]
    fn cas_233e_housekeeping_cannot_hide_ci_failure_or_pollute_suppressed_history() {
        let mut old_watchdog = run_with("main", "deadbeef", 40, Some("failure"));
        old_watchdog.name = "Stale queued-run watchdog".to_string();
        old_watchdog.event = "schedule".to_string();
        let mut green_watchdog = old_watchdog.clone();
        green_watchdog.id = 42;
        green_watchdog.conclusion = Some("success".to_string());
        let transport = TipTransport {
            runs: vec![old_watchdog, run_with("main", "deadbeef", 41, Some("failure")), green_watchdog],
            tip: Some("deadbeef"), failed_job: Some("Fast Validation"), job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].run_id, 41);
        assert!(failures[0].suppressed_red_runs.is_empty());
        assert_eq!(transport.job_lookups.get(), 1);
    }

    #[test]
    fn cas_233e_only_ci_push_and_merge_group_define_branch_verdict() {
        for (name, event, eligible) in [
            ("CI", "push", true), ("CI", "merge_group", true),
            ("CI", "schedule", false), ("CI", "workflow_dispatch", false),
            ("CI", "pull_request", false), ("Stale queued-run watchdog", "push", false),
            ("Other workflow", "merge_group", false),
        ] {
            let mut ci = run("main", Some("failure"));
            ci.name = name.to_string();
            ci.event = event.to_string();
            let transport = TipTransport {
                runs: vec![ci], tip: Some("deadbeef"),
                failed_job: Some("Fast Validation"), job_lookups: Cell::new(0),
            };
            let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
            assert_eq!(!failures.is_empty(), eligible, "{name}/{event}");
        }
    }

    /// cas-c188: main's latest completed run was seven weeks old, for commit
    /// 5cf566c4, while main stood at fb1fb4da. A red run for a commit that is
    /// not the branch tip is history and must not wake the supervisor.
    #[test]
    fn a_red_run_for_a_commit_that_is_not_the_branch_tip_is_silent_cas_c188() {
        let transport = TipTransport {
            runs: vec![run_with(
                "main",
                "5cf566c4",
                31_120_167_290,
                Some("failure"),
            )],
            tip: Some("fb1fb4da"),
            failed_job: Some("Fast Validation"),
            job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
            .expect("the run list is valid");
        assert!(failures.is_empty());
        assert_eq!(
            transport.job_lookups.get(),
            0,
            "no job lookup for a stale run"
        );
    }

    /// cas-c188: a run whose jobs were cancelled (and the rest passed) failed
    /// nothing; it is not a red run and there is no failing job to name.
    #[test]
    fn a_run_with_only_cancelled_jobs_is_not_red_cas_c188() {
        let transport = TipTransport {
            runs: vec![run_with("main", "fb1fb4da", 43, Some("failure"))],
            tip: Some("fb1fb4da"),
            failed_job: None,
            job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
            .expect("the run list is valid");
        assert!(failures.is_empty());
        assert!(job_conclusion_is_failure(Some("failure")));
        assert!(job_conclusion_is_failure(Some("timed_out")));
        assert!(!job_conclusion_is_failure(Some("cancelled")));
        assert!(!job_conclusion_is_failure(Some("skipped")));
        assert!(!job_conclusion_is_failure(None));
    }

    /// cas-c188: a red run at the branch tip with a failed job still wakes the
    /// supervisor, naming that job.
    #[test]
    fn a_red_run_at_the_tip_names_its_failed_job_cas_c188() {
        let transport = TipTransport {
            runs: vec![run_with("main", "fb1fb4da", 44, Some("failure"))],
            tip: Some("fb1fb4da"),
            failed_job: Some("Fast Validation"),
            job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
            .expect("the run list is valid");
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].failing_job, "Fast Validation");
        assert!(relay_body(&failures[0]).contains("Failing job: Fast Validation"));
    }

    #[test]
    fn red_run_followed_by_green_is_silent_without_failed_run_lookups() {
        let transport = FakeTransport {
            runs: vec![
                run_with("main", "stale-red", 41, Some("failure")),
                run_with("main", "current-green", 42, Some("success")),
            ],
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: "should not run".to_string(),
            log: None,
            calls: Cell::new(0),
        };

        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
            .expect("the run list is valid");

        assert!(failures.is_empty());
        assert_eq!(transport.calls.get(), 0);
    }

    #[test]
    fn newest_red_run_is_the_only_alert_and_names_suppressed_range() {
        let transport = FakeTransport {
            runs: vec![
                run_with("main", "oldest-red", 40, Some("failure")),
                run_with("main", "middle-red", 41, Some("failure")),
                run_with("main", "current-red", 42, Some("failure")),
            ],
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: "Fast Validation".to_string(),
            log: None,
            calls: Cell::new(0),
        };

        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
            .expect("the run list is valid");

        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].head_sha, "current-red");
        assert_eq!(transport.calls.get(), 1);
        let body = relay_body(&failures[0]);
        assert!(body.contains("Suppressed 2 historical red run(s)"));
        assert!(body.contains("oldest-red through middle-red"));
    }

    #[test]
    fn repeat_failure_has_one_stable_branch_sha_dedupe_key() {
        let failure = CiFailure {
            branch: "main".to_string(),
            head_sha: "abc123".to_string(),
            run_id: 1,
            run_url: "url".to_string(),
            failing_job: "test".to_string(),
            failing_test: None,
            suppressed_red_runs: Vec::new(),
            merged_into: None,
        };
        assert_eq!(failure.dedupe_key(), "ci-red-run:main:abc123");
        assert_eq!(failure.dedupe_key(), failure.clone().dedupe_key());
    }


    /// cas-6c13: a red run on a lane already merged into an integration
    /// branch is a critical blocker wake that names that branch.
    #[test]
    fn red_run_on_a_merged_lane_is_a_blocker_naming_the_integration_branch() {
        let temp = tempfile::TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let failure = CiFailure {
            branch: "factory/noble-gopher-88-cas-38e7".to_string(),
            head_sha: "bc452ab0d".to_string(),
            run_id: 38684348776,
            run_url: "https://github.test/runs/38684348776".to_string(),
            failing_job: "Scoped Validation".to_string(),
            failing_test: None,
            suppressed_red_runs: Vec::new(),
            merged_into: Some("release-flow/c-runtime-removal".to_string()),
        };
        assert!(emit_failure(&queue, "factory-session", &failure).unwrap());
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].priority, NotificationPriority::Critical);
        assert_eq!(
            rows[0].summary.as_deref(),
            Some(
                "BLOCKER: merged lane factory/noble-gopher-88-cas-38e7 is red in release-flow/c-runtime-removal"
            )
        );
        assert!(rows[0].prompt.contains(
            "BLOCKER: this commit is already merged into release-flow/c-runtime-removal"
        ));
        assert!(crate::prompt_revalidation::parse_ci_red_run_envelope(
            &rows[0].prompt
        ));
    }

    #[test]
    fn mark_merged_failures_names_the_branch_that_contains_the_red_commit() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .current_dir(repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&["checkout", "-q", "-b", "factory/merged"]);
        git(&["commit", "-q", "--allow-empty", "-m", "merged lane"]);
        let merged = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "factory/open", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "open lane"]);
        let open = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "epic/release", "main"]);
        git(&[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge lane",
            "factory/merged",
        ]);
        let failure = |branch: &str, sha: &str| CiFailure {
            branch: branch.to_string(),
            head_sha: sha.to_string(),
            run_id: 1,
            run_url: "url".to_string(),
            failing_job: "Scoped Validation".to_string(),
            failing_test: None,
            suppressed_red_runs: Vec::new(),
            merged_into: None,
        };
        let marked = mark_merged_failures(
            repo,
            vec![
                failure("factory/merged", &merged),
                failure("factory/open", &open),
            ],
        );
        assert_eq!(marked[0].merged_into.as_deref(), Some("epic/release"));
        assert_eq!(
            marked[1].merged_into, None,
            "an unmerged lane stays a routine notice"
        );
    }

    #[test]
    fn red_run_receipt_survives_delivery_cleanup_and_reopened_watch_cycle() {
        let temp = tempfile::TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let failure = CiFailure {
            branch: "main".to_string(),
            head_sha: "abc123".to_string(),
            run_id: 1,
            run_url: "https://github.test/runs/1".to_string(),
            failing_job: "Fast Validation".to_string(),
            failing_test: None,
            suppressed_red_runs: Vec::new(),
            merged_into: None,
        };

        assert!(emit_failure(&queue, "factory-session", &failure).unwrap());
        assert_eq!(queue.poll_for_target("supervisor", 10).unwrap().len(), 1);
        assert_eq!(queue.cleanup_old(0).unwrap(), 0);
        drop(queue);

        let reopened = SqlitePromptQueueStore::open(temp.path()).unwrap();
        reopened.init().unwrap();
        assert!(!emit_failure(&reopened, "factory-session", &failure).unwrap());
    }

    #[test]
    fn green_runs_are_silent_without_expensive_job_lookup() {
        let transport = FakeTransport {
            runs: vec![run("main", Some("success"))],
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: "should not run".to_string(),
            log: None,
            calls: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
        assert!(failures.is_empty());
        assert_eq!(transport.calls.get(), 0);
    }

    #[test]
    fn failed_merge_group_ejection_is_once_per_episode_and_rearms_on_requeue() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-fc35".to_string(),
            worker: "fast-jaguar-59".to_string(),
            branch: "factory/fast-jaguar-59".to_string(),
            branch_tip: None,
            pr_number: None,
        };
        let mut failed = run_with(
            "gh-readonly-queue/main/pr-556-base",
            "queue-sha",
            901,
            Some("failure"),
        );
        failed.event = "merge_group".to_string();
        let mut ahead = run_with("gh-readonly-queue/main/pr-555-trunk", "base", 900, Some("failure"));
        ahead.event = "merge_group".to_string();
        let ejected = FakeTransport {
            runs: vec![failed.clone(), ahead],
            pulls: vec![pull(556, &delivery.branch, false, "2026-08-20T15:32:03Z")],
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let first = collect_merge_queue_ejections(
            &ejected,
            std::slice::from_ref(&delivery),
            &BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(first.ejections.len(), 1);
        assert_eq!(first.ejections[0].failed_run_id, Some(901));
        // cas-25ce: a failed group entry ahead (the run whose head is this
        // entry's `pr-556-<base>`) is named as the possible cause.
        assert_eq!(first.ejections[0].ahead, AheadEntry::Failed(900));
        // cas-f2ea: an entry ahead still running holds the exit for one
        // confirming poll, then reports Unknown (never this PR's own failure).
        let mut running = run_with("gh-readonly-queue/main/pr-555-trunk", "base", 900, None);
        (running.event, running.status) = ("merge_group".to_string(), "in_progress".to_string());
        let pending = FakeTransport {
            runs: vec![failed.clone(), running], pulls: ejected.pulls.clone(), delivery_pulls: Vec::new(),
            job: String::new(), log: None, calls: Cell::new(0),
        };
        let held = collect_tracked_merge_queue_ejections(&pending, std::slice::from_ref(&delivery), &[],
            &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
        assert!(held.ejections.is_empty() && held.held_exits.contains(&556));
        let confirmed = collect_tracked_merge_queue_ejections(&pending, std::slice::from_ref(&delivery), &[],
            &BTreeSet::new(), &BTreeSet::new(), &held.held_exits).unwrap();
        assert_eq!(confirmed.ejections[0].ahead, AheadEntry::Unknown);
        assert_eq!(first.ejections[0].occurrence, "queue-exit:2026-08-20T15:32:03Z");

        let observed_exit = collect_merge_queue_ejections(
            &ejected, std::slice::from_ref(&delivery), &BTreeSet::from([556]),
        ).unwrap();
        assert_eq!(observed_exit.ejections[0].occurrence, first.ejections[0].occurrence,
            "dropping in-memory queue membership or restarting cannot create another occurrence");

        // A real requeue/dequeue with only the historical failed run still rearms.
        let mut stale_run_exit = FakeTransport {
            runs: vec![failed.clone()], pulls: ejected.pulls.clone(), delivery_pulls: Vec::new(),
            job: String::new(), log: None, calls: Cell::new(0),
        };
        stale_run_exit.pulls[0].updated_at = "2026-08-20T15:41:00Z".into();
        let stale = collect_merge_queue_ejections(
            &stale_run_exit, std::slice::from_ref(&delivery), &BTreeSet::from([556]),
        ).unwrap();
        let stale_replay = collect_merge_queue_ejections(
            &stale_run_exit, std::slice::from_ref(&delivery), &BTreeSet::new(),
        ).unwrap();
        assert_ne!(stale.ejections[0].occurrence, first.ejections[0].occurrence,
            "a later queue exit must not be suppressed by an old failed run");
        assert_eq!(stale.ejections[0].occurrence, stale_replay.ejections[0].occurrence);

        let requeued = FakeTransport {
            runs: vec![failed],
            pulls: vec![pull(556, &delivery.branch, true, "2026-08-20T15:40:00Z")],
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let queued = collect_merge_queue_ejections(
            &requeued,
            std::slice::from_ref(&delivery),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(queued.ejections.is_empty(), "normal requeue must be silent");
        assert_eq!(queued.queued_prs, BTreeSet::from([556]));

        let mut second_failed = run_with(
            "gh-readonly-queue/main/pr-556-next-base",
            "queue-sha-2",
            902,
            Some("failure"),
        );
        second_failed.event = "merge_group".to_string();
        let re_ejected = FakeTransport {
            runs: vec![second_failed],
            pulls: vec![pull(556, &delivery.branch, false, "2026-08-20T15:42:00Z")],
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let second =
            collect_merge_queue_ejections(&re_ejected, &[delivery], &queued.queued_prs).unwrap();
        assert_eq!(second.ejections.len(), 1);
        assert_eq!(second.ejections[0].failed_run_id, Some(902));
        assert_ne!(
            first.ejections[0].occurrence,
            second.ejections[0].occurrence
        );

        let normal_merge = FakeTransport {
            runs: Vec::new(),
            pulls: Vec::new(),
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let normal_delivery = AwaitingMergeDelivery {
            task_id: "cas-fc35".to_string(),
            worker: "fast-jaguar-59".to_string(),
            branch: "factory/fast-jaguar-59".to_string(),
            branch_tip: None,
            pr_number: None,
        };
        assert!(
            collect_merge_queue_ejections(
                &normal_merge,
                &[normal_delivery],
                &BTreeSet::from([556]),
            )
            .unwrap()
            .ejections
            .is_empty(),
            "a normally merged PR must not relay"
        );
    }

    /// cas-73fa: one queue exit is one notice. A dequeue seen before its
    /// failed run is listed waits one poll and then reports once, with the
    /// run. A PR that merges between the two polls is never reported.
    #[test]
    fn a_queue_exit_without_a_failed_run_waits_one_confirming_poll_cas_73fa() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-db9d".to_string(), worker: "happy-shark-29".to_string(),
            branch: "factory/happy-shark-29".to_string(), branch_tip: None, pr_number: None,
        };
        let transport = |runs: Vec<CiRun>, pulls: Vec<MergeQueuePullRequest>| FakeTransport {
            runs, pulls, delivery_pulls: Vec::new(), job: String::new(), log: None, calls: Cell::new(0),
        };
        let poll = |t: &FakeTransport, queued: &BTreeSet<u64>, held: &BTreeSet<u64>| collect_tracked_merge_queue_ejections(
            t, std::slice::from_ref(&delivery), &[], queued, &BTreeSet::new(), held,
        ).unwrap();
        let dequeued = vec![pull(1479, &delivery.branch, false, "2026-11-04T20:12:50Z")];
        let first = poll(&transport(Vec::new(), dequeued.clone()), &BTreeSet::from([1479]), &BTreeSet::new());
        assert!(first.ejections.is_empty(), "a run-less exit waits for a confirming poll");
        assert_eq!(first.held_exits, BTreeSet::from([1479]));

        let merged = poll(&transport(Vec::new(), Vec::new()), &first.queued_prs, &first.held_exits);
        assert!(merged.ejections.is_empty(), "a PR that merged in between is not an ejection");

        let confirmed = poll(&transport(Vec::new(), dequeued.clone()), &first.queued_prs, &first.held_exits);
        assert_eq!(confirmed.ejections.len(), 1, "still dequeued on the confirming poll");
        let mut failed = run_with("gh-readonly-queue/main/pr-1479-base", "queue-sha", 41904635260, Some("failure"));
        failed.event = "merge_group".to_string();
        let later = poll(&transport(vec![failed.clone()], dequeued.clone()), &confirmed.queued_prs, &confirmed.held_exits);
        assert!(later.ejections.iter().all(|e| e.occurrence == confirmed.ejections[0].occurrence),
            "a failed run listed after the exit is the same episode, not a second notice: {:?}", later.ejections);

        // cas-e722: a fail-fast run ejects its entry while still cancelling.
        // The exit waits for that run past the confirming poll, then is
        // judged by it (it ends `cancelled`), not by the older failed run.
        let mut cancelling = run_with("gh-readonly-queue/main/pr-1479-next", "queue-sha-2", 41904635270, None);
        (cancelling.event, cancelling.status) = ("merge_group".to_string(), "in_progress".to_string());
        cancelling.created_at = Some(chrono::Utc::now());
        let held = BTreeSet::from([1479]);
        let waiting = poll(&transport(vec![failed.clone(), cancelling.clone()], dequeued.clone()), &held, &held);
        assert!(waiting.ejections.is_empty() && waiting.held_exits.contains(&1479));
        let mut stuck = cancelling.clone();
        stuck.created_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        assert_eq!(poll(&transport(vec![failed.clone(), stuck], dequeued.clone()), &held, &held).ejections.len(), 1,
            "a run stuck for over an hour holds nothing");
        (cancelling.status, cancelling.conclusion) = ("completed".to_string(), Some("cancelled".to_string()));
        let judged = poll(&transport(vec![failed, cancelling], dequeued), &waiting.queued_prs, &waiting.held_exits);
        assert_eq!(judged.ejections[0].failed_run_id, Some(41904635270));
    }

    #[test]
    fn failed_required_pr_lane_run_matches_current_head_and_delivery() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-pr-lane".to_string(),
            worker: "bright-otter".to_string(),
            branch: "factory/bright-otter".to_string(),
            branch_tip: None,
            pr_number: None,
        };
        let transport = FakeTransport {
            runs: vec![run_with(
                "factory/bright-otter",
                "current-head",
                903,
                Some("failure"),
            )],
            pulls: vec![armed_pull(
                659,
                &delivery.branch,
                "current-head",
                true,
                "2026-08-31T20:31:00Z",
            )],
            delivery_pulls: Vec::new(),
            job: REQUIRED_PR_LANE_CHECK.to_string(),
            log: None,
            calls: Cell::new(0),
        };
        let poll = collect_merge_queue_ejections_with_arm_state(
            &transport,
            std::slice::from_ref(&delivery),
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();

        assert_eq!(poll.queued_prs, BTreeSet::from([659]));
        assert_eq!(poll.pr_lane_failures.len(), 1);
        let failure = &poll.pr_lane_failures[0];
        assert_eq!(failure.task_id, "cas-pr-lane");
        assert_eq!(failure.worker, "bright-otter");
        assert_eq!(failure.pr_number, 659);
        assert_eq!(failure.head_sha, "current-head");
        assert_eq!(failure.run_id, 903);
        assert_eq!(failure.check_name, REQUIRED_PR_LANE_CHECK);
    }

    #[test]
    fn stale_head_and_other_checks_do_not_create_pr_lane_failure() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-pr-lane".to_string(),
            worker: "bright-otter".to_string(),
            branch: "factory/bright-otter".to_string(),
            branch_tip: None,
            pr_number: None,
        };
        let transport = FakeTransport {
            runs: vec![
                run_with(
                    &delivery.branch,
                    "old-head",
                    904,
                    Some("failure"),
                ),
                run_with(
                    &delivery.branch,
                    "current-head",
                    905,
                    Some("failure"),
                ),
            ],
            pulls: vec![armed_pull(
                659,
                &delivery.branch,
                "current-head",
                true,
                "2026-08-31T20:31:00Z",
            )],
            delivery_pulls: Vec::new(),
            job: "macOS Check".to_string(),
            log: None,
            calls: Cell::new(0),
        };
        let failures = collect_pr_lane_failures(
            &transport,
            std::slice::from_ref(&delivery),
            &transport.pulls,
            &transport.runs,
        )
        .unwrap();
        assert!(failures.is_empty());
        assert_eq!(transport.calls.get(), 1);
    }

    #[test]
    fn auto_merge_arm_loss_after_green_checks_is_one_episode() {
        let delivery = AwaitingMergeDelivery {
            task_id: "cas-pr-arm".to_string(),
            worker: "bright-otter".to_string(),
            branch: "factory/bright-otter".to_string(),
            branch_tip: None,
            pr_number: None,
        };
        let armed = FakeTransport {
            runs: Vec::new(),
            pulls: vec![armed_pull(
                660,
                &delivery.branch,
                "current-head",
                false,
                "2026-08-31T20:00:00Z",
            )],
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let first = collect_merge_queue_ejections_with_arm_state(
            &armed,
            std::slice::from_ref(&delivery),
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(first.ejections.is_empty());
        assert_eq!(first.auto_merge_prs, BTreeSet::from([660]));

        let mut disarmed_pull = armed.pulls[0].clone();
        disarmed_pull.is_in_merge_queue = false;
        disarmed_pull.updated_at = "2026-08-31T20:04:00Z".to_string();
        disarmed_pull.auto_merge_request = None;
        let disarmed = FakeTransport {
            runs: Vec::new(),
            pulls: vec![disarmed_pull],
            delivery_pulls: Vec::new(),
            job: String::new(),
            log: None,
            calls: Cell::new(0),
        };
        let second = collect_merge_queue_ejections_with_arm_state(
            &disarmed,
            std::slice::from_ref(&delivery),
            &first.queued_prs,
            &first.auto_merge_prs,
        )
        .unwrap();
        assert_eq!(second.ejections.len(), 1);
        assert_eq!(second.ejections[0].failed_run_id, None);
        assert_eq!(
            second.ejections[0].occurrence,
            "auto-merge-disarmed:current-head:2026-08-31T20:04:00Z"
        );

        let replay = collect_merge_queue_ejections_with_arm_state(
            &disarmed,
            std::slice::from_ref(&delivery),
            &second.queued_prs,
            &second.auto_merge_prs,
        )
        .unwrap();
        assert!(replay.ejections.is_empty());
    }

    #[test]
    fn pr_lane_failure_dedupe_is_pr_head_scoped() {
        let failure = PrLaneFailure {
            task_id: "cas-pr-lane".to_string(),
            worker: "bright-otter".to_string(),
            pr_number: 659,
            head_sha: "head-a".to_string(),
            run_id: 1,
            run_url: "url".to_string(),
            check_name: REQUIRED_PR_LANE_CHECK.to_string(),
        };
        assert_eq!(failure.dedupe_key(), "pr-lane-failed:659:head-a");
        let rerun = PrLaneFailure { run_id: 2, ..failure.clone() };
        assert_eq!(failure.dedupe_key(), rerun.dedupe_key());
        let corrective = PrLaneFailure {
            head_sha: "head-b".to_string(),
            ..failure
        };
        assert_ne!(rerun.dedupe_key(), corrective.dedupe_key());
    }

    #[test]
    fn unavailable_auth_or_transport_is_a_nonfatal_result() {
        struct NoAuth;
        impl CiTransport for NoAuth {
            fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
                Err(CiWatchError::Unavailable(
                    "gh auth login required".to_string(),
                ))
            }
            fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
                unreachable!()
            }
            fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
                unreachable!()
            }
            fn merge_queue_pull_requests(
                &self,
            ) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
                unreachable!()
            }
            fn delivery_pull_requests(
                &self,
                _: &str,
            ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
                unreachable!()
            }
        }
        assert!(matches!(
            collect_failures(&NoAuth, &BTreeSet::new()),
            Err(CiWatchError::Unavailable(_))
        ));
    }

    #[test]
    fn external_wake_filters_have_durable_branch_and_tag_shapes() {
        let branch = parse_external_wake_condition(
            EXTERNAL_BRANCH_CONTAINED_EVENT,
            &serde_json::json!({
                "commit": "abc123",
                "branch": "factory/worker",
                "target_branch": "main"
            }),
        )
        .unwrap();
        assert_eq!(
            branch,
            ExternalWakeCondition::BranchContained {
                commit: "abc123".to_string(),
                target_branch: "main".to_string(),
            }
        );

        let tag = parse_external_wake_condition(
            EXTERNAL_TAG_EXISTS_EVENT,
            &serde_json::json!({"tag": "v3.6.0"}),
        )
        .unwrap();
        assert_eq!(
            tag,
            ExternalWakeCondition::TagExists {
                tag: "v3.6.0".to_string()
            }
        );
    }

    /// GH #1208: `origin/staging` used to fetch `refs/heads/origin/staging`,
    /// which never exists, so the reminder could never fire.
    #[test]
    fn external_target_branch_drops_remote_tracking_prefix() {
        for (raw, bare) in [
            ("staging", "staging"),
            ("origin/staging", "staging"),
            ("refs/remotes/origin/epic/v41", "epic/v41"),
            ("refs/heads/main", "main"),
            (" origin/main ", "main"),
            ("origin/", ""),
        ] {
            assert_eq!(normalize_external_target_branch(raw), bare, "{raw:?}");
        }
        let legacy = parse_external_wake_condition(
            EXTERNAL_BRANCH_CONTAINED_EVENT,
            &serde_json::json!({"branch": "factory/x", "target": "origin/staging"}),
        )
        .unwrap();
        assert_eq!(
            legacy,
            ExternalWakeCondition::BranchContained {
                commit: "factory/x".to_string(),
                target_branch: "staging".to_string(),
            }
        );
        assert!(parse_external_wake_condition(
            EXTERNAL_BRANCH_CONTAINED_EVENT,
            &serde_json::json!({"commit": "abc", "target_branch": "origin/"}),
        )
        .is_err());
    }

    #[test]
    fn external_wake_git_probe_uses_fresh_origin_and_reports_observation() {
        let temp = tempfile::TempDir::new().unwrap();
        git(temp.path(), &["init", "--bare", "-q", "origin.git"]);
        let origin = temp.path().join("origin.git");
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("file"), "first\n").unwrap();
        git(&repo, &["add", "file"]);
        git(&repo, &["commit", "-qm", "first"]);
        let first = git_output(&repo, &["rev-parse", "HEAD"]);
        // release.sh creates an annotated tag before the build and push.
        git(&repo, &["tag", "-a", "v1", "-m", "release v1"]);
        git(&repo, &["branch", "-M", "factory/crisp-crane-67"]);
        git(&repo, &["checkout", "--orphan", "main"]);
        git(&repo, &["rm", "-rf", "."]);
        std::fs::write(repo.join("unrelated"), "main\n").unwrap();
        git(&repo, &["add", "unrelated"]);
        git(&repo, &["commit", "-qm", "unrelated main"]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-q", "factory/crisp-crane-67"]);
        // Keep the local main ref pointed at the delivered commit while the
        // remote main remains unrelated. The pre-fix probe incorrectly fired
        // by resolving the unqualified target_branch against this local ref.
        git(&repo, &["branch", "-f", "main", first.as_str()]);
        // Also pin a stale remote-tracking ref and make the remote
        // unavailable: a failed refresh must not fall back to this stale
        // value.
        git(
            &repo,
            &["update-ref", "refs/remotes/origin/main", first.as_str()],
        );
        let missing_origin = temp.path().join("missing-origin.git");
        git(
            &repo,
            &["remote", "set-url", "origin", missing_origin.to_str().unwrap()],
        );

        let condition = ExternalWakeCondition::BranchContained {
            commit: first.clone(),
            target_branch: "main".to_string(),
        };
        let tag_condition = ExternalWakeCondition::TagExists {
            tag: "v1".to_string(),
        };
        assert!(external_wake_condition_observation(&repo, &tag_condition)
            .unwrap()
            .is_none());
        assert!(!external_wake_condition_satisfied(&repo, &condition).unwrap());
        assert!(external_wake_condition_observation(&repo, &condition)
            .unwrap()
            .is_none());

        // Move the remote target forward to contain the source commit. The
        // next fresh fetch flips the condition exactly once for the pending
        // reminder edge, and records the ref/SHA used for that decision.
        git(
            &repo,
            &["remote", "set-url", "origin", origin.to_str().unwrap()],
        );
        // The tag only becomes observable once it is published to origin.
        git(&repo, &["push", "-q", "origin", "refs/tags/v1"]);
        let tag_observation = external_wake_condition_observation(&repo, &tag_condition)
            .unwrap()
            .unwrap();
        assert_eq!(tag_observation.compared_ref, "refs/tags/v1");
        assert_eq!(
            tag_observation.compared_sha,
            git_output(&repo, &["rev-parse", "refs/tags/v1"])
        );
        assert!(tag_condition
            .description_with_observation(&tag_observation)
            .contains(&format!("refs/tags/v1@{}", tag_observation.compared_sha)));
        git(&repo, &["tag", "-d", "v1"]);
        assert!(external_wake_condition_satisfied(&repo, &tag_condition).unwrap());
        git(
            &repo,
            &[
                "push",
                "-q",
                "--force",
                "origin",
                "factory/crisp-crane-67:main",
            ],
        );
        let observation = external_wake_condition_observation(&repo, &condition)
            .unwrap()
            .unwrap();
        assert_eq!(observation.compared_ref, "refs/remotes/origin/main");
        assert_eq!(observation.compared_sha, first);
        assert!(external_wake_condition_satisfied(&repo, &condition).unwrap());

        assert!(external_wake_condition_satisfied(
            &repo,
            &ExternalWakeCondition::BranchContained {
                commit: observation.compared_sha.clone(),
                target_branch: "main".to_string(),
            }
        )
        .unwrap());
        // A failed remote probe must ignore even an existing local tag.
        git(&repo, &["tag", "-a", "v1", "-m", "local replacement"]);
        git(
            &repo,
            &["remote", "set-url", "origin", missing_origin.to_str().unwrap()],
        );
        assert!(external_wake_condition_observation(&repo, &tag_condition)
            .unwrap()
            .is_none());
        assert!(!external_wake_condition_satisfied(&repo, &tag_condition).unwrap());
        assert!(!external_wake_condition_satisfied(
            &repo,
            &ExternalWakeCondition::TagExists {
                tag: "not-created".to_string(),
            }
        )
        .unwrap());
    }

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .status()
                .unwrap()
                .success(),
            "git {:?} failed",
            args
        );
    }

    fn git_output(repo: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {:?} failed", args);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }
}
