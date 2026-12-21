//! Only the armed retry may act on runner failures. Admission remains red.
use super::{check_run_failed, check_run_workflow_id, fetch_branch_ci, gh_api_get, redact_stderr_line, select_latest_check_runs};
use crate::factory_ci_retry::CiStatus;
use serde_json::Value;
use std::path::Path;

// Steps and annotations are untrusted workflow output, including in a wake.
fn diagnostic(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|s| !s.is_empty()).unwrap_or("");
    let line = cas_project::ai_enrichment::redact_string(&redact_stderr_line(line));
    line.split_whitespace()
        .map(|word| if word.contains("://") { "[URL]" } else { word })
        .collect::<Vec<_>>().join(" ")
        .chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>'))
        .take(180).collect()
}

fn setup(step: &str) -> bool {
    matches!(step, "Initialize containers" | "Set up job" | "Pull service container" | "Runner lost")
}

/// Require complete, matching Actions jobs for *all* failed checks, including
/// siblings after the first red. A failing application step beats any registry
/// error text (tests can themselves exercise authentication).
pub(super) fn classify(cwd: &Path, repo: &str, sha: &str, url: &str) -> Option<CiStatus> {
    if !url.contains("/actions/runs/") {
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
    if !output.success || response["total_count"].as_u64().is_some_and(|n| n > checks.len() as u64) {
        return None;
    }
    let (latest, _) = select_latest_check_runs(checks);
    let failed: Vec<_> = latest.into_iter().filter(|check| check_run_failed(check)).collect();
    if !failed.iter().any(|check| check["html_url"] == url) {
        return None;
    }
    let mut runs = Vec::new();
    let mut detail = None;
    for check in &failed {
        let id = check_run_workflow_id(check)?.parse::<u64>().ok()?;
        if runs.iter().any(|&(run, _)| run == id) {
            continue;
        }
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
            if matches!(job["conclusion"].as_str()?, "success" | "skipped" | "neutral" | "cancelled") {
                continue;
            }
            let check = failed.iter().find(|check| check["html_url"] == job["html_url"])?;
            let number = job["run_attempt"].as_u64()?;
            if number == 0 || attempt.replace(number).is_some_and(|prior| prior != number) {
                return None;
            }
            let mut steps = job["steps"].as_array()?.iter()
                .filter(|step| check_run_failed(step))
                .map(|step| step["name"].as_str()).collect::<Option<Vec<_>>>()?;
            let code = steps.iter().find(|step| !setup(step)).copied();
            if detail.is_some() && code.is_none() && !steps.is_empty() {
                continue;
            }
            let check_id = check["id"].as_u64()?;
            let annotations = read(format!("check-runs/{check_id}/annotations"));
            let message = annotations.as_ref().and_then(Value::as_array)
                .and_then(|rows| rows.iter().find(|a| a["annotation_level"] == "failure"))
                .and_then(|a| a["message"].as_str())
                .or_else(|| check.pointer("/output/summary").and_then(Value::as_str))
                .unwrap_or_default();
            let line = diagnostic(message);
            let step = code.or_else(|| steps.pop()).or_else(|| {
                let lower = line.to_ascii_lowercase();
                if lower.contains("runner lost communication with the server") {
                    Some("Runner lost")
                } else if lower.contains("docker pull failed") || lower.contains("toomanyrequests") {
                    Some("Pull service container")
                } else {
                    None
                }
            })?;
            let mut evidence = diagnostic(step);
            if !line.is_empty() {
                evidence.push_str(&format!(" — {line}"));
            }
            if code.is_some() {
                return Some(CiStatus::Red { sha: sha.into(), detail: Some(evidence) });
            }
            detail = Some(evidence);
        }
        if failed.iter().any(|check| check_run_workflow_id(check).and_then(|s| s.parse().ok()) == Some(id)
            && !jobs.iter().any(|j| check_run_failed(j) && j["html_url"] == check["html_url"])) {
            return None;
        }
        runs.push((id, attempt?));
    }
    Some(CiStatus::Infrastructure { repo: repo.into(), runs, detail: detail? })
}
