//! Only the armed retry may act on runner failures. Admission remains red.
use super::{check_run_failed, check_run_workflow_id, fetch_branch_ci, gh_api_get, select_latest_check_runs};
use crate::factory_ci_retry::CiStatus;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

// Workflow output is untrusted. Persist only fixed descriptions, never
// arbitrary step names, credentials or annotation fragments.
fn setup(step: &str) -> bool {
    matches!(step, "Initialize containers" | "Set up job" | "Pull service container" | "Runner lost")
}

fn cause(message: &str) -> Option<(&'static str, &'static str)> {
    let line = message.lines().find(|line| !line.trim().is_empty())?.to_ascii_lowercase();
    if line.contains("runner lost communication with the server") {
        Some(("Runner lost", "Runner lost communication with the server"))
    } else if line.contains("toomanyrequests") {
        Some(("Pull service container", "Docker pull failed due to registry rate limiting"))
    } else if line.contains("authentication required - incorrect username or password")
        || (line.contains("docker pull failed") && line.contains("authentication required"))
    {
        Some(("Pull service container", "Docker pull failed because authentication was required"))
    } else if line.contains("docker pull failed") {
        Some(("Pull service container", "Docker pull failed"))
    } else {
        None
    }
}

// A commit can also have deployments, dispatches or a fork's PR. Only
// delivery CI on the armed head can authorize a failed-jobs POST.
fn delivery_run(run: &Value, repo: &str, branch: &str, sha: &str, id: u64) -> bool {
    let same_repo = |key: &str| run[key]["full_name"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(repo));
    run["id"] == id && run["head_sha"] == sha && run["head_branch"] == branch
        && same_repo("repository") && same_repo("head_repository") && run["name"] == "CI"
        && matches!((run["event"].as_str(), run["path"].as_str()),
            (Some("push" | "pull_request"), Some(".github/workflows/ci.yml" | ".github/workflows/ci.yaml"))
            | (Some("push"), Some(".github/workflows/lane.yml" | ".github/workflows/lane.yaml")))
}

/// Match the complete set of red checks to their Actions jobs, including
/// siblings after the first red. Missing or inconsistent evidence stays red.
pub(super) fn classify(cwd: &Path, repo: &str, branch: &str, sha: &str, url: &str) -> Option<CiStatus> {
    let prefix = format!("https://github.com/{repo}/actions/runs/");
    if !url.starts_with(&prefix) {
        return None;
    }
    let binary = crate::github_repo::gh_binary();
    let read = |path: String| {
        let response = gh_api_get(&format!("repos/{repo}/{path}"), cwd, &binary);
        response.success.then(|| serde_json::from_slice::<Value>(&response.stdout).ok()).flatten()
    };
    let output = fetch_branch_ci(sha, cwd, repo, &binary);
    let response: Value = serde_json::from_slice(&output.stdout).ok()?;
    let checks = response["check_runs"].as_array()?;
    if !output.success || response["total_count"].as_u64()? != checks.len() as u64 {
        return None;
    }
    let (latest, _) = select_latest_check_runs(checks);
    let mut failed = BTreeMap::<u64, BTreeMap<&str, &Value>>::new();
    for check in latest.into_iter().filter(|check| check_run_failed(check)) {
        let id = check_run_workflow_id(check)?.parse().ok()?;
        let job = check["html_url"].as_str()?;
        if !job.starts_with(&prefix) || failed.entry(id).or_default().insert(job, check).is_some() {
            return None;
        }
    }
    if !failed.values().any(|checks| checks.contains_key(url)) {
        return None;
    }
    let mut runs = Vec::new();
    let mut detail = None;
    let mut pending = false;
    for (id, mut checks) in failed {
        let run = read(format!("actions/runs/{id}"))?;
        let authorized = delivery_run(&run, repo, branch, sha, id);
        let response = read(format!("actions/runs/{id}/jobs"))?;
        let jobs = response["jobs"].as_array()?;
        if response["total_count"].as_u64()? != jobs.len() as u64 {
            return None;
        }
        let mut attempt = None;
        for job in jobs {
            if job["head_sha"] != sha || job["run_id"] != id {
                return None;
            }
            if matches!(job["status"].as_str(), Some("in_progress" | "queued" | "waiting" | "pending")) {
                pending = true;
                continue;
            }
            if matches!(job["conclusion"].as_str()?, "success" | "skipped" | "neutral" | "cancelled") {
                continue;
            }
            if !check_run_failed(job) {
                return None;
            }
            let check = checks.remove(job["html_url"].as_str()?)?;
            let number = job["run_attempt"].as_u64()?;
            if number == 0 || run["run_attempt"] != number || attempt.replace(number).is_some_and(|prior| prior != number) {
                return None;
            }
            let steps = job["steps"].as_array()?.iter().filter(|step| check_run_failed(step))
                .map(|step| step["name"].as_str()).collect::<Option<Vec<_>>>()?;
            let code = steps.iter().find(|step| !setup(step)).copied();
            if let Some(step) = code {
                let label = if step.starts_with("Run tests") { "Run tests" } else { "Application step failed" };
                return Some(CiStatus::Red { sha: sha.into(), detail: Some(label.into()) });
            }
            if detail.is_some() && !steps.is_empty() {
                continue;
            }
            let check_id = check["id"].as_u64()?;
            let annotations = read(format!("check-runs/{check_id}/annotations"));
            let message = annotations.as_ref().and_then(Value::as_array)
                .and_then(|rows| rows.iter().find(|a| a["annotation_level"] == "failure"))
                .and_then(|a| a["message"].as_str())
                .or_else(|| check.pointer("/output/summary").and_then(Value::as_str))
                .unwrap_or_default();
            let reason = cause(message);
            let step = steps.first().copied().or_else(|| reason.map(|(step, _)| step))?;
            if authorized {
                detail = Some(match reason {
                    Some((_, line)) => format!("{step} — {line}"),
                    None => step.to_owned(),
                });
            }
        }
        if !pending {
            if !checks.is_empty() || run["status"] != "completed" || run["conclusion"] != "failure" {
                return None;
            }
            if authorized {
                runs.push((id, attempt?));
            }
        }
    }
    if pending {
        return Some(CiStatus::Pending);
    }
    Some(CiStatus::Infrastructure { sha: sha.into(), repo: repo.into(), runs, detail: detail? })
}
