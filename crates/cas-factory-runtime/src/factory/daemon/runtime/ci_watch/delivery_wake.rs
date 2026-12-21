//! CI reminders and pull request observations for parked deliveries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use super::{
    AwaitingMergeDelivery, CiRun, CiTransport, CiWatchError, ci_outcome, completed_selection, listing_covers,
};

/// cas-0f05: fires once every GitHub Actions run for a commit has completed.
pub const EXTERNAL_CI_COMPLETED_EVENT: &str = "ci_completed";
pub const DELIVERY_MERGE_CLOSE_GRACE: Duration = Duration::from_secs(5 * 60);

/// A `ci_completed` reminder filter: `{"sha":"<sha>","workflow":"CI"}`, the
/// workflow being optional. GitHub's `head_sha` filter needs the full SHA.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CiCompleted {
    pub sha: String,
    pub workflow: Option<String>,
}

pub fn parse_ci_completed(filter: &serde_json::Value) -> Result<CiCompleted, String> {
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
pub fn local_workflow_defined(project: &Path, selector: &str) -> bool {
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

impl CiCompleted {
    pub(super) fn matches(&self, run: &CiRun) -> bool {
        match &self.workflow {
            Some(workflow) => match workflow.parse::<u64>() {
                Ok(id) => run.workflow_id == Some(id),
                Err(_) => run.name == *workflow,
            },
            None => run.event != "schedule",
        }
    }
}

pub type Rearm = (cas_types::Agent, String, serde_json::Value);

pub(super) struct FiredWatch {
    delivery: Rearm,
    condition: CiCompleted,
    known: BTreeSet<(u64, u64)>,
}

impl FiredWatch {
    fn changed(&self, runs: &[CiRun]) -> bool {
        runs.iter().filter(|run| self.condition.matches(run)).any(|run| {
            if self.known.is_empty() {
                run.status != "completed"
            } else {
                !self.known.contains(&(run.id, run.run_attempt.max(1)))
            }
        })
    }
}

#[derive(Default)]
struct Subscribers<'a> {
    pending: Vec<&'a (cas_store::Reminder, CiCompleted)>,
    fired: Vec<FiredWatch>,
}

type Admit<'a> = &'a mut dyn FnMut() -> Result<(), CiWatchError>;

/// A cache hit never reaches admission. Listed completions can use the
/// shared burst. Limit speculative off-page requests to the fast refill
/// less the recent page and both PR listings.
struct ProbeBudget {
    spent: u64,
    deferred: Option<String>,
}

impl ProbeBudget {
    fn probe<T>(
        &mut self, sha: &str, off_page: bool, companion: bool,
        read: impl FnOnce(Admit<'_>) -> Result<T, CiWatchError>,
    ) -> Result<T, CiWatchError> {
        let mut attempted = false;
        let result = read(&mut || {
            let needed = 1 + u64::from(companion);
            let refill = crate::gh_budget::background_refill(super::CI_WAKE_INTERVAL);
            if (off_page && self.spent + needed > refill.saturating_sub(3))
                || crate::gh_budget::background_slots() < needed
            {
                return Err(CiWatchError::Deferred("CI probe deferred to next poll".into()));
            }
            attempted = true;
            Ok(())
        });
        if matches!(result, Err(CiWatchError::Deferred(_))) {
            self.deferred.get_or_insert_with(|| sha.to_string());
        } else if attempted {
            self.spent += 1;
        }
        result
    }
}

/// Visit all subscribers, even after a deferral. Another daemon may have
/// refreshed the rest. Resume at the first deferred SHA on the next poll.
// gate[W-50 watchdog]: ci_completed reminder
pub(super) fn collect_subscriptions(
    candidates: &[(cas_store::Reminder, CiCompleted)],
    fired: Vec<FiredWatch>,
    poll: Option<(&[CiRun], &str)>,
    read_runs: impl Fn(&str, Admit<'_>) -> Result<Vec<CiRun>, CiWatchError>,
    read_checks: impl Fn(&str, Admit<'_>) -> Result<Option<Vec<serde_json::Value>>, CiWatchError>,
) -> (Vec<CiWake>, Vec<Rearm>) {
    let mut groups = BTreeMap::<String, Subscribers>::new();
    for candidate in candidates {
        groups.entry(candidate.1.sha.clone()).or_default().pending.push(candidate);
    }
    for watch in fired {
        groups.entry(watch.condition.sha.clone()).or_default().fired.push(watch);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    if let Some((_, cursor)) = poll
        && let Some(next) = crate::gh_budget::remembered(cursor, Duration::MAX)
    {
        let start = groups.partition_point(|(sha, _)| sha.as_bytes() < next.as_slice());
        groups.rotate_left(start);
    }
    let mut budget = ProbeBudget {
        spent: 0,
        deferred: None,
    };
    let mut wakes = Vec::new();
    let mut rearms = Vec::new();
    let mut progressed = false;
    for (sha, group) in groups {
        // Only paid groups before the first deferral count. A partial
        // run/check pair or a later listed check cannot give up its turn.
        if budget.deferred.is_none() {
            progressed = budget.spent > 0;
        }
        let off_page = poll.is_some_and(|(recent, _)| !listing_covers(recent, &sha));
        let runs = match budget.probe(&sha, off_page, !group.pending.is_empty(), |admit| read_runs(&sha, admit)) {
            Ok(runs) => runs,
            Err(error) => {
                tracing::debug!(%sha, %error, "CI observation deferred");
                continue;
            }
        };
        rearms.extend(group.fired.into_iter().filter(|watch| watch.changed(&runs)).map(|watch| watch.delivery));
        let checks = std::cell::OnceCell::new();
        for (reminder, condition) in group.pending {
            let selected = completed_selection(&runs, condition, || {
                checks.get_or_init(|| budget.probe(&sha, off_page, false, |admit| read_checks(&sha, admit))).clone()
            });
            if let Ok(Some(runs)) = selected {
                wakes.push(CiWake { reminder: reminder.clone(), condition: condition.clone(), runs });
            }
        }
        if let Some(Err(error)) = checks.get() {
            tracing::debug!(%sha, %error, "CI checks deferred");
        }
    }
    if let Some((_, cursor)) = poll {
        crate::gh_budget::ci_waiting(!progressed && budget.deferred.is_some());
        if let Some(next) = budget.deferred {
            crate::gh_budget::remember(cursor, next.as_bytes());
        }
    }
    (wakes, rearms)
}

#[cfg(any(test, feature = "test-support"))]
pub fn collect_ci_wakes(
    transport: &impl CiTransport,
    candidates: &[(cas_store::Reminder, CiCompleted)],
) -> Vec<CiWake> {
    collect_subscriptions(candidates, Vec::new(), None,
        |sha, _| transport.runs_for_sha(sha), |sha, _| transport.check_runs_for_sha(sha)).0
}

/// A `ci_completed` reminder whose runs have all completed.
#[derive(Debug, Clone)]
pub struct CiWake {
    pub reminder: cas_store::Reminder,
    pub condition: CiCompleted,
    pub runs: Vec<CiRun>,
}

impl CiWake {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "sha": self.condition.sha,
            "workflow": self.condition.workflow,
            "outcome": ci_outcome(&self.runs),
            "runs": self.runs.iter().map(|run| serde_json::json!({
                "id": run.id, "attempt": run.run_attempt.max(1),
                "name": run.name, "conclusion": run.conclusion, "url": run.html_url,
                "head_branch": run.head_branch, "head_sha": run.head_sha,
                "status": run.status, "event": run.event,
            })).collect::<Vec<_>>(),
        })
    }


    pub fn description(&self) -> String {
        let run = |run: &CiRun| {
            let conclusion = run.conclusion.as_deref().unwrap_or("unknown");
            format!("{} {conclusion} {}", run.name, run.html_url)
        };
        let runs: Vec<String> = self.runs.iter().map(run).collect();
        format!("CI completed for {}: {}", &self.condition.sha[..12], runs.join("; "))
    }
}

/// Re-arm on a new GitHub run/attempt, including a rerun that completed
/// between polls. Fired rows are durable observation receipts, not a SHA ban.
pub(super) fn rearm_candidates(root: &Path, session: &str, lanes: &[cas_types::Task]) -> Vec<FiredWatch> {
    let mut watches = Vec::new();
    if lanes.is_empty() { return watches; }
    let Ok(reminders) = crate::store::open_reminder_store(root) else { return watches };
    for task in lanes {
        if crate::factory_delivery_wake::published(task) { continue; }
        let Some(sha) = task.deliverables.factory_branch_anchor.as_deref() else { continue };
        let Ok(Some(owner)) = crate::factory_delivery_wake::owner(root, task, "") else { continue };
        if owner.factory_session.as_deref() != Some(session) { continue; }
        let Ok(rows) = reminders.list_for_task(&task.id) else { continue };
        let ours = |row: &&cas_store::Reminder| row.owner_id == owner.id
            && row.trigger_event.as_deref() == Some("ci_completed")
            && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true && filter["sha"] == sha);
        if rows.iter().filter(ours).any(|row| row.status == cas_store::ReminderStatus::Pending) { continue; }
        // A manual reminder or another task may have delivered this
        // observation. Its coalesced watch still tracks future attempts.
        let Some(fired) = rows.iter().filter(ours).rev().find(|row| row.observed_completion()) else { continue };
        let filter = fired.trigger_filter.as_ref().expect("filtered CI condition");
        let Ok(condition) = parse_ci_completed(filter) else { continue };
        let known = fired.fired_event.as_ref()
            .and_then(|event| event.pointer("/data/runs")).and_then(serde_json::Value::as_array)
            .into_iter().flatten().filter_map(|run| Some((run["id"].as_u64()?, run["attempt"].as_u64()?))).collect();
        watches.push(FiredWatch { delivery: (owner, task.id.clone(), filter.clone()), condition, known });
    }
    watches
}

#[cfg(any(test, feature = "test-support"))]
pub fn delivery_ci_rearms(
    root: &Path, session: &str, transport: &impl CiTransport,
) -> anyhow::Result<Vec<Rearm>> {
    let lanes = crate::store::open_task_store_local(root)?.list(Some(cas_types::TaskStatus::AwaitingMerge))?;
    Ok(collect_subscriptions(&[], rearm_candidates(root, session, &lanes), None,
        |sha, _| transport.runs_for_sha(sha), |sha, _| transport.check_runs_for_sha(sha)).1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryPrObservation {
    pub task_id: String,
    pub worker: String,
    pub branch: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub merge_commit: Option<String>,
}

/// Match each parked delivery to its PR and retain the merge commit when the
/// PR has landed. The task's recorded PR number wins after discovery; before
/// discovery, the branch tip anchor prevents an older PR on a reused factory
/// branch from being attributed to the current task.
pub fn collect_delivery_pr_observations(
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
