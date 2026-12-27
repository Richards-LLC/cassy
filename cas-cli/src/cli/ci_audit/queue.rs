//! Queue wait against run time, hosted concurrency against the plan's limit,
//! and runs per landed change: what CI waiting costs before any test is slow.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::{DateTime, DurationRound, Utc};
use regex::Regex;
use serde::Serialize;

use super::collect::{Job, Run, Snapshot};
use super::detect::{ident, is_red, job_secs, median, on_default_branch, round1, secs, ts};

/// GitHub's own runner images; other labels name self-hosted or larger runners.
static HOSTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(ubuntu|windows|macos)-").expect("static regex"));
/// The most runs GitHub lists for one query; the collector asks per UTC day.
const LISTED_PER_DAY: usize = 1000;
/// GitHub fails a job that waits this long for a runner, so a run still queued is stuck.
const STALE_HOURS: i64 = 24;

#[derive(Serialize)]
pub struct Queue {
    /// Minutes jobs waited for a runner; null when no job says when it was queued.
    pub queue_minutes: Option<f64>,
    pub run_minutes: f64,
    /// Finished jobs without a queued time; their wait is unknown, not zero.
    pub jobs_without_queue_time: usize,
    /// Red jobs that never got a runner; they count in no other number here.
    pub jobs_never_started: usize,
    /// Longest total wait first.
    pub jobs: Vec<JobTimes>,
    pub peak_hosted: PeakHosted,
    pub volume: Volume,
    pub window: Window,
    /// Runs queued over 24 hours, from any date, oldest first; null when the queue was not read.
    pub stale_runs: Option<Vec<StaleRun>>,
}

#[derive(Serialize)]
pub struct StaleRun {
    pub run_id: u64,
    pub workflow: String,
    pub branch: Option<String>,
    pub queued_at: DateTime<Utc>,
    pub hours: i64,
}

#[derive(Serialize)]
pub struct JobTimes {
    pub job: String,
    pub runs: usize,
    pub queue_median_seconds: Option<f64>,
    pub queue_p90_seconds: Option<f64>,
    pub run_median_seconds: f64,
    pub run_p90_seconds: f64,
}

#[derive(Serialize)]
pub struct PeakHosted {
    pub jobs: usize,
    /// When this repository first reached the peak.
    pub at: Option<DateTime<Utc>>,
    /// Runs created in the UTC clock hour of the peak.
    pub runs_that_hour: usize,
    pub plan: Option<String>,
    /// Concurrent standard hosted jobs the plan allows across the whole account.
    pub plan_limit: PlanLimit,
    /// Jobs on labels that are neither GitHub's nor `self-hosted`, left out of the peak.
    pub jobs_on_unknown_runners: usize,
}

/// A number, or the string "unknown": null would sort below every peak in jq.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PlanLimit(pub Option<usize>);

impl Serialize for PlanLimit {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Some(limit) => out.serialize_u64(limit as u64),
            None => out.serialize_str("unknown"),
        }
    }
}

impl std::fmt::Display for PlanLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(limit) => write!(f, "{limit}"),
            None => f.write_str("unknown"),
        }
    }
}

#[derive(Serialize)]
pub struct Volume {
    /// Runs off the default branch, without runs GitHub skipped whole.
    pub branch_runs: usize,
    /// First-parent commits that reached the default branch; null when unread.
    pub landed_changes: Option<usize>,
    pub runs_per_landed_change: Option<f64>,
    /// Most runs first.
    pub workflows: Vec<WorkflowRuns>,
    pub busiest_hour: Option<BusyHour>,
}

#[derive(Serialize)]
pub struct WorkflowRuns {
    pub workflow: String,
    pub branch_runs: usize,
    pub runs_per_landed_change: Option<f64>,
}

#[derive(Serialize)]
pub struct BusyHour {
    pub hour: DateTime<Utc>,
    pub runs: usize,
}

#[derive(Serialize)]
pub struct Window {
    pub opens_at: Option<DateTime<Utc>>,
    pub oldest_run_at: Option<DateTime<Utc>>,
    /// The oldest run is newer than the window's start: a quiet start or a cut list.
    pub starts_late: bool,
    /// UTC days that hit GitHub's 1,000-run list cap, so older runs are missing.
    pub cut_days: Vec<String>,
}

/// GitHub's published limit on concurrent standard hosted jobs.
fn plan_limit(plan: Option<&str>) -> PlanLimit {
    PlanLimit(match plan {
        Some("free") => Some(20),
        Some("pro") => Some(40),
        Some("team") => Some(60),
        Some("enterprise") => Some(500),
        _ => None,
    })
}

/// The value 90% of samples do not exceed (nearest rank).
fn p90(xs: &mut [f64]) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs.get((xs.len() * 9).div_ceil(10).saturating_sub(1)).copied().unwrap_or(0.0)
}

/// GitHub reports a red job that never got a runner with no steps and its wait as run time.
fn never_started(j: &Job) -> bool {
    is_red(j) && j.steps.is_empty()
}

fn hour(at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    at.duration_trunc(chrono::Duration::hours(1)).ok()
}

pub fn measure(s: &Snapshot) -> Queue {
    let mut hours: BTreeMap<DateTime<Utc>, usize> = BTreeMap::new();
    for at in s.runs.iter().filter_map(|r| ts(Some(&r.created_at)).and_then(hour)) {
        *hours.entry(at).or_default() += 1;
    }
    let ran: Vec<&Job> = s
        .runs
        .iter()
        .flat_map(|r| &r.jobs)
        .filter(|j| j.conclusion.as_deref() != Some("skipped") && j.started_at.is_some() && j.completed_at.is_some())
        .collect();
    let (waiting, ran): (Vec<&Job>, Vec<&Job>) = ran.into_iter().partition(|j| never_started(j));

    let mut times: BTreeMap<String, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    for j in &ran {
        let (queued, run) = times.entry(ident(&j.name)).or_default();
        run.push(job_secs(j));
        if j.created_at.is_some() {
            queued.push(secs(j.created_at.as_deref(), j.started_at.as_deref()).max(0.0));
        }
    }
    let mut jobs: Vec<(f64, JobTimes)> = Vec::new();
    let (mut queue_secs, mut run_secs, mut timed) = (0.0, 0.0, 0);
    for (job, (mut queued, mut run)) in times {
        let waited: f64 = queued.iter().sum();
        queue_secs += waited;
        run_secs += run.iter().sum::<f64>();
        timed += queued.len();
        jobs.push((waited, JobTimes {
            job,
            runs: run.len(),
            queue_median_seconds: (!queued.is_empty()).then(|| median(&mut queued)),
            queue_p90_seconds: (!queued.is_empty()).then(|| p90(&mut queued)),
            run_median_seconds: median(&mut run),
            run_p90_seconds: p90(&mut run),
        }));
    }
    jobs.sort_by(|a, b| b.0.total_cmp(&a.0));
    Queue {
        queue_minutes: (timed > 0).then(|| (queue_secs / 60.0).round()),
        run_minutes: (run_secs / 60.0).round(),
        jobs_without_queue_time: ran.len() - timed,
        jobs_never_started: waiting.len(),
        jobs: jobs.into_iter().map(|(_, times)| times).collect(),
        peak_hosted: peak_hosted(s, &ran, &hours),
        volume: volume(s, &hours),
        window: window(s),
        stale_runs: stale_runs(s),
    }
}

fn stale_runs(s: &Snapshot) -> Option<Vec<StaleRun>> {
    let queued = s.queued.as_ref()?;
    let read_at = ts(Some(&queued.read_at))?;
    let mut stale: Vec<StaleRun> = queued
        .runs
        .iter()
        .filter_map(|r| {
            let queued_at = ts(Some(&r.queued_at))?;
            let age = read_at - queued_at;
            (age > chrono::Duration::hours(STALE_HOURS)).then(|| StaleRun {
                run_id: r.id,
                workflow: r.path.clone(),
                branch: r.branch.clone(),
                queued_at,
                hours: age.num_hours(),
            })
        })
        .collect();
    stale.sort_by_key(|r| r.queued_at);
    Some(stale)
}

/// Sweeps job starts and ends; a job ending as another starts frees its slot first.
fn peak_hosted(s: &Snapshot, ran: &[&Job], hours: &BTreeMap<DateTime<Utc>, usize>) -> PeakHosted {
    let mut edges: Vec<(DateTime<Utc>, i32)> = Vec::new();
    let mut unknown = 0;
    for j in ran {
        if j.labels.iter().any(|l| l.eq_ignore_ascii_case("self-hosted")) {
            continue;
        }
        if !j.labels.iter().any(|l| HOSTED.is_match(l)) {
            unknown += 1;
        } else if let (Some(start), Some(end)) = (ts(j.started_at.as_deref()), ts(j.completed_at.as_deref()))
            && start < end
        {
            edges.extend([(start, 1), (end, -1)]);
        }
    }
    edges.sort_unstable();
    let (mut now, mut peak, mut at) = (0, 0, None);
    for (when, change) in edges {
        now += change;
        if now > peak {
            (peak, at) = (now, Some(when));
        }
    }
    PeakHosted {
        jobs: peak as usize,
        at,
        runs_that_hour: at.and_then(hour).and_then(|h| hours.get(&h)).copied().unwrap_or(0),
        plan: s.plan.clone(),
        plan_limit: plan_limit(s.plan.as_deref()),
        jobs_on_unknown_runners: unknown,
    }
}

fn volume(s: &Snapshot, hours: &BTreeMap<DateTime<Utc>, usize>) -> Volume {
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    let on_branch = |r: &&Run| !on_default_branch(s, r) && r.conclusion.as_deref() != Some("skipped");
    for r in s.runs.iter().filter(on_branch) {
        *by.entry(&r.path).or_default() += 1;
    }
    let per_landing = |runs: usize| s.landed_changes.filter(|landed| *landed > 0).map(|landed| round1(runs as f64 / landed as f64));
    let branch_runs = by.values().sum();
    let mut workflows: Vec<WorkflowRuns> = by
        .into_iter()
        .map(|(path, runs)| WorkflowRuns { workflow: path.to_string(), branch_runs: runs, runs_per_landed_change: per_landing(runs) })
        .collect();
    workflows.sort_by(|a, b| b.branch_runs.cmp(&a.branch_runs));
    Volume {
        branch_runs,
        landed_changes: s.landed_changes,
        runs_per_landed_change: per_landing(branch_runs),
        workflows,
        busiest_hour: hours.iter().rev().max_by_key(|(_, runs)| **runs).map(|(hour, runs)| BusyHour { hour: *hour, runs: *runs }),
    }
}

fn window(s: &Snapshot) -> Window {
    let opens_at = ts(Some(&format!("{}T00:00:00Z", s.since)));
    let oldest_run_at = s.runs.iter().filter_map(|r| ts(Some(&r.created_at))).min();
    let mut days: BTreeMap<&str, usize> = BTreeMap::new();
    for day in s.runs.iter().filter_map(|r| r.created_at.get(..10)) {
        *days.entry(day).or_default() += 1;
    }
    Window {
        opens_at,
        oldest_run_at,
        starts_late: oldest_run_at.zip(opens_at).is_some_and(|(oldest, opens)| oldest > opens),
        cut_days: days.into_iter().filter(|(_, runs)| *runs >= LISTED_PER_DAY).map(|(day, _)| day.to_string()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::detect::tests::{cassy, queue_heavy};
    use super::*;

    #[test]
    fn a_saved_queue_heavy_day_reports_waits_peak_volume_and_a_cut_list() {
        let mut s = queue_heavy();
        let q = measure(&s);
        let tests = &q.jobs[0];
        assert_eq!((tests.job.as_str(), tests.runs), ("Tests */2", 6));
        assert_eq!((tests.queue_median_seconds, tests.queue_p90_seconds), (Some(540.0), Some(1800.0)));
        assert_eq!((tests.run_median_seconds, tests.run_p90_seconds), (300.0, 600.0));
        assert_eq!((q.queue_minutes, q.run_minutes, q.jobs_never_started), (Some(138.0), 45.0, 1));

        let peak = &q.peak_hosted;
        let at = peak.at.expect("a peak").to_rfc3339();
        assert_eq!((peak.jobs, at.as_str(), peak.runs_that_hour), (3, "2026-12-16T15:10:00+00:00", 2), "self-hosted and back-to-back jobs do not overlap");
        assert_eq!(peak.jobs_on_unknown_runners, 1);
        assert_eq!(serde_json::to_value(&q).unwrap()["peak_hosted"]["plan_limit"], "unknown");

        let v = &q.volume;
        assert_eq!((v.branch_runs, v.landed_changes, v.runs_per_landed_change), (5, Some(2), Some(2.5)));
        assert_eq!((v.workflows[0].branch_runs, v.workflows[0].runs_per_landed_change), (4, Some(2.0)));
        assert_eq!(v.busiest_hour.as_ref().map(|h| h.runs), Some(3));
        assert!(q.window.starts_late && q.window.cut_days.is_empty());
        let stale: Vec<_> = q.stale_runs.iter().flatten().map(|r| (r.run_id, r.hours)).collect();
        assert_eq!(stale, [(34748880342, 2269), (9, 24)], "a run queued exactly 24 hours is not stale");

        s.plan = Some("free".into());
        s.landed_changes = Some(0);
        s.runs.resize(LISTED_PER_DAY, s.runs[0].clone());
        let q = measure(&s);
        assert_eq!((q.peak_hosted.plan_limit, q.volume.runs_per_landed_change), (PlanLimit(Some(20)), None));
        assert_eq!(q.window.cut_days, ["2026-12-16"]);
    }

    #[test]
    fn a_snapshot_saved_before_queue_times_reports_them_unknown() {
        let q = measure(&cassy());
        assert_eq!((q.queue_minutes, q.volume.runs_per_landed_change), (None, None));
        assert!(q.stale_runs.is_none(), "an unread queue is unknown, not empty");
        assert!(q.jobs_without_queue_time > 0 && q.jobs.iter().all(|j| j.queue_median_seconds.is_none()));
        assert!(q.peak_hosted.jobs > 0, "starts and ends alone give the peak");
    }
}
