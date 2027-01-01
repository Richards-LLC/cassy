//! Measured reference classes and promises in the existing append-only ledger.
use anyhow::{Context, Result, bail};
use cas_store::{
    CheckOutcome, CheckStage, EstimateReference, NewQualityEvent, QualityPayload,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

pub const MIN_REFERENCES: usize = 5;
pub const PIPELINES: &[&str] = &["lane_ci", "train_tip_suite", "merge_queue", "release_publish"];
pub const PIPELINE_WORKFLOWS: &[(&str, &str, &str)] = &[
    ("lane.yml", "push", "lane_ci"),
    ("full-validation.yml", "workflow_dispatch", "train_tip_suite"),
    ("full-validation.yml", "merge_group", "merge_queue"),
    ("ci.yml", "push", "train_tip_suite"),
    ("release.yml", "push", "release_publish"),
];

#[derive(Debug, Serialize)]
pub struct Estimate {
    pub subject_kind: String,
    pub subject: String,
    pub typical_minutes: Option<f64>,
    pub bad_day_minutes: Option<f64>,
    pub evidence_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_source: Option<String>,
    pub references: Vec<EstimateReference>,
    pub calibration: String,
    pub estimate_id: Option<String>,
    pub reference_details: Vec<TaskReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<ActiveEstimate>,
}

#[derive(Debug, Serialize)]
pub struct ActiveEstimate {
    pub observed_at: DateTime<Utc>,
    pub start: Option<ObservedStart>,
    pub typical_finish_at: Option<DateTime<Utc>>,
    pub missing_evidence: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct ObservedStart {
    pub started_at: DateTime<Utc>,
    pub task_id: Option<String>,
    pub run_id: Option<u64>,
    pub run_attempt: Option<u64>,
    pub run_url: Option<String>,
    #[serde(skip)]
    matches_history: bool,
}

#[derive(Debug, Serialize)]
pub struct TaskReference {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
    pub task_type: String,
    pub priority: i32,
    pub risk: Vec<cas_types::TaskRisk>,
    pub files_touched: Option<usize>,
    pub worker_model: Option<String>,
    pub lease_count: usize,
    pub distance: u32,
}

impl Estimate {
    pub fn render(&self) -> String {
        let mut output = match (self.typical_minutes, self.bad_day_minutes) {
            (Some(p50), Some(p90)) => format!(
                "{}: typical {p50:.0} min, bad day {p90:.0} min; {} references ({})",
                self.subject, self.evidence_count, self.calibration
            ),
            _ => format!(
                "{}: uncalibrated: {} references; no measured range",
                self.subject, self.evidence_count
            ),
        };
        if let Some(source) = &self.evidence_source {
            output.push_str(&format!("\n  {source}"));
        }
        if let Some(active) = &self.active {
            if let Some(start) = &active.start {
                output.push_str(&format!("\n  Observed start {}", start.started_at.to_rfc3339()));
                if let Some(url) = &start.run_url {
                    output.push_str(&format!(" ({url})"));
                }
            }
            if let Some(finish) = active.typical_finish_at {
                output.push_str(&format!("\n  Typical finish {}", finish.to_rfc3339()));
            } else {
                output.push_str("\n  Typical finish unknown");
            }
            if !active.missing_evidence.is_empty() {
                output.push_str(&format!("\n  Missing evidence for {}", active.missing_evidence.join(", ")));
            }
        }
        output
    }
}

pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1]
}

fn valid_sha(sha: &str) -> bool {
    (7..=64).contains(&sha.len()) && sha.bytes().all(|c| c.is_ascii_hexdigit())
}

fn active_estimate(start: Result<ObservedStart, &'static str>, typical: Option<f64>) -> ActiveEstimate {
    let observed_at = Utc::now();
    let mut missing_evidence = Vec::new();
    let start = match start {
        Ok(start) if start.started_at <= observed_at => Some(start),
        Ok(_) => {
            missing_evidence.push("valid_start_time");
            None
        }
        Err(evidence) => {
            missing_evidence.push(evidence);
            None
        }
    };
    if typical.is_none() || start.as_ref().is_some_and(|start| !start.matches_history) {
        missing_evidence.push("comparable_duration_history");
    }
    let typical_finish_at = match (&start, typical) {
        (Some(start), Some(minutes)) if start.matches_history => {
            let finish = TimeDelta::try_seconds((minutes * 60.0).round() as i64)
                .and_then(|duration| start.started_at.checked_add_signed(duration));
            if finish.is_none() {
                missing_evidence.push("valid_duration");
            }
            finish.filter(|time| {
                if *time <= observed_at {
                    missing_evidence.push("run_exceeded_typical_duration");
                    return false;
                }
                true
            })
        }
        _ => None,
    };
    ActiveEstimate { observed_at, start, typical_finish_at, missing_evidence }
}

fn task_reference(root: &Path, task: &cas_types::Task) -> TaskReference {
    let agents = crate::store::open_agent_store(root).ok();
    let history = agents
        .as_ref()
        .and_then(|s| s.get_lease_history(&task.id, None).ok())
        .unwrap_or_default();
    let started = history
        .iter()
        .filter(|h| h.event_type == "claimed")
        .min_by_key(|h| h.timestamp);
    let model = started
        .and_then(|h| agents.as_ref()?.get(&h.agent_id).ok())
        .and_then(|a| a.metadata.get("worker_model").cloned());
    let files = crate::store::open_task_store(root)
        .ok()
        .and_then(|s| s.get_execution_state(&task.id).ok().flatten())
        .and_then(|s| {
            s.get("files_touched")
                .and_then(|v| v.as_array())
                .map(Vec::len)
        });
    TaskReference {
        id: task.id.clone(),
        created_at: task.created_at,
        started_at: started.map(|h| h.timestamp),
        closed_at: task.closed_at,
        task_type: task.task_type.to_string(),
        priority: task.priority.0,
        risk: task.risk.clone(),
        files_touched: files,
        worker_model: model,
        lease_count: history.iter().filter(|h| h.event_type == "claimed").count(),
        distance: 0,
    }
}

fn task_minutes(reference: &TaskReference) -> Option<f64> {
    let seconds =
        (reference.closed_at? - reference.started_at.unwrap_or(reference.created_at)).num_seconds();
    (seconds > 0).then_some(seconds as f64 / 60.0)
}

pub fn estimate(
    root: &Path,
    kind: &str,
    subject: &str,
    instance: Option<&str>,
    recipient: &str,
    limit: usize,
    record: bool,
) -> Result<Estimate> {
    if !matches!(kind, "pipeline" | "walk" | "task" | "epic" | "release") {
        bail!("subject kind must be pipeline, walk, task, epic or release");
    }
    if !matches!(recipient, "operator" | "client") {
        bail!("recipient must be operator or client");
    }
    if kind == "pipeline" && record && !instance.is_some_and(valid_sha) {
        bail!(
            "recorded pipeline estimates need a hexadecimal head SHA; use preview for an unbound read"
        );
    }
    let limit = limit.clamp(1, 200);
    let mut details = Vec::new();
    let mut walk_start = None;
    let mut ledger_check = None;
    let mut samples: Vec<EstimateReference> = if matches!(kind, "task" | "epic" | "walk") {
        let store = crate::store::open_task_store(root)?;
        let target_task = store.get(subject)?;
        let target = task_reference(root, &target_task);
        if kind == "walk" {
            if !crate::qa_walk_progress::is_qa_walk_task(&target_task) {
                bail!("walk estimates need a task labelled qa, qa-pass or qa-walk");
            }
            if target_task.status == cas_types::TaskStatus::InProgress
                && target.lease_count == 1
                && let Some(lease) = crate::store::open_agent_store(root)?.get_lease(subject)?
                && lease.is_valid()
                && lease.epoch == 1
                && let Some(started_at) = target.started_at
            {
                walk_start = Some(ObservedStart {
                    started_at,
                    task_id: Some(subject.into()),
                    run_id: None,
                    run_attempt: None,
                    run_url: None,
                    matches_history: true,
                });
            }
        }
        for task in store.list(Some(cas_types::TaskStatus::Closed))? {
            if task.id == subject
                || task.task_type.to_string() != target.task_type
                || task.scope != target_task.scope
                || (kind == "walk" && !crate::qa_walk_progress::is_qa_walk_task(&task))
                || matches!((&task.origin_project,&target_task.origin_project),(Some(a),Some(b)) if a!=b)
            {
                continue;
            }
            let mut reference = task_reference(root, &task);
            if task_minutes(&reference).is_none()
                || (kind == "walk" && reference.lease_count != 1)
            {
                continue;
            }
            // Compare like endpoints; a missing lease timestamp is explicitly shown.
            reference.distance =
                8 * u32::from(reference.started_at.is_some() != target.started_at.is_some())
                    + 4 * u32::from(reference.risk != target.risk)
                    + reference.priority.abs_diff(target.priority)
                    + match (reference.files_touched, target.files_touched) {
                        (Some(a), Some(b)) => a.abs_diff(b).min(8) as u32,
                        (None, None) => 0,
                        _ => 2,
                    }
                    + 2 * u32::from(reference.worker_model != target.worker_model)
                    + reference.lease_count.abs_diff(target.lease_count).min(4) as u32;
            details.push(reference);
        }
        details.sort_by(|a, b| {
            a.distance
                .cmp(&b.distance)
                .then_with(|| b.closed_at.cmp(&a.closed_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        details.truncate(limit);
        details
            .iter()
            .filter_map(|r| {
                Some(EstimateReference {
                    id: r.id.clone(),
                    minutes: task_minutes(r)?,
                })
            })
            .collect()
    } else {
        let stage = if kind == "release" {
            "release_total"
        } else {
            subject
        };
        if kind == "pipeline" && !PIPELINES.contains(&stage) {
            bail!("pipeline must be one of {}", PIPELINES.join(", "));
        }
        ledger_check = Some(stage);
        let now = Utc::now();
        cas_store::quality_check_samples(root, stage, limit)?
            .into_iter()
            .filter(|e| !e.from_cloud && e.occurred_at <= now)
            .filter_map(|e| match e.payload {
                QualityPayload::CheckRun {
                    check_id,
                    outcome: CheckOutcome::Pass,
                    minutes: Some(minutes),
                    ..
                } if check_id == stage && minutes.is_finite() && minutes > 0.0 => {
                    Some(EstimateReference { id: e.id, minutes })
                }
                _ => None,
            })
            .take(limit)
            .collect()
    };
    let count = samples.len();
    let mut sorted: Vec<_> = samples.iter().map(|r| r.minutes).collect();
    sorted.sort_by(f64::total_cmp);
    let typical = (!sorted.is_empty()).then(|| percentile(&sorted, 0.5));
    let bad_day = (!sorted.is_empty()).then(|| percentile(&sorted, 0.9));
    let active = match (kind, instance) {
        ("pipeline", Some(sha)) => Some(active_estimate(pipeline_start(root, subject, sha), typical)),
        ("walk", _) => Some(active_estimate(walk_start.ok_or("active_walk_lease"), typical)),
        _ => None,
    };
    samples.truncate(5);
    details.truncate(5);
    let bound_subject =
        instance.map_or_else(|| subject.to_string(), |id| format!("{subject}:{id}"));
    let mut result = Estimate {
        subject_kind: kind.into(),
        subject: bound_subject.clone(),
        typical_minutes: typical,
        bad_day_minutes: bad_day,
        evidence_count: count,
        evidence_source: ledger_check.map(|check| format!(
            "Local quality ledger, {check}, {count} distinct sample{}", if count == 1 { "" } else { "s" }
        )),
        references: samples,
        calibration: if count < MIN_REFERENCES {
            format!("uncalibrated: {count} references")
        } else {
            "measured successful completions; p50/p90 nearest rank".into()
        },
        estimate_id: None,
        reference_details: details,
        active,
    };
    if record && kind != "walk" && let (Some(typical_minutes), Some(bad_day_minutes)) = (typical, bad_day) {
        let mut event = NewQualityEvent::new(
            format!("estimate|{kind}|{bound_subject}|{}", uuid::Uuid::new_v4()),
            QualityPayload::Estimate {
                subject_kind: kind.into(),
                subject: bound_subject,
                typical_minutes,
                bad_day_minutes,
                evidence_count: count as u64,
                references: result.references.clone(),
                recipient: recipient.into(),
            },
        );
        event.scope = super::project_scope(root);
        if matches!(kind, "task" | "epic") {
            event.task_id = Some(subject.into());
        }
        if kind == "release" {
            event.release_version = Some(subject.into());
        }
        event.actor = Some(crate::agent_id::compute_agent_id());
        // Losing telemetry cannot prevent returning a measured estimate.
        if super::emit(root, &event) {
            result.estimate_id = Some(event.id());
        }
    }
    Ok(result)
}

/// The observing path calls this only for a landed subject. Retries share an id.
pub fn complete(
    root: &Path,
    kind: &str,
    subject: &str,
    at: DateTime<Utc>,
    actual: Option<f64>,
    release: Option<&str>,
) {
    let Ok(events) = cas_store::quality_open_estimates(root) else {
        return;
    };
    for estimate in events
        .iter()
        .filter(|e| !e.from_cloud && e.occurred_at <= at)
    {
        let QualityPayload::Estimate {
            subject_kind,
            subject: bound,
            typical_minutes,
            bad_day_minutes,
            ..
        } = &estimate.payload
        else {
            continue;
        };
        if subject_kind != kind || bound != subject {
            continue;
        }
        let minutes = actual
            .unwrap_or_else(|| (at - estimate.occurred_at).num_milliseconds() as f64 / 60_000.0);
        if !minutes.is_finite() || minutes < 0.0 {
            continue;
        }
        let hit = minutes <= *bad_day_minutes;
        let below = minutes < *typical_minutes;
        let reason = if !hit {
            "above_p90"
        } else if below {
            "below_typical"
        } else {
            "within_range"
        };
        let mut event = NewQualityEvent::new(
            format!("estimate_outcome|{}", estimate.id),
            QualityPayload::EstimateOutcome {
                estimate_id: estimate.id.clone(),
                subject: subject.into(),
                actual_minutes: minutes,
                inside_range: hit,
                below_typical: below,
                reason: reason.into(),
            },
        );
        event.occurred_at = at;
        event.task_id = estimate.task_id.clone();
        event.release_version = release
            .map(str::to_owned)
            .or_else(|| estimate.release_version.clone());
        super::emit(root, &event);
        if !hit {
            let mut friction = NewQualityEvent::new(
                format!("friction|estimate|{}", estimate.id),
                QualityPayload::Friction {
                    source: cas_store::FrictionSource::Estimate,
                    reference: estimate.id.clone(),
                    severity: None,
                    project: super::project_slug(root),
                },
            );
            friction.occurred_at = at;
            friction.task_id = estimate.task_id.clone();
            friction.release_version = event.release_version;
            friction.title = Some(format!("Estimate missed: {subject}"));
            friction.local_note = Some(format!(
                "actual {minutes:.2} minutes exceeded p90 {bad_day_minutes:.2}"
            ));
            super::emit(root, &friction);
        }
    }
}

/// Recover facts, never retroactively invent a promise.
pub fn backfill_tasks(root: &Path, since: DateTime<Utc>) -> Result<usize> {
    let mut inserted = 0;
    for task in crate::store::open_task_store(root)?.list(Some(cas_types::TaskStatus::Closed))? {
        if task.closed_at.is_some_and(|at| at >= since) {
            inserted += record_task(root, &task)?;
        }
    }
    Ok(inserted)
}

pub fn task_landed(root: &Path, id: &str) -> Result<usize> {
    record_task(root, &crate::store::open_task_store(root)?.get(id)?)
}
fn record_task(root: &Path, task: &cas_types::Task) -> Result<usize> {
    let reference = task_reference(root, task);
    let Some(at) = task.closed_at else {
        return Ok(0);
    };
    let Some(minutes) = task_minutes(&reference) else {
        return Ok(0);
    };
    let mut event = NewQualityEvent::new(
        format!("task_duration|{}|{}", task.id, at.timestamp()),
        QualityPayload::CheckRun { review: None,
            check_id: format!("task_duration:{}", task.task_type),
            stage: CheckStage::Lane,
            outcome: CheckOutcome::Pass,
            sha: None,
            minutes: Some(minutes),
        },
    );
    event.occurred_at = at;
    event.task_id = Some(task.id.clone());
    event.title = Some(task.title.clone());
    event.local_note = serde_json::to_string(&reference).ok();
    let inserted = usize::from(super::emit(root, &event));
    complete(
        root,
        if task.task_type == cas_types::TaskType::Epic {
            "epic"
        } else {
            "task"
        },
        &task.id,
        at,
        None,
        None,
    );
    Ok(inserted)
}

/// Reusable-workflow jobs are named `<caller job> / <job>`; match the last segment.
pub fn is_suite_job(name: &str) -> bool {
    let n = name.rsplit(" / ").next().unwrap_or(name);
    n.starts_with("Fast Validation") && n.contains("suite")
}

/// GitHub's created time includes runner acquisition; job completion, unlike a
/// run's updated_at, cannot be moved by a later metadata update.
pub fn github_history(root: &Path, limit: usize, since: DateTime<Utc>) -> Result<usize> {
    let Some(repo) = crate::github_issue_attach::default_repo_for(root) else {
        return Ok(0);
    };
    let mut inserted = 0;
    for &(workflow, event, stage) in PIPELINE_WORKFLOWS {
        let path = format!(
            "repos/{repo}/actions/workflows/{workflow}/runs?event={event}&status=completed&per_page={}",
            limit.clamp(1, 100)
        );
        let runs = gh_json(&path, Duration::from_secs(20))?;
        for run in runs["workflow_runs"].as_array().into_iter().flatten() {
            let Some(start) = time(&run["created_at"]) else {
                continue;
            };
            if start < since || run["conclusion"] != "success" {
                continue;
            }
            // GitHub workflow_runs carry head_branch, not Cassy task labels (B9).
            if stage == "train_tip_suite"
                && !run["head_branch"]
                    .as_str()
                    .is_some_and(cas_repo_facts::release_train::is_release_train_branch)
            {
                continue;
            }
            let Some(id) = run["id"].as_u64() else {
                continue;
            };
            let jobs = gh_json(
                &format!("repos/{repo}/actions/runs/{id}/jobs?filter=all&per_page=100"),
                Duration::from_secs(20),
            )?;
            let Some(end) = jobs["jobs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|job| time(&job["completed_at"]))
                .max()
            else {
                continue;
            };
            if end < start {
                continue;
            }
            if stage == "train_tip_suite"
                && !jobs["jobs"].as_array().into_iter().flatten().any(|job| {
                    job["name"].as_str().is_some_and(is_suite_job)
                })
            {
                continue;
            }
            let sha = run["head_sha"].as_str().map(str::to_owned);
            inserted += record_pipeline_completion(
                root,
                stage,
                id,
                sha.as_deref(),
                start,
                end,
                run["html_url"].as_str(),
            );
        }
    }
    Ok(inserted)
}
pub fn pending_pipeline_subjects(root: &Path) -> std::collections::HashSet<String> {
    cas_store::quality_open_estimates(root)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| {
            if let QualityPayload::Estimate {
                subject_kind,
                subject,
                ..
            } = e.payload
            {
                (subject_kind == "pipeline").then_some(subject)
            } else {
                None
            }
        })
        .collect()
}

pub fn record_pipeline_completion(
    root: &Path,
    stage: &str,
    id: u64,
    sha: Option<&str>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    link: Option<&str>,
) -> usize {
    if end < start {
        return 0;
    }
    let mut row = NewQualityEvent::new(
        format!("github_stage|{stage}|{id}"),
        QualityPayload::CheckRun { review: None,
            check_id: stage.into(),
            stage: if stage == "merge_queue" {
                CheckStage::Queue
            } else {
                CheckStage::Lane
            },
            outcome: CheckOutcome::Pass,
            sha: sha.map(str::to_owned),
            minutes: Some((end - start).num_seconds() as f64 / 60.0),
        },
    );
    row.occurred_at = end;
    row.link = link.map(str::to_owned);
    let inserted = usize::from(super::emit(root, &row));
    if let Some(sha) = sha {
        complete(root, "pipeline", &format!("{stage}:{sha}"), end, None, None);
    }
    inserted
}

fn time(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn pipeline_start(root: &Path, stage: &str, sha: &str) -> Result<ObservedStart, &'static str> {
    if !valid_sha(sha) {
        return Err("pipeline_head_sha");
    }
    let repo = crate::github_issue_attach::default_repo_for(root).ok_or("github_repository")?;
    let sha = sha.to_ascii_lowercase();
    let mut path = format!("repos/{repo}/actions/runs?status=in_progress&per_page=100");
    if matches!(sha.len(), 40 | 64) {
        path.push_str(&format!("&head_sha={sha}"));
    }
    let runs = gh_json(&path, Duration::from_secs(8)).map_err(|_| "github_run_lookup")?;
    active_pipeline_run(&runs, &repo, stage, &sha)
}

fn active_pipeline_run(
    response: &serde_json::Value,
    repo: &str,
    stage: &str,
    sha: &str,
) -> Result<ObservedStart, &'static str> {
    let mut matching = response["workflow_runs"]
        .as_array()
        .ok_or("github_run_lookup")?
        .iter()
        .filter(|run| {
            let path = run["path"].as_str().and_then(|path| path.strip_prefix(".github/workflows/"));
            run["status"] == "in_progress"
                && run["head_sha"].as_str().is_some_and(|head| head.starts_with(sha))
                && PIPELINE_WORKFLOWS.iter().any(|&(workflow, event, cohort)| {
                    stage == cohort && path == Some(workflow) && run["event"] == event
                })
                && (stage != "train_tip_suite"
                    || (run["event"] == "workflow_dispatch"
                        && run["head_branch"]
                            .as_str()
                            .is_some_and(cas_repo_facts::release_train::is_release_train_branch)))
        });
    let run = matching.next().ok_or("active_github_run")?;
    if matching.next().is_some() {
        return Err("unambiguous_github_run");
    }
    let run_id = run["id"].as_u64().ok_or("github_run_id")?;
    let started_at = time(&run["run_started_at"]).ok_or("github_run_start")?;
    let run_attempt = run["run_attempt"].as_u64();
    Ok(ObservedStart {
        started_at,
        task_id: None,
        run_id: Some(run_id),
        run_attempt,
        run_url: Some(format!("https://github.com/{repo}/actions/runs/{run_id}")),
        matches_history: run_attempt == Some(1) && time(&run["created_at"]) == Some(started_at),
    })
}

pub fn run_receipt(root: &Path, id: u64) -> Result<serde_json::Value> {
    let repo = crate::github_issue_attach::default_repo_for(root).context("GitHub repository unavailable")?;
    let run_path = format!("repos/{repo}/actions/runs/{id}");
    let run = gh_json(&run_path, Duration::from_secs(8))?;
    let attempt = run["run_attempt"].as_u64().filter(|attempt| *attempt > 0)
        .context("GitHub run attempt unavailable")?;
    if run["id"].as_u64() != Some(id) {
        bail!("GitHub returned a different run ID");
    }
    let jobs = gh_json(&format!("{run_path}/attempts/{attempt}/jobs?per_page=100"), Duration::from_secs(8))?;
    let rows = jobs["jobs"].as_array().context("GitHub run job receipt unavailable")?;
    if jobs["total_count"].as_u64() != Some(rows.len() as u64) {
        bail!("GitHub run job receipt is incomplete");
    }
    let jobs: Vec<_> = rows.iter().map(|job| serde_json::json!({
        "name": job["name"],
        "status": job["status"],
        "started_at": job["started_at"],
        "completed_at": job["completed_at"],
    })).collect();
    Ok(serde_json::json!({
        "run_id": id,
        "run_attempt": attempt,
        "run_url": format!("https://github.com/{repo}/actions/runs/{id}"),
        "status": run["status"],
        "started_at": run["run_started_at"],
        "observed_at": Utc::now(),
        "jobs": jobs,
    }))
}

fn gh_json(path: &str, timeout: Duration) -> Result<serde_json::Value> {
    let program = std::env::var_os(crate::github_issue_attach::GH_BIN_ENV)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "gh".into());
    let output = crate::gh_budget::output(
        crate::bounded_process::Command::new(program)
            .args(["api", path])
            .env("GH_PROMPT_DISABLED", "1"),
        timeout,
    )?;
    if !output.status.success() {
        bail!("GitHub timing history unavailable (exit {})", output.status);
    }
    serde_json::from_slice(&output.stdout).context("decode GitHub timing history")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_validation_qualified_job_names_count_as_suite_jobs() {
        assert!(is_suite_job("Shared train and queue graph / Fast Validation — suite shard 2"));
        assert!(is_suite_job("Fast Validation — suite shard 1"));
        assert!(!is_suite_job("Shared train and queue graph / Full-set gate"));
    }
    fn fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::test_env_guard::TestEnvGuard,
    ) {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        (temp, root, env)
    }

    #[cfg(unix)]
    #[test]
    fn live_pipeline_estimates_bind_start_and_finish_to_current_run() {
        use std::os::unix::fs::PermissionsExt;

        let (temp, root, mut env) = fixture();
        std::fs::write(root.join("config.toml"), "[history]\ngithub_repo = 'example/project'\n").unwrap();
        let gh = temp.path().join("gh");
        let sha = "a".repeat(40);
        let start = Utc::now() - TimeDelta::minutes(2);
        let run = |id, path, event, attempt, state| serde_json::json!({
            "id": id, "status": state, "head_sha": sha, "run_attempt": attempt,
            "event": event, "path": path, "created_at": start, "run_started_at": start,
        });
        let response = serde_json::json!({"workflow_runs": [
            run(41, ".github/workflows/lane.yml", "push", 1, "in_progress"),
            run(42, ".github/workflows/lane.yml", "push", 1, "completed"),
            run(43, ".github/workflows/release.yml", "push", 1, "in_progress"),
            run(44, ".github/workflows/full-validation.yml", "merge_group", 2, "in_progress"),
        ]});
        std::fs::write(&gh, format!("#!/bin/sh\n[ \"$1\" = api ] && [ \"$2\" = 'repos/example/project/actions/runs?status=in_progress&per_page=100&head_sha={sha}' ] || exit 2\ncat <<'JSON'\n{response}\nJSON\n")).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);

        for (stage, id, duration) in [("lane_ci", 41, 8), ("release_publish", 43, 12), ("merge_queue", 44, 10)] {
            record_pipeline_completion(&root, stage, id + 10, None, start - TimeDelta::minutes(duration), start, None);
            let result = estimate(&root, "pipeline", stage, Some(&sha), "operator", 20, false).unwrap();
            assert_eq!(result.evidence_count, 1);
            let source = format!("Local quality ledger, {stage}, 1 distinct sample");
            assert!(result.render().contains(&source));
            assert_eq!(serde_json::to_value(&result).unwrap()["evidence_source"], source);
            let active = result.active.unwrap();
            assert_eq!(active.start.as_ref().unwrap().run_id, Some(id));
            assert_eq!(active.start.unwrap().started_at, start);
            if stage == "merge_queue" {
                assert!(active.typical_finish_at.is_none());
                assert_eq!(active.missing_evidence, ["comparable_duration_history"]);
            } else {
                assert_eq!(active.typical_finish_at, Some(start + TimeDelta::minutes(duration)));
                assert!(active.missing_evidence.is_empty());
            }
        }

        record_pipeline_completion(&root, "lane_ci", 70, None, start - TimeDelta::minutes(1), start, None);
        let stalled = estimate(&root, "pipeline", "lane_ci", Some(&sha), "operator", 20, false).unwrap();
        assert!(stalled.render().contains("Typical finish unknown"));
        let stalled = stalled.active.unwrap();
        assert!(stalled.typical_finish_at.is_none());
        assert_eq!(stalled.missing_evidence, ["run_exceeded_typical_duration"]);

        let missing = estimate(&root, "pipeline", "train_tip_suite", Some(&sha), "operator", 20, false)
            .unwrap().active.unwrap();
        assert!(missing.typical_finish_at.is_none());
        assert_eq!(missing.missing_evidence, ["active_github_run", "comparable_duration_history"]);
    }

    #[test]
    fn live_walk_estimates_use_claimed_walks_only() {
        let (_temp, root, _env) = fixture();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let agent = cas_types::Agent::new("walker".into(), "walker".into());
        agents.register(&agent).unwrap();
        let mut active = cas_types::Task::new("walk-active".into(), "Walk the build".into());
        active.labels = vec!["qa-walk".into()];
        active.status = cas_types::TaskStatus::InProgress;
        active.assignee = Some(agent.name.clone());
        tasks.add(&active).unwrap();
        assert!(agents.try_claim(&active.id, &agent.id, 600, None).unwrap().is_success());
        let start = agents.get_lease_history(&active.id, None).unwrap()[0].timestamp;

        let mut completed = cas_types::Task::new("walk-completed".into(), "Walk another build".into());
        completed.labels = active.labels.clone();
        tasks.add(&completed).unwrap();
        assert!(agents.try_claim(&completed.id, &agent.id, 600, None).unwrap().is_success());
        let completed_start = agents.get_lease_history(&completed.id, None).unwrap()[0].timestamp;
        completed.status = cas_types::TaskStatus::Closed;
        completed.closed_at = Some(completed_start + TimeDelta::minutes(14));
        tasks.update(&completed).unwrap();

        let mut unclaimed = completed.clone();
        unclaimed.id = "walk-unclaimed".into();
        unclaimed.created_at = completed_start - TimeDelta::hours(1);
        tasks.add(&unclaimed).unwrap();

        let result = estimate(&root, "walk", &active.id, None, "operator", 20, true).unwrap();
        assert_eq!(result.evidence_count, 1);
        assert_eq!(result.references[0].id, completed.id);
        let observed = result.active.unwrap();
        assert_eq!(observed.start.unwrap().started_at, start);
        assert_eq!(observed.typical_finish_at, Some(start + TimeDelta::minutes(14)));

        agents.release_lease(&active.id, &agent.id).unwrap();
        let missing = estimate(&root, "walk", &active.id, None, "operator", 20, true)
            .unwrap().active.unwrap();
        assert_eq!(missing.missing_evidence, ["active_walk_lease"]);
        assert!(missing.typical_finish_at.is_none());
    }
    #[test]
    fn measured_reference_classes_return_quantiles_and_closest_tasks() {
        let (_temp, root, _env) = fixture();
        for (i, minutes) in [8, 12, 16, 20, 31].into_iter().enumerate() {
            let end = Utc::now();
            assert_eq!(
                record_pipeline_completion(
                    &root,
                    "merge_queue",
                    i as u64,
                    Some("abc1234"),
                    end - chrono::Duration::minutes(minutes),
                    end,
                    None
                ),
                1
            );
        }
        let result = estimate(
            &root,
            "pipeline",
            "merge_queue",
            None,
            "operator",
            20,
            false,
        )
        .unwrap();
        assert_eq!(
            (
                result.typical_minutes,
                result.bad_day_minutes,
                result.evidence_count
            ),
            (Some(16.0), Some(31.0), 5)
        );
        assert_eq!(result.references.len(), 5);
        let small = estimate(&root, "pipeline", "merge_queue", None, "operator", 3, false).unwrap();
        assert_eq!(small.calibration, "uncalibrated: 3 references");
        assert_eq!(small.typical_minutes, Some(20.0));
        let missing = estimate(
            &root,
            "pipeline",
            "release_publish",
            Some("abc1234"),
            "client",
            20,
            true,
        )
        .unwrap();
        assert_eq!(missing.typical_minutes, None);
        assert_eq!(
            missing.estimate_id, None,
            "no invented promise without evidence"
        );
        let store = crate::store::open_task_store(&root).unwrap();
        let mut target = cas_types::Task::new("target".into(), "Requested work".into());
        target.task_type = cas_types::TaskType::Feature;
        store.add(&target).unwrap();
        for (i, minutes) in [8, 12, 16, 20, 31].into_iter().enumerate() {
            let mut task = cas_types::Task::new(format!("reference-{i}"), "Comparable work".into());
            task.task_type = target.task_type;
            task.status = cas_types::TaskStatus::Closed;
            task.closed_at = Some(Utc::now());
            task.created_at = task.closed_at.unwrap() - chrono::Duration::minutes(minutes);
            store.add(&task).unwrap();
        }
        let task = estimate(&root, "task", "target", None, "operator", 20, false).unwrap();
        assert_eq!(task.evidence_count, 5);
        assert_eq!(
            (task.typical_minutes, task.bad_day_minutes),
            (Some(16.0), Some(31.0))
        );
        assert_eq!(task.reference_details.len(), 5);
        assert!(
            task.reference_details
                .iter()
                .all(|r| r.files_touched.is_none())
        );
        assert!(
            estimate(
                &root,
                "pipeline",
                "merge_queue",
                Some("not-a-sha"),
                "operator",
                20,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn estimate_outcomes_link_to_their_promise_without_early_friction() {
        use cas_store::{CheckOutcome, NewQualityEvent, QualityPayload};
        let mut env=crate::test_env_guard::TestEnvGuard::temp_home();
        let temp=tempfile::tempdir().unwrap();
        let root=crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT",&root);
        for (i, m) in [8.0, 12.0, 16.0, 20.0, 31.0].into_iter().enumerate() {
            crate::quality_ledger::emit(&root,&NewQualityEvent::new(format!("ref-{i}"),QualityPayload::CheckRun { review: None,
                check_id:"merge_queue".into(),stage:cas_store::CheckStage::Queue,outcome:CheckOutcome::Pass,sha:None,minutes:Some(m) }));
        }
        let early = estimate(
            &root,
            "pipeline",
            "merge_queue",
            Some("aaa0001"),
            "client",
            20,
            true,
        )
        .unwrap();
        let late = estimate(
            &root,
            "pipeline",
            "merge_queue",
            Some("aaa0002"),
            "operator",
            20,
            true,
        )
        .unwrap();
        let at = Utc::now() + chrono::Duration::minutes(60);
        for _ in 0..2 {
            complete(
                &root,
                "pipeline",
                "merge_queue:aaa0001",
                at,
                Some(10.0),
                Some("v1.2.3"),
            );
            complete(
                &root,
                "pipeline",
                "merge_queue:aaa0002",
                at,
                Some(45.0),
                Some("v1.2.3"),
            );
        }
        let events = cas_store::quality_events_between(&root, None, None).unwrap();
        let outcomes = |id: &Option<String>| events.iter().filter_map(|e| match &e.payload {
            QualityPayload::EstimateOutcome { estimate_id, inside_range, below_typical, .. } if Some(estimate_id) == id.as_ref() => Some((*inside_range, *below_typical)),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(outcomes(&early.estimate_id), [(true, true)], "a repeated completion settles the promise once");
        assert_eq!(outcomes(&late.estimate_id), [(false, false)]);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.payload, QualityPayload::Friction { .. }))
                .count(),
            1
        );
    }
}
