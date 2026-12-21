//! CI reminders and pull request observations for parked deliveries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use super::{
    AwaitingMergeDelivery, CiRun, CiTransport, CiWatchError, ci_completed_runs, ci_outcome,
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

/// Probe once per selector, including on failure. Each subscription keeps
/// its own delivery identity and a failed read leaves all rows pending.
// gate[W-50 watchdog]: ci_completed reminder
pub fn collect_ci_wakes(
    transport: &impl CiTransport,
    candidates: &[(cas_store::Reminder, CiCompleted)],
) -> Vec<CiWake> {
    let mut probes = BTreeMap::new();
    candidates.iter().filter_map(|(reminder, condition)| {
        let runs = probes.entry(condition).or_insert_with(|| {
            ci_completed_runs(transport, condition).unwrap_or_else(|error| {
                tracing::warn!(reminder_id = reminder.id, %error, "ci_completed probe unavailable");
                None
            })
        });
        runs.as_ref().map(|runs| CiWake {
            reminder: reminder.clone(), condition: condition.clone(), runs: runs.clone(),
        })
    }).collect()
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
                "id": run.id, "attempt": run.run_attempt,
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
pub fn delivery_ci_rearms(
    root: &Path, session: &str, transport: &impl CiTransport,
) -> Result<Vec<(cas_types::Agent, String, serde_json::Value)>, CiWatchError> {
    let probe = || -> anyhow::Result<Vec<(cas_types::Agent, String, serde_json::Value)>> {
        let mut rearms = Vec::new();
        let tasks = crate::store::open_task_store_local(root)?;
        let reminders = crate::store::open_reminder_store(root)?;
        for task in tasks.list(Some(cas_types::TaskStatus::AwaitingMerge))? {
            if task.deliverables.delivery_pr_merge_commit.is_some()
                && task.deliverables.delivery_pr_merged_at.is_some() { continue; }
            let Some(sha) = task.deliverables.factory_branch_anchor.as_deref() else { continue };
            let Some(owner) = crate::factory_delivery_wake::owner(root, &task, "")? else { continue };
            if owner.factory_session.as_deref() != Some(session) { continue; }
            let rows = reminders.list_for_task(&task.id)?;
            let ours = |row: &&cas_store::Reminder| row.owner_id == owner.id
                && row.trigger_event.as_deref() == Some("ci_completed")
                && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true)
                && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha")).and_then(serde_json::Value::as_str) == Some(sha);
            if rows.iter().filter(ours).any(|row| row.status == cas_store::ReminderStatus::Pending) { continue; }
            // A manual reminder or another task may have delivered this
            // observation. Its coalesced watch still tracks future attempts.
            let Some(fired) = rows.iter().filter(ours).rev()
                .find(|row| row.observed_completion()) else { continue };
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
