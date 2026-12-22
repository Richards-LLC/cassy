//! A GitHub Actions run, and the `ci_completed` condition that waits for one.

use crate::factory_ci_retry::DeliveryRun;
use serde::Deserialize;

#[cfg(test)]
mod tests;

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
    pub fn delivery(&self) -> Option<DeliveryRun> {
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

impl CiCompleted {
    pub fn matches(&self, run: &CiRun) -> bool {
        match &self.workflow {
            Some(workflow) => match workflow.parse::<u64>() {
                Ok(id) => run.workflow_id == Some(id),
                Err(_) => run.name == *workflow,
            },
            None => run.event != "schedule",
        }
    }
}
