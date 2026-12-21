//! Only the armed retry may act on runner failures. Admission remains red.
use super::{check_run_failed, check_run_workflow_id, fetch_branch_ci, gh_api_get, select_latest_check_runs};
use crate::factory_ci_retry::{CiStatus, DeliveryRun};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

fn setup(step: &str) -> bool {
    matches!(step, "Initialize containers" | "Set up job" | "Pull service container" | "Runner lost")
}

fn registry_failure(lowercase: &str) -> Option<&'static str> {
    ["authentication required - incorrect username or password", "toomanyrequests", "docker pull failed"]
        .into_iter().find(|cause| lowercase.contains(*cause))
}

// Without a failed step only a known runner diagnostic identifies setup.
fn setup_from_error(line: &str) -> Option<&'static str> {
    let line = line.to_ascii_lowercase();
    if line.contains("runner lost communication with the server") {
        Some("Runner lost")
    } else if registry_failure(&line).is_some() {
        Some("Pull service container")
    } else {
        None
    }
}

// Keep only the plain cause. The entire structured suffix (including
// spaced assignments, quoted values, headers and URLs) is untrusted.
fn diagnostic(line: &str) -> String {
    static WRAPPER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:error(?: response from daemon)?:\s*)+").unwrap()
    });
    static AUTH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:basic|bearer|token)\b").unwrap()
    });
    let line = WRAPPER.find(line).map_or(line, |prefix| &line[prefix.end()..]);
    // Docker can quote a registry URL before the error. Only emit a known
    // constant from that suffix, never the URL or arbitrary text following it.
    if let Some((_, suffix)) = line.split_once("://")
        && let Some(cause) = registry_failure(&suffix.to_ascii_lowercase())
    {
        return cause.into();
    }
    let line = AUTH.splitn(line, 2).next().unwrap_or_default();
    let end = line.find([':', '=', '@', '/', '"', '\'', '`']).unwrap_or(line.len());
    let mut cause = line[..end].trim_end();
    if line[end..].starts_with(['=', '@', '/']) || line[end..].starts_with("://") {
        cause = cause.rsplit_once(char::is_whitespace).map_or("", |(prefix, _)| prefix.trim_end());
    }
    let safe = crate::tools::service::agent_search_system::system::redact_known_credentials(cause);
    if safe.is_empty() || cas_core::secrets::first_secret(&safe).is_some() {
        return "[redacted]".into();
    }
    safe.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>')).take(180).collect()
}

fn complete<'a>(page: &'a Value, key: &str) -> Option<&'a [Value]> {
    let values = page[key].as_array()?;
    (page["total_count"].as_u64()? == values.len() as u64).then_some(values)
}

fn on_head(run: &Value, repo: &str, branch: &str, sha: &str) -> bool {
    let same_repo = |key: &str| run[key]["full_name"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(repo));
    run["head_sha"] == sha && run["head_branch"] == branch
        && same_repo("repository") && same_repo("head_repository")
        && matches!(run["event"].as_str(), Some("push" | "pull_request"))
}

/// Resolve the delivery selector once at admission. A later run with the
/// same display name or a check URL from a sibling cannot acquire this grant.
pub(in super::super) fn bind_delivery(cwd: &Path, branch: &str, sha: &str) -> Option<DeliveryRun> {
    let binary = crate::github_repo::gh_binary();
    let repo = crate::github_repo::resolve_origin(cwd, &binary, super::BRANCH_CI_LOOKUP_TIMEOUT).ok()?.canonical;
    let read = |path: &str| {
        let output = gh_api_get(&format!("repos/{repo}/actions/{path}"), cwd, &binary);
        output.success.then(|| serde_json::from_slice::<Value>(&output.stdout).ok()).flatten()
    };
    let registry = read("workflows")?;
    // Several workflows can be named CI. Only one may have run on this head.
    let workflows = complete(&registry, "workflows")?.iter()
        .filter(|w| w["name"] == "CI")
        .map(|w| w["id"].as_u64().filter(|id| *id > 0))
        .collect::<Option<Vec<_>>>()?;
    if workflows.is_empty() { return None; }
    let page = read(&format!("runs?head_sha={sha}"))?;
    let mut selected = None;
    for run in complete(&page, "workflow_runs")? {
        let workflow_id = run["workflow_id"].as_u64()?;
        if workflows.contains(&workflow_id) && on_head(run, &repo, branch, sha) {
            if selected.is_some() { return None; }
            selected = Some((workflow_id, run));
        }
    }
    let (workflow_id, run) = selected?;
    let id = run["id"].as_u64()?;
    let attempt = run["run_attempt"].as_u64()?;
    if id == 0 || attempt == 0
        || run["html_url"] != format!("https://github.com/{repo}/actions/runs/{id}") {
        return None;
    }
    Some(DeliveryRun { repo, workflow_id, run: id, attempt, event: run["event"].as_str()?.into() })
}

/// Match the complete set of red checks to their Actions jobs, including
/// siblings after the first red. Missing or inconsistent evidence stays red.
pub(super) fn classify(cwd: &Path, bound: &DeliveryRun, branch: &str, sha: &str, url: &str) -> Option<CiStatus> {
    let repo = &bound.repo;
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
    let checks = complete(&response, "check_runs")?;
    if !output.success {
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
    let mut delivery = bound.clone();
    let mut detail = None;
    let mut pending = false;
    for (id, mut checks) in failed {
        let authorized = id == bound.run;
        let response = read(format!("actions/runs/{id}/jobs"))?;
        let jobs = complete(&response, "jobs")?;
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
            if number == 0 || attempt.replace(number).is_some_and(|prior| prior != number) {
                return None;
            }
            let steps = job["steps"].as_array()?.iter().filter(|step| check_run_failed(step))
                .map(|step| step["name"].as_str()).collect::<Option<Vec<_>>>()?;
            let code = steps.iter().find(|step| !setup(step)).copied();
            if let Some(step) = code {
                let label = if step.starts_with("Run tests") { "Run tests" } else { "Application step failed" };
                return Some(CiStatus::Red { sha: sha.into(), detail: Some(label.into()) });
            }
            if (detail.is_some() || !authorized) && !steps.is_empty() {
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
        if !pending && !checks.is_empty() {
            return None;
        }
        if authorized {
            delivery.attempt = attempt?;
        }
    }
    if pending {
        return Some(CiStatus::Pending);
    }
    let detail = detail?;
    let run = read(format!("actions/runs/{}", bound.run))?;
    if !on_head(&run, repo, branch, sha) || run["workflow_id"] != bound.workflow_id
        || run["id"] != bound.run || run["run_attempt"] != delivery.attempt || run["event"] != bound.event
        || run["html_url"] != format!("{prefix}{}", bound.run)
        || run["status"] != "completed" || run["conclusion"] != "failure" {
        return None;
    }
    Some(CiStatus::Infrastructure { sha: sha.into(), delivery, detail })
}
