//! Measurements only. GitHub captures feed the nightly window's CI and delivery
//! timings; missing or truncated sources remain unknown. Park cohorts follow the
//! cas-15dd baseline clock.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use crate::bounded_process::Command;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Measure, unknown};

#[derive(Debug, Serialize)]
pub(super) struct Sensors {
    pub park_to_train_merge: Measure<ParkLatency>,
}
impl Default for Sensors {
    fn default() -> Self {
        Self { park_to_train_merge: unknown("park history not read") }
    }
}

/// The retained Actions jobs of one capture. Older captures carry more fields.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Jobs {
    #[serde(default)]
    timings: Option<Vec<JobTiming>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct JobTiming {
    pub job_id: u64,
    pub run_id: u64,
    pub head_sha: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub run_attempt: Option<u64>,
    #[serde(default)]
    pub runner_pool: Option<String>,
    #[serde(default)]
    pub run_created_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkflowTiming {
    pub id: u64,
    pub path: String,
    pub event: String,
    pub branch: String,
    pub head: String,
    pub created: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
    pub success: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PullTiming {
    pub number: u64,
    pub branch: String,
    pub head: String,
    pub opened: DateTime<Utc>,
    pub merged: DateTime<Utc>,
    pub enqueued: Measure<Vec<DateTime<Utc>>>,
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Park {
    pub task_id: String,
    pub parked_at: DateTime<Utc>,
    /// A precise note or relay. Keep the historical relay refinement above
    /// for existing reports, even when it moved an exact park forward.
    #[serde(skip)]
    pub precise_at: Option<DateTime<Utc>>,
    source: String,
}
#[derive(Debug, Serialize)]
struct Pair {
    task_id: String,
    parked_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    /// The origin ref that contains a delivery this host never saw merge.
    landed_on: Option<String>,
    minutes: Option<f64>,
    source: String,
}
#[derive(Debug, Default, Serialize)]
pub(super) struct ParkLatency {
    pub(super) first_parks: usize,
    pub(super) merged: usize,
    unmatched: usize,
    /// Merged by a peer or a PR: counted, but this host has no landing time.
    untimed: usize,
    median_minutes: Option<f64>,
    p90_minutes: Option<f64>,
    captured_at: DateTime<Utc>,
    pairs: Vec<Pair>,
}

fn time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|t| t.with_timezone(&Utc))
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|t| t.and_utc())
        })
}
fn in_window(at: DateTime<Utc>, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
    from <= at && at < to
}
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(name))
        .map(|s| s.trim_end_matches(']'))
}
fn attribute<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_once(&format!("{name}=\""))?.1.split('"').next()
}

pub(super) fn parks(db: &rusqlite::Connection) -> Result<Vec<Park>> {
    // Keep the first park's precision bound independent of the legacy
    // parked_at, which even an anchor-advance notification can refine.
    let mut found = BTreeMap::new();
    let mut stmt = db.prepare("SELECT id, notes FROM tasks")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (task, notes) = row?;
        let mut first: Option<DateTime<Utc>> = None;
        let mut precise_at = None;
        for line in notes.lines() {
            if line.get(17..).is_some_and(|tail| {
                tail.starts_with("] Close rejected:")
                    && tail.contains("Task parked as awaiting_merge;")
            }) && let Some(at) = line
                .get(1..17)
                .and_then(|s| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").ok())
                .map(|s| s.and_utc())
            {
                let exact = field(line, "parked_at=")
                    .and_then(time)
                    .filter(|t| *t >= at && *t < at + Duration::minutes(1));
                let parked = exact.unwrap_or(at);
                if first.is_none_or(|prior| parked < prior) {
                    first = Some(parked);
                    precise_at = exact;
                }
            }
        }
        if let Some(parked_at) = first {
            let bound = precise_at.unwrap_or(parked_at + Duration::minutes(1));
            let park = Park { task_id: task, parked_at, precise_at, source: "canonical task park note".into() };
            found.insert(park.task_id.clone(), (park, bound));
        }
    }
    // Same retained relay seam and second-precision refinement as cas-15dd.
    let mut stmt = db.prepare("SELECT id, prompt FROM prompt_queue WHERE prompt LIKE '%<task-lifecycle transition=\"task_awaiting_merge\"%'")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, prompt) = row?;
        let Some(tag) = prompt
            .split("<task-lifecycle")
            .nth(1)
            .and_then(|s| s.split('>').next())
        else {
            continue;
        };
        let (Some(task), Some(at)) = (
            attribute(tag, "task_id"),
            attribute(tag, "occurrence").and_then(time),
        ) else {
            continue;
        };
        let (row, bound) = found.entry(task.into()).or_insert_with(|| (Park {
            task_id: task.into(),
            parked_at: at,
            precise_at: None,
            source: format!("task_awaiting_merge relay #{id}"),
        }, DateTime::<Utc>::MAX_UTC));
        if attribute(tag, "transition") == Some("task_awaiting_merge")
            && attribute(tag, "new") == Some("awaiting_merge")
            && let Some(old) = attribute(tag, "old")
            && at < *bound
        {
            // Awaiting → awaiting proves the task was already parked. A
            // later re-park cannot establish when that first park occurred.
            *bound = at;
            row.precise_at = (old != "awaiting_merge").then_some(at);
        }
        if at < row.parked_at
            || (row.source.starts_with("canonical") && at < row.parked_at + Duration::minutes(1))
        {
            row.parked_at = at;
            row.source = format!("task_awaiting_merge relay #{id}");
        }
    }
    Ok(found.into_values().map(|(park, _)| park).collect())
}

/// Every observed delivery merge, oldest first, whichever branch the delivery
/// targeted: an epic, or main since deliveries land there directly.
pub(super) fn merges(db: &rusqlite::Connection) -> Result<Vec<(String, DateTime<Utc>)>> {
    let mut stmt = db.prepare("SELECT task_id, created_at FROM observed_delivery_merges ORDER BY created_at")?;
    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .map(|row| {
            let (task, at) = row?;
            Ok((task, time(&at).context("invalid merge timestamp")?))
        })
        .collect()
}

/// The fetched origin target that gained this task's current delivery after its
/// park, whoever merged it. Reads local refs only.
fn origin_landing(db: &rusqlite::Connection, repo: &Path, park: &Park) -> Result<Option<String>> {
    use crate::mcp::tools::core::task::repo_context::repo_answers_to;
    let deliverables: String = db.query_row("SELECT deliverables FROM tasks WHERE id=?1", [&park.task_id], |r| r.get(0))?;
    let delivery: cas_types::TaskDeliverables = serde_json::from_str(&deliverables).unwrap_or_default();
    let (Some(anchor), Some(target)) = (delivery.factory_branch_anchor, delivery.work_target) else {
        return Ok(None);
    };
    if !repo_answers_to(repo, &target.repo_selector) {
        return Ok(None);
    }
    let landed_on = format!("origin/{}", target.target_branch);
    let tip = format!("refs/remotes/{landed_on}");
    let contains = |commit: &str| crate::git_evidence::git_commit_is_ancestor(repo, &anchor, commit);
    if !contains(&tip) {
        return Ok(None);
    }
    // Work already on the target when it parked did not land from this park.
    let before = format!("--before={}", park.parked_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let Some(at_park) = super::git_output(repo, &["rev-list", "--first-parent", "-1", &before, &tip]) else {
        return Ok(None);
    };
    Ok((at_park.is_empty() || !contains(&at_park)).then_some(landed_on))
}

fn latency(
    parks: &[Park],
    merges: &[(String, DateTime<Utc>)],
    mut origin_landing: impl FnMut(&Park) -> Option<String>,
    captured_at: DateTime<Utc>,
) -> ParkLatency {
    let pairs: Vec<_> = parks
        .iter()
        .map(|p| {
            let merged_at = merges
                .iter()
                .filter(|(task, at)| task == &p.task_id && *at >= p.parked_at && *at <= captured_at)
                .map(|(_, at)| *at)
                .min();
            let landed_on = if merged_at.is_none() { origin_landing(p) } else { None };
            Pair {
                task_id: p.task_id.clone(),
                parked_at: p.parked_at,
                merged_at,
                landed_on,
                minutes: merged_at
                    .map(|at| (at - p.parked_at).num_milliseconds() as f64 / 60_000.0),
                source: p.source.clone(),
            }
        })
        .collect();
    let mut minutes: Vec<_> = pairs.iter().filter_map(|p| p.minutes).collect();
    minutes.sort_by(f64::total_cmp);
    let n = minutes.len();
    let untimed = pairs.iter().filter(|p| p.landed_on.is_some()).count();
    ParkLatency {
        first_parks: pairs.len(),
        merged: n + untimed,
        unmatched: pairs.len() - n - untimed,
        untimed,
        median_minutes: (n > 0).then(|| (minutes[(n - 1) / 2] + minutes[n / 2]) / 2.0),
        p90_minutes: (n > 0).then(|| minutes[(9 * n).div_ceil(10) - 1]),
        captured_at,
        pairs,
    }
}
pub(super) fn local(root: &Path, from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>) -> Sensors {
    let Some(from) = from else {
        return Sensors { park_to_train_merge: unknown("release window has no start") };
    };
    let captured = Utc::now();
    let result = (|| -> Result<_> {
        let db =
            crate::qa_batch::release_close::read_connection(root).map_err(anyhow::Error::msg)?;
        db.execute_batch("BEGIN")?;
        let parks = parks(&db)?
            .into_iter()
            .filter(|p| in_window(p.parked_at, from, to.unwrap_or(captured)))
            .collect::<Vec<_>>();
        anyhow::ensure!(
            !parks.is_empty(),
            "no retained first parks in this release window"
        );
        let repo = root.parent().context("project checkout unavailable")?;
        Ok(latency(&parks, &merges(&db)?, |park| origin_landing(&db, repo, park).ok().flatten(), captured))
    })();
    Sensors {
        park_to_train_merge: result.map_or_else(|e| unknown(format!("park/merge history: {e}")), Measure::Known),
    }
}

fn json(path: &str) -> Result<Value> {
    let program = std::env::var_os(crate::github_issue_attach::GH_BIN_ENV)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gh".into());
    let output = crate::gh_budget::output(
        Command::new(program)
            .args(["api", path])
            .env("GH_PROMPT_DISABLED", "1"),
        std::time::Duration::from_secs(20),
    )?;
    if !output.status.success() {
        bail!("GitHub {path}: {}", output.status)
    }
    serde_json::from_slice(&output.stdout).context("GitHub JSON")
}
pub(super) fn pages(path: &str, key: Option<&str>) -> Result<Vec<Value>> {
    let mut rows = vec![];
    for page in 1..=100 {
        let value = json(
            &format!(
                "{path}{}per_page=100&page={page}",
                if path.contains('?') { '&' } else { '?' }
            ),
        )?;
        let batch = key
            .map_or(&value, |k| &value[k])
            .as_array()
            .context("GitHub collection missing")?;
        rows.extend(batch.iter().cloned());
        if let Some(total) = value.get("total_count").and_then(Value::as_u64) {
            // GitHub Actions caps filtered run queries at 1000 results.
            if key == Some("workflow_runs") && total >= 1000 {
                bail!("Actions window reaches 1000-run cap; narrow the release capture")
            }
            if rows.len() == total as usize {
                return Ok(rows);
            }
            if rows.len() > total as usize || batch.is_empty() {
                bail!("GitHub pagination changed/truncated")
            }
        } else if batch.len() < 100 {
            return Ok(rows);
        }
    }
    bail!("GitHub pagination exceeds 100 pages")
}
pub(super) fn actions_runs(
    repo: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Value>> {
    // Subdivide busy release intervals instead of silently dropping runs at
    // GitHub's 1000-result Actions search limit.
    let mut windows = vec![(from, to)];
    let mut runs = vec![];
    while let Some((start, end)) = windows.pop() {
        let path = format!(
            "repos/{repo}/actions/runs?created={}..{}",
            start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        );
        let first = json(&format!("{path}&per_page=100&page=1"))?;
        let total = first["total_count"].as_u64().context("run total missing")?;
        if total >= 1000 {
            anyhow::ensure!(
                (end - start).num_seconds() > 1,
                "Actions search cap within a single second"
            );
            let middle = start + Duration::seconds((end - start).num_seconds() / 2);
            windows.extend([(start, middle), (middle, end)]);
        } else {
            runs.extend(pages(&path, Some("workflow_runs"))?);
        }
    }
    Ok(runs)
}

fn workflow_timings(runs: &[Value], from: DateTime<Utc>, to: DateTime<Utc>) -> WorkflowCapture {
    let rows = runs.iter().filter_map(|run| {
        let created = time(run["created_at"].as_str()?)?;
        if !in_window(created, from, to) {
            return None;
        }
        let path = run["path"].as_str()?;
        let event = run["event"].as_str()?;
        if !matches!((path, event),
            (".github/workflows/lane.yml", "push") |
            (".github/workflows/full-validation.yml" | ".github/workflows/ci.yml", "merge_group")) {
            return None;
        }
        Some(WorkflowTiming {
            id: run["id"].as_u64()?, path: path.into(), event: event.into(),
            branch: run["head_branch"].as_str()?.into(), head: run["head_sha"].as_str()?.into(),
            created,
            finished: (run["status"] == "completed")
                .then(|| run["updated_at"].as_str().and_then(time)).flatten(),
            success: run["conclusion"] == "success",
        })
    }).collect();
    WorkflowCapture { from, rows }
}

pub(super) fn runner_pool(job: &Value) -> Option<String> {
    let labels: BTreeSet<_> = job["labels"].as_array()?.iter().filter_map(Value::as_str).collect();
    let group = job["runner_group_name"].as_str().filter(|group| !group.is_empty());
    if labels.contains("self-hosted") {
        let selectors: Vec<_> = labels.iter().copied().filter(|label| !matches!(
            label.to_ascii_lowercase().as_str(), "self-hosted" | "linux" | "windows" | "macos" | "x64" | "arm" | "arm64"
        )).collect();
        return if selectors.is_empty() {
            group.map(|group| format!("self-hosted:{group}"))
        } else {
            Some(format!("self-hosted:{}", selectors.join("+")))
        };
    }
    if labels.iter().any(|label| label.starts_with("macos-")) {
        Some("github-hosted:macos".into())
    } else if group == Some("GitHub Actions")
        || labels.iter().any(|label| label.starts_with("ubuntu-") || label.starts_with("windows-")) {
        Some("github-hosted".into())
    } else {
        group.map(str::to_owned)
    }
}

fn job_timings(repo: &str, from: DateTime<Utc>, to: DateTime<Utc>, runs: &[Value]) -> Result<Vec<JobTiming>> {
    let mut out = vec![];
    let (mut seen_runs, mut seen) = (BTreeSet::new(), BTreeSet::new());
    for run in runs {
        let created = run["created_at"]
            .as_str()
            .and_then(time)
            .context("run creation timestamp missing")?;
        if !in_window(created, from, to) {
            continue;
        }
        let id = run["id"].as_u64().context("run ID missing")?;
        if !seen_runs.insert(id) {
            continue;
        }
        for job in pages(&format!("repos/{repo}/actions/runs/{id}/jobs?filter=all"), Some("jobs"))? {
            let job_id = job["id"].as_u64().context("job ID missing")?;
            if !seen.insert(job_id) {
                continue;
            }
            out.push(JobTiming {
                job_id, run_id: id, run_created_at: Some(created), head_sha: job["head_sha"].as_str().or_else(|| run["head_sha"].as_str()).map(str::to_owned),
                name: job["name"].as_str().map(str::to_owned),
                run_attempt: job["run_attempt"].as_u64().or_else(|| (run["run_attempt"] == 1).then_some(1)),
                runner_pool: runner_pool(&job),
                created_at: job["created_at"].as_str().and_then(time),
                started_at: job["started_at"].as_str().and_then(time),
                completed_at: job["completed_at"].as_str().and_then(time),
            });
        }
    }
    Ok(out)
}

fn pulls(repo: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<PullTiming>> {
    let mut found = BTreeMap::new();
    for page in 1..=100 {
        let rows = json(&format!(
            "repos/{repo}/pulls?state=closed&base=main&sort=updated&direction=desc&per_page=100&page={page}"
        ))?;
        let rows = rows.as_array().context("GitHub pull request collection missing")?;
        for row in rows {
            let Some(merged) = row["merged_at"].as_str().and_then(time).filter(|at| in_window(*at, from, to)) else { continue };
            let branch = row["head"]["ref"].as_str().context("pull request branch missing")?;
            if !branch.starts_with("factory/") || row["head"]["repo"]["full_name"].as_str() != Some(repo) {
                continue;
            }
            let number = row["number"].as_u64().context("pull request number missing")?;
            let opened = row["created_at"].as_str().and_then(time).context("pull request creation missing")?;
            let head = row["head"]["sha"].as_str().context("pull request head missing")?;
            let enqueued = pages(&format!("repos/{repo}/issues/{number}/timeline"), None)
                .and_then(|events| events.iter()
                    .filter(|event| event["event"] == "added_to_merge_queue")
                    .map(|event| event["created_at"].as_str().and_then(time).context("queue entry timestamp missing"))
                    .collect())
                .map_or_else(|error| unknown(error.to_string()), Measure::Known);
            found.insert(number, PullTiming { number, branch: branch.into(), head: head.into(), opened, merged, enqueued });
        }
        if rows.len() < 100 || rows.last().and_then(|row| row["updated_at"].as_str()).and_then(time).is_some_and(|at| at < from) {
            return Ok(found.into_values().collect());
        }
    }
    bail!("GitHub pull request pagination did not reach the window")
}
#[derive(Serialize, Deserialize)]
struct Capture {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    captured_at: DateTime<Utc>,
    actions_repo: Option<String>,
    runners: Measure<Jobs>,
    #[serde(default)]
    pulls: Option<Measure<Vec<PullTiming>>>,
    #[serde(default)]
    workflows: Option<Measure<WorkflowCapture>>,
}

#[derive(Serialize, Deserialize)]
struct WorkflowCapture {
    from: DateTime<Utc>,
    rows: Vec<WorkflowTiming>,
}
pub(super) struct RecordedCi {
    pub jobs: Vec<JobTiming>,
    pub covered: Vec<(DateTime<Utc>,DateTime<Utc>)>,
    pub captured_at: DateTime<Utc>,
}

fn captures(root: &Path, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Capture>> {
    let repo = crate::github_issue_attach::default_repo_for(root);
    let mut captures = vec![];
    for path in std::fs::read_dir(root.join("ledger-sensors"))? {
        let path = path?.path();
        if path.extension().is_none_or(|ext| ext != "json") { continue }
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(capture) = serde_json::from_slice::<Capture>(&bytes)
            && capture.from < to && capture.to > from && capture.actions_repo == repo {
            captures.push(capture);
        }
    }
    captures.sort_by_key(|capture| capture.captured_at);
    Ok(captures)
}

pub(super) fn recorded_ci(root: &Path, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<RecordedCi> {
    let mut jobs = BTreeMap::new();
    let mut covered = vec![];
    let mut captured_at = None;
    for capture in captures(root, from, to)? {
        if let Measure::Known(runners) = capture.runners && let Some(timings) = runners.timings {
            covered.push((capture.from.max(from),capture.to.min(to)));
            captured_at = Some(capture.captured_at);
            for job in timings { jobs.insert(job.job_id,job); }
        }
    }
    Ok(RecordedCi {jobs:jobs.into_values().collect(),covered,
        captured_at:captured_at.context("no retained Actions job timestamps overlap this window")?})
}

pub(super) struct RecordedDeliveries {
    pub pulls: Vec<PullTiming>,
    pub workflows: Vec<WorkflowTiming>,
    pub pull_coverage: Vec<(DateTime<Utc>, DateTime<Utc>)>,
    pub workflow_coverage: Vec<(DateTime<Utc>, DateTime<Utc>)>,
}

pub(super) fn recorded_deliveries(root: &Path, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<RecordedDeliveries> {
    let (mut pulls, mut workflows) = (BTreeMap::new(), BTreeMap::new());
    let (mut pull_coverage, mut workflow_coverage) = (Vec::new(), Vec::new());
    let mut pull_error = None;
    for capture in captures(root, from - Duration::days(2), to)? {
        if capture.to > from {
            match capture.pulls {
                Some(Measure::Known(rows)) => {
                    pull_coverage.push((capture.from.max(from), capture.to.min(to).min(capture.captured_at)));
                    for pull in rows.into_iter().filter(|pull| in_window(pull.merged, from, to)) {
                        pulls.insert(pull.number, pull);
                    }
                }
                Some(Measure::Unknown { unknown }) => pull_error = Some(unknown),
                None => {}
            }
        }
        if let Some(Measure::Known(workflow)) = capture.workflows {
            workflow_coverage.push((workflow.from, capture.to.min(capture.captured_at)));
            for run in workflow.rows {
                workflows.insert(run.id, run);
            }
        }
    }
    anyhow::ensure!(!pull_coverage.is_empty(), "{}", pull_error.as_deref().unwrap_or("no retained merged-PR capture overlaps this window"));
    Ok(RecordedDeliveries {
        pulls: pulls.into_values().collect(), workflows: workflows.into_values().collect(),
        pull_coverage, workflow_coverage,
    })
}

/// Read this window's Actions jobs, workflow runs and merged pull requests from
/// GitHub and retain them for the nightly window's timings.
pub(super) fn capture(root: &Path, from: DateTime<Utc>, to: DateTime<Utc>) {
    let workflow_from = from - Duration::days(2);
    let actions_repo = crate::github_issue_attach::default_repo_for(root);
    let (runners, workflows) = match actions_repo.as_deref() {
        Some(repo) => match actions_runs(repo, workflow_from, to) {
            Ok(runs) => (
                job_timings(repo, from, to, &runs)
                    .map_or_else(|e| unknown(e.to_string()), |timings| Measure::Known(Jobs { timings: Some(timings) })),
                Some(Measure::Known(workflow_timings(&runs, workflow_from, to))),
            ),
            Err(e) => (unknown(e.to_string()), Some(unknown(e.to_string()))),
        },
        None => (unknown("Actions repository not configured"), None),
    };
    let pulls = actions_repo.as_deref().map(|repo| {
        pulls(repo, from, to).map_or_else(|error| unknown(error.to_string()), Measure::Known)
    });
    let capture = Capture { from, to, captured_at: Utc::now(), actions_repo, runners, pulls, workflows };
    let path = root.join("ledger-sensors").join(format!("{}-{}.json", from.timestamp(), to.timestamp()));
    let write = || -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&capture)?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path.with_extension("tmp"), bytes)?;
        Ok(std::fs::rename(path.with_extension("tmp"), &path)?)
    };
    if let Err(e) = write() {
        tracing::warn!(%e, "ledger sensor capture could not be retained");
    }
}

pub(super) fn render(out: &mut String, sensors: &Sensors) {
    use std::fmt::Write;
    let _ = writeln!(out, "\nFriction sensors");
    let _ = writeln!(out, "  First park to merge: {}", sensors.park_to_train_merge.render(|p|
        format!("{}/{} merged ({} without a recorded landing time), {} unmatched; median {}, p90 {} min (timed merges only; first-park cohort; capture {})", p.merged, p.first_parks, p.untimed, p.unmatched,
            p.median_minutes.map_or_else(|| "unknown: no matched merges".into(), |n| format!("{n:.1}")),
            p.p90_minutes.map_or_else(|| "unknown: no matched merges".into(), |n| format!("{n:.1}")), p.captured_at)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn first_park_cohort_replays_baseline_and_counts_merges_to_main() {
        let captured = time("2026-11-18T12:00:00Z").unwrap();
        let mut captured_parks = vec![];
        let mut merges = vec![];
        for line in include_str!("../../tests/fixtures/ledger-park-baseline.txt")
            .lines()
            .filter(|s| !s.starts_with('#'))
        {
            let cols: Vec<_> = line.split_whitespace().collect();
            let at = DateTime::from_timestamp(cols[2].parse().unwrap(), 0).unwrap();
            if cols[0] == "M" {
                merges.push((cols[1].into(), at));
            } else {
                captured_parks.push(Park {
                    task_id: cols[1].into(),
                    parked_at: at,
                    precise_at: Some(at),
                    source: "cas-15dd capture art-f72d6618".into(),
                });
            }
        }
        // Original independent Python statistics.median / nearest-rank oracle.
        for (start, end, count, merged, median, p90) in [
            (
                "2026-11-03T05:00:00Z",
                "2026-11-10T05:00:00Z",
                415,
                243,
                5.0,
                101.8,
            ),
            (
                "2026-11-10T05:00:00Z",
                "2026-11-17T05:00:00Z",
                399,
                247,
                20.8,
                652.5,
            ),
        ] {
            let cohort: Vec<_> = captured_parks
                .iter()
                .filter(|p| in_window(p.parked_at, time(start).unwrap(), time(end).unwrap()))
                .cloned()
                .collect();
            let measured = latency(&cohort, &merges, |_| None, captured);
            assert_eq!(
                (measured.first_parks, measured.merged, measured.unmatched),
                (count, merged, count - merged)
            );
            assert!((measured.median_minutes.unwrap() - median).abs() < 0.05);
            assert!((measured.p90_minutes.unwrap() - p90).abs() < 0.05);
        }
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE tasks(id TEXT, notes TEXT); CREATE TABLE prompt_queue(id INTEGER, prompt TEXT);
").unwrap();
        db.execute("INSERT INTO tasks VALUES('cas-x', ?)", [concat!(
            "[2026-11-18 10:00] Close rejected: test. Task parked as awaiting_merge; [CAS_PARK origin_machine=prowl parked_at=2026-11-18T10:00:00Z] merge_owner_machine=soundwave\n",
            "[2026-11-18 11:00] Close rejected: repark. Task parked as awaiting_merge;"
        )]).unwrap();
        db.execute("INSERT INTO prompt_queue VALUES(7, ?)", ["<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"cas-x\" occurrence=\"2026-11-18T10:00:25Z\">"]).unwrap();
        let actual = parks(&db).unwrap();
        assert_eq!(actual.len(), 1);
        assert_eq!(actual[0].parked_at, time("2026-11-18T10:00:25Z").unwrap());
        let matched = latency(
            &actual,
            &[
                ("cas-x".into(), time("2026-11-18T09:59:59Z").unwrap()),
                ("cas-x".into(), time("2026-11-18T10:05:25Z").unwrap()),
                ("cas-x".into(), captured),
            ],
            |_| None,
            captured,
        );
        assert_eq!(matched.median_minutes, Some(5.0));

        // The incident: deliveries merged to main, the sensor counted epic merges
        // only, and every release after the switch read "0 of N parks merged".
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut task = cas_types::Task::new("cas-main".into(), "Delivered to main".into());
        task.notes = "[2020-01-01 10:00] Close rejected: test. Task parked as awaiting_merge;".into();
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        crate::store::open_prompt_queue_store(&root).unwrap();
        cas_store::record_observed_delivery_merge(&root, "cas-main", "factory/w", "main", "s1", "m1", "sup").unwrap();
        let measured = local(&root, time("2020-01-01T00:00:00Z"), None);
        let Measure::Known(parked) = measured.park_to_train_merge else { panic!("park history unread") };
        assert_eq!((parked.first_parks, parked.merged), (1, 1));
    }

    /// Parks recorded here, merges made by another clone: only origin knows.
    #[test]
    fn deliveries_landed_by_a_peer_or_a_pr_count_once_and_unlanded_ones_stay_unmatched() {
        let temp = tempfile::tempdir().unwrap();
        let (origin, here, peer) = (temp.path().join("origin.git"), temp.path().join("here"), temp.path().join("peer"));
        let git = |dir: &Path, date: &str, args: &[&str]| {
            let out = Command::new("git").current_dir(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args)
                .env("GIT_COMMITTER_DATE", date).env("GIT_AUTHOR_DATE", date).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let (before, after) = ("2020-01-01T09:00:00Z", "2020-01-01T11:00:00Z");
        git(temp.path(), before, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        git(temp.path(), before, &["clone", "-q", origin.to_str().unwrap(), "here"]);
        git(&here, before, &["checkout", "-q", "-B", "main"]);
        git(&here, before, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&here, before, &["push", "-q", "origin", "main", "main:epic/x"]);
        let root = crate::store::init_cas_dir(&here).unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.set("project.canonical_id", "fixture").unwrap();
        config.save(&root).unwrap();
        crate::store::open_prompt_queue_store(&root).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        for (id, target) in [("peer", "main"), ("pr", "main"), ("both", "main"), ("unmerged", "main"), ("other-target", "epic/x"), ("already", "main")] {
            git(&here, before, &["checkout", "-q", "-b", &format!("factory/{id}"), "main"]);
            git(&here, before, &["commit", "-q", "--allow-empty", "-m", id]);
            git(&here, before, &["push", "-q", "origin", &format!("factory/{id}")]);
            let mut task = cas_types::Task::new(id.into(), id.into());
            task.notes = "[2020-01-01 10:00] Close rejected: test. Task parked as awaiting_merge;".into();
            task.deliverables.factory_branch_anchor = Some(git(&here, before, &["rev-parse", "HEAD"]));
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:fixture".into(), target_branch: target.into(),
            });
            tasks.add(&task).unwrap();
        }
        cas_store::record_observed_delivery_merge(&root, "both", "factory/both", "main", "s", "m", "sup").unwrap();
        let measure = || {
            let Measure::Known(parks) = local(&root, time(before), None).park_to_train_merge else { panic!("park history unread") };
            parks
        };
        assert_eq!((measure().merged, measure().unmatched), (1, 5), "nothing has landed on origin");

        git(temp.path(), before, &["clone", "-q", origin.to_str().unwrap(), "peer"]);
        git(&peer, before, &["merge", "-q", "--no-ff", "-m", "landed before the park", "origin/factory/already"]);
        for id in ["peer", "both", "other-target"] {
            git(&peer, after, &["merge", "-q", "--no-ff", "-m", id, &format!("origin/factory/{id}")]);
        }
        // A PR whose head carries the delivery plus later work, as #2939 did.
        git(&peer, after, &["checkout", "-q", "-b", "hotfix", "origin/factory/pr"]);
        git(&peer, after, &["commit", "-q", "--allow-empty", "-m", "more"]);
        git(&peer, after, &["checkout", "-q", "main"]);
        git(&peer, after, &["merge", "-q", "--no-ff", "-m", "Merge pull request #1", "hotfix"]);
        git(&peer, after, &["push", "-q", "origin", "main"]);
        assert_eq!(measure().merged, 1, "an offline read never fetches");
        git(&here, after, &["fetch", "-q", "origin"]);

        let parks = measure();
        assert_eq!((parks.first_parks, parks.merged, parks.untimed, parks.unmatched), (6, 3, 2, 3));
        let landed: BTreeMap<_, _> = parks.pairs.iter().map(|p| (p.task_id.as_str(), p.landed_on.as_deref())).collect();
        assert_eq!(landed, BTreeMap::from([
            ("already", None), ("both", None), ("other-target", None), ("peer", Some("origin/main")), ("pr", Some("origin/main")), ("unmerged", None),
        ]));
        assert!(parks.pairs.iter().all(|p| p.landed_on.is_none() || p.minutes.is_none()), "no invented landing time");
    }

    #[cfg(unix)]
    #[test]
    fn a_capture_retains_job_and_delivery_timings() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let mut config = crate::config::Config::load(&root).unwrap();
        config.set("history.github_repo", "owner/code").unwrap();
        config.save(&root).unwrap();
        let job = |id, labels, conclusion| {
            json!({"id":id,"name":"suite","runner_name":"GitHub Actions 9","labels":labels,
            "status":"completed","conclusion":conclusion,"created_at":"2026-11-18T10:00:00Z","started_at":"2026-11-18T10:02:00Z","completed_at":"2026-11-18T10:07:00Z","head_sha":"aabbccdd"})
        };
        let fixtures = json!({
            "repos/owner/code/actions/runs": {"total_count":1,"workflow_runs":[{
                "id":10,"created_at":"2026-11-18T10:00:00Z","updated_at":"2026-11-18T10:08:00Z",
                "head_sha":"aabbccdd","head_branch":"factory/fixture","path":".github/workflows/lane.yml",
                "event":"push","status":"completed","conclusion":"success","run_attempt":1}]},
            "repos/owner/code/actions/runs/10/jobs": {"total_count":5,"jobs":[job(11,json!(["ubuntu-latest"]),"failure"),job(12,json!(["ubuntu-latest"]),"cancelled"),
                job(13,json!(["self-hosted"]),"failure"),job(14,json!(["ubuntu-latest"]),"failure"),job(15,json!(["ubuntu-latest"]),"success")]},
            "repos/owner/code/pulls":[{
                "number":17,"head":{"ref":"factory/fixture","sha":"aabbccdd","repo":{"full_name":"owner/code"}},
                "created_at":"2026-11-18T10:09:00Z","merged_at":"2026-11-18T10:30:00Z"}],
            "repos/owner/code/issues/17/timeline":[
                {"event":"added_to_merge_queue","created_at":"2026-11-18T10:10:00Z"},
                {"event":"removed_from_merge_queue","created_at":"2026-11-18T10:30:00Z"}]
        });
        let gh_path = temp.path().join("gh");
        std::fs::write(gh_path.with_extension("json"), fixtures.to_string()).unwrap();
        std::fs::write(
            &gh_path,
            r#"#!/usr/bin/env python3
import json,sys,pathlib
fixtures=json.loads(pathlib.Path(__file__).with_suffix('.json').read_text())
path=sys.argv[2].split('?')[0]
if path not in fixtures: sys.exit(1)
value=fixtures[path]
print(value if isinstance(value,str) else json.dumps(value))
"#,
        )
        .unwrap();
        std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh_path);
        let from = time("2026-11-18T00:00:00Z").unwrap();
        let to = time("2026-11-19T00:00:00Z").unwrap();
        capture(&root, from, to);
        let timing = super::super::time_sinks::ci(&root, (from, to)).unwrap();
        let timing = serde_json::to_value(timing).unwrap();
        assert_eq!(timing["jobs"], 5);
        assert_eq!(timing["queue_minutes"]["total"], 10.0);
        assert_eq!(timing["run_minutes"]["total"], 25.0);
        assert_eq!(timing["missing_queue"], 0);
        assert_eq!(timing["missing_run"], 0);
        let observed = recorded_deliveries(&root, from, to).unwrap();
        assert_eq!(observed.workflows[0].id, 10);
        assert_eq!(observed.pulls[0].number, 17);
        assert_eq!(observed.pulls[0].enqueued, Measure::Known(vec![time("2026-11-18T10:10:00Z").unwrap()]));
    }
}
