//! Only the armed retry may act on runner failures. Admission remains red.
use super::{check_run_failed, check_run_workflow_id, fetch_branch_ci, gh_api_get, is_test_check_run, select_latest_check_runs};
use crate::factory_ci_retry::CiStatus;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

fn setup(step: &str) -> bool {
    matches!(step, "Initialize containers" | "Set up job" | "Pull service container" | "Runner lost")
}

// Without a failed step only a known runner diagnostic identifies setup.
fn setup_from_error(line: &str) -> Option<&'static str> {
    let line = line.to_ascii_lowercase();
    if line.contains("runner lost communication with the server") {
        Some("Runner lost")
    } else if line.contains("toomanyrequests") || line.contains("docker pull failed")
        || line.contains("authentication required - incorrect username or password")
    {
        Some("Pull service container")
    } else {
        None
    }
}

// Redact before truncation, including quoted values, prefixed registry
// variables, URL userinfo and query strings. Keep the surrounding error.
fn diagnostic(line: &str) -> String {
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?ix)
            \S* (?: :// | @ ) \S*
            | (?:authorization|cookie) \s* : .*
            | (?:basic|bearer|token) \s+ \S+
            | (?: [\w.-]+ ["']? \s* = | [\w.-]*(?:password|passwd|secret|token|api[_-]?key|auth) ["']? \s* : )
              \s* (?: "(?:\\.|[^"\\])*"? | '(?:\\.|[^'\\])*'? | \S+ )
        "#).expect("CI diagnostic fields")
    });
    let line = crate::tools::service::agent_search_system::system::redact_known_credentials(line);
    let safe = SENSITIVE.replace_all(&line, "[redacted]");
    let safe = cas_project::ai_enrichment::redact_string(&safe);
    if cas_core::secrets::first_secret(&safe).is_some() {
        return "[redacted]".into();
    }
    safe.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>')).take(180).collect()
}

// A commit can also have deployments, dispatches or a fork's PR. Only
// delivery CI on the armed head can authorize a failed-jobs POST.
fn delivery_run(run: &Value, repo: &str, branch: &str, sha: &str, id: u64) -> bool {
    let same_repo = |key: &str| run[key]["full_name"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(repo));
    run["id"] == id && run["head_sha"] == sha && run["head_branch"] == branch
        && same_repo("repository") && same_repo("head_repository") && run["name"] == "CI"
        && matches!(run["event"].as_str(), Some("push" | "pull_request"))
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
    for check in latest.iter().copied().filter(|check| check_run_failed(check)) {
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
        // A validation job can pass while a sibling fails during setup.
        // Never borrow validation from a different workflow on the same SHA.
        let run_prefix = format!("{prefix}{id}/");
        let authorized = delivery_run(&run, repo, branch, sha, id) && latest.iter().any(|check| {
            (check["conclusion"] == "success" || check_run_failed(check))
                && check["html_url"].as_str().is_some_and(|url| url.starts_with(&run_prefix))
                && check["name"].as_str().is_some_and(|name| is_test_check_run(check, name))
        });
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
            if check["name"].as_str()? != job["name"].as_str()? {
                return None;
            }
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
            let line = annotations.as_ref().and_then(Value::as_array).into_iter().flatten()
                .filter(|row| row["annotation_level"] == "failure")
                .filter_map(|row| row["message"].as_str())
                .chain(check.pointer("/output/summary").and_then(Value::as_str))
                .chain(check.pointer("/output/title").and_then(Value::as_str))
                .flat_map(str::lines).map(str::trim).find(|s| !s.is_empty())
                .unwrap_or("GitHub supplied no error detail");
            let step = steps.first().copied().or_else(|| setup_from_error(line))?;
            if authorized {
                detail = Some(format!("{step} — {}", diagnostic(line)));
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
