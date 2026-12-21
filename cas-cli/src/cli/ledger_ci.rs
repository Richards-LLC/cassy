//! Preserve CI v2's commit-time baseline. Measure the delivery target separately
//! because a whole batch can be published long after its merges were built.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Serialize;

use super::{git_output, median, parse_time, sensors};

/// One first-parent merge on main.
#[derive(Debug)]
pub(super) struct Landing {
    pub merge: String,
    pub landed_at: DateTime<Utc>,
    tip: String,
    published_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    legacy_tasks: BTreeSet<String>,
    /// Cassy tasks this merge delivered; empty for release and epic PRs.
    pub tasks: Vec<String>,
    /// `scripts/classify-ci-diff.sh` printed `rust-touched` for the merge.
    pub rust: bool,
}

/// The fields of one workflow run and its jobs the sensor reads.
pub(super) struct Run {
    pub id: u64,
    pub path: String,
    pub event: String,
    pub branch: String,
    pub conclusion: Option<String>,
    pub created: DateTime<Utc>,
    pub jobs: Vec<Job>,
}

pub(super) struct Job {
    pub hosted: bool,
    pub started: Option<DateTime<Utc>>,
    pub completed: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct Delivery {
    task_id: String,
    merge: String,
    landed_at: DateTime<Utc>,
    rust: bool,
    first_park: Option<DateTime<Utc>>,
    park_to_main_minutes: Option<f64>,
}

#[derive(Debug, Serialize)]
struct Publication {
    task_id: String,
    merge: String,
    tip: String,
    rust: bool,
    first_park: Option<DateTime<Utc>>,
    published_at: Option<DateTime<Utc>>,
    observed_at: Option<DateTime<Utc>>,
    park_to_main_minutes: Option<f64>,
}

#[derive(Debug, Serialize)]
struct Target {
    timed: usize,
    unknown: usize,
    under_20: usize,
    fraction_under_20: Option<f64>,
    p90_minutes: Option<f64>,
}

fn target<'a>(deliveries: impl Iterator<Item = &'a Publication>) -> Target {
    let mut minutes = vec![];
    let mut unknown = 0;
    for delivery in deliveries {
        match delivery.park_to_main_minutes {
            Some(m) => minutes.push(m),
            None => unknown += 1,
        }
    }
    minutes.sort_by(f64::total_cmp);
    let timed = minutes.len();
    let under_20 = minutes.partition_point(|m| *m < 20.0);
    Target {
        timed,
        unknown,
        under_20,
        fraction_under_20: (timed > 0).then(|| under_20 as f64 / timed as f64),
        p90_minutes: (timed > 0).then(|| minutes[(timed * 9).div_ceil(10) - 1]),
    }
}

#[derive(Debug, Serialize)]
struct PublicationReport {
    all: Target,
    rust: Target,
    merges_without_task: Vec<String>,
    deliveries: Vec<Publication>,
}

#[derive(Debug, Serialize)]
pub(super) struct Baseline {
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    main_ref: String,
    publication: PublicationReport,
    estimate_basis: &'static str,
    landed_deliveries: usize,
    rust_deliveries: usize,
    rust_park_to_main_samples: usize,
    rust_without_park: Vec<String>,
    park_to_main_median_minutes: Option<f64>,
    park_to_main_p90_minutes: Option<f64>,
    lane_and_main_push_runs: usize,
    hosted_jobs: usize,
    hosted_jobs_without_timing: usize,
    hosted_runner_minutes: f64,
    hosted_runner_minutes_by_workflow: BTreeMap<String, f64>,
    hosted_runner_minutes_per_landed_delivery: Option<f64>,
    main_ci_runs: usize,
    red_main_ci_runs: usize,
    red_main_ci_run_ids: Vec<u64>,
    merges_without_task: Vec<String>,
    deliveries: Vec<Delivery>,
}

const MAIN_CI: &str = ".github/workflows/ci.yml";

fn in_window(at: DateTime<Utc>, since: DateTime<Utc>, until: DateTime<Utc>) -> bool {
    since <= at && at < until
}

/// Pure computation over gathered landings, first parks and runs.
pub(super) fn compute(
    (since, until): (DateTime<Utc>, DateTime<Utc>),
    main_ref: &str,
    landings: &[Landing],
    first_parks: &BTreeMap<String, sensors::Park>,
    runs: &[Run],
) -> Baseline {
    let mut published = vec![];
    let mut unidentified = vec![];
    let mut seen = BTreeSet::new();
    for landing in landings.iter().rev() {
        // An observation or commit can place an unknown in the report, but
        // neither can qualify it for the target.
        let at = landing.published_at.or(landing.observed_at).unwrap_or(landing.landed_at);
        if !in_window(at, since, until) {
            continue;
        }
        if landing.tasks.is_empty() {
            unidentified.push(landing.merge.clone());
        }
        for task in landing.tasks.iter().filter(|task| seen.insert(*task)) {
            let first_park = first_parks.get(task).and_then(|p| p.precise_at);
            published.push(Publication {
                task_id: task.clone(),
                merge: landing.merge.clone(),
                tip: landing.tip.clone(),
                rust: landing.rust,
                first_park,
                published_at: landing.published_at,
                observed_at: landing.observed_at,
                park_to_main_minutes: first_park.zip(landing.published_at)
                    .filter(|(start, end)| start <= end)
                    .map(|(start, end)| (end - start).num_milliseconds() as f64 / 60_000.0),
            });
        }
    }
    let mut deliveries = vec![];
    let mut seen = BTreeSet::new();
    let mut merges_without_task = vec![];
    let mut ordered: Vec<_> = landings.iter().filter(|l| in_window(l.landed_at, since, until)).collect();
    ordered.sort_by_key(|l| l.landed_at);
    for landing in ordered {
        if landing.legacy_tasks.is_empty() {
            merges_without_task.push(landing.merge.clone());
        }
        for task in landing.legacy_tasks.iter().filter(|task| seen.insert(*task)) {
            let first_park = first_parks.get(task).map(|p| p.parked_at).filter(|at| *at <= landing.landed_at);
            deliveries.push(Delivery {
                task_id: task.clone(),
                merge: landing.merge.clone(),
                landed_at: landing.landed_at,
                rust: landing.rust,
                first_park,
                park_to_main_minutes: first_park
                    .map(|at| (landing.landed_at - at).num_milliseconds() as f64 / 60_000.0),
            });
        }
    }
    let rust: Vec<_> = deliveries.iter().filter(|d| d.rust).collect();
    let mut minutes: Vec<f64> = rust.iter().filter_map(|d| d.park_to_main_minutes).collect();
    minutes.sort_by(f64::total_cmp);

    let mut by_workflow = BTreeMap::<String, f64>::new();
    let (mut push_runs, mut hosted_jobs, mut untimed) = (0, 0, 0);
    let (mut main_ci, mut red) = (0, vec![]);
    for run in runs.iter().filter(|r| in_window(r.created, since, until) && r.event == "push") {
        if run.branch == "main" && run.path == MAIN_CI {
            main_ci += 1;
            if matches!(run.conclusion.as_deref(), Some("failure" | "timed_out" | "startup_failure")) {
                red.push(run.id);
            }
        }
        if run.branch != "main" && !run.branch.starts_with("factory/") {
            continue;
        }
        push_runs += 1;
        for job in run.jobs.iter().filter(|job| job.hosted) {
            hosted_jobs += 1;
            match job.started.zip(job.completed).filter(|(a, b)| b >= a) {
                Some((a, b)) => {
                    *by_workflow.entry(run.path.clone()).or_default() +=
                        (b - a).num_milliseconds() as f64 / 60_000.0;
                }
                None => untimed += 1,
            }
        }
    }
    let hosted: f64 = by_workflow.values().sum();
    red.sort_unstable();
    Baseline {
        since,
        until,
        main_ref: main_ref.into(),
        publication: PublicationReport {
            all: target(published.iter()),
            rust: target(published.iter().filter(|d| d.rust)),
            merges_without_task: unidentified,
            deliveries: published,
        },
        estimate_basis: "CI v2 deliveries and Rust latency use merge commit time",
        landed_deliveries: deliveries.len(),
        rust_deliveries: rust.len(),
        rust_park_to_main_samples: minutes.len(),
        rust_without_park: rust.iter().filter(|d| d.first_park.is_none()).map(|d| d.task_id.clone()).collect(),
        park_to_main_median_minutes: median(minutes.clone()),
        park_to_main_p90_minutes: (!minutes.is_empty()).then(|| minutes[(minutes.len() * 9).div_ceil(10) - 1]),
        lane_and_main_push_runs: push_runs,
        hosted_jobs,
        hosted_jobs_without_timing: untimed,
        hosted_runner_minutes: hosted,
        hosted_runner_minutes_by_workflow: by_workflow,
        hosted_runner_minutes_per_landed_delivery: (!deliveries.is_empty()).then(|| hosted / deliveries.len() as f64),
        main_ci_runs: main_ci,
        red_main_ci_runs: red.len(),
        red_main_ci_run_ids: red,
        merges_without_task,
        deliveries,
    }
}

#[derive(Clone, Copy)]
struct MainUpdate<'a> {
    tip: &'a str,
    pushed_at: Option<DateTime<Utc>>,
}

/// First containment in (old, new]. Only the raw reflog retains both ends
/// of an advance when the preceding entry has expired.
fn main_updates<'a>(repo: &Path, tips: &BTreeMap<&'a str, usize>) -> BTreeMap<usize, MainUpdate<'a>> {
    let mut updates = BTreeMap::new();
    let log = git_output(repo, &["rev-parse", "--git-path", "logs/refs/remotes/origin/main"])
        .and_then(|path| std::fs::read(repo.join(path)).ok())
        .unwrap_or_default();
    for line in String::from_utf8_lossy(&log).lines() {
        let (entry, action) = line.split_once('\t').unwrap_or((line, ""));
        let mut fields = entry.split_whitespace();
        let (Some(old), Some(new)) = (fields.next(), fields.next()) else { continue };
        let Some((&tip, &start)) = tips.get_key_value(new) else { continue };
        let end = tips.get(old).copied().unwrap_or(start + 1);
        let pushed_at = fields.rev().nth(1)
            .filter(|_| action == "update by push")
            .and_then(|s| DateTime::from_timestamp(s.parse().ok()?, 0));
        for index in start..end {
            updates.entry(index).or_insert(MainUpdate { tip, pushed_at });
        }
    }
    updates
}

fn parks(db: &Connection) -> Result<BTreeMap<String, sensors::Park>> {
    Ok(sensors::parks(db)?.into_iter().map(|p| (p.task_id.clone(), p)).collect())
}

/// Index observations by the second parent of each member merge. All members
/// record the *same* published tip, which must be on this first-parent chain.
fn landings(
    repo: &Path,
    db: &Connection,
    main_ref: &str,
    (since, until): (DateTime<Utc>, DateTime<Utc>),
) -> Result<Vec<Landing>> {
    let classifier = repo.join("scripts/classify-ci-diff.sh");
    ensure!(classifier.is_file(), "{} is missing; this sensor measures the Cassy source repository", classifier.display());
    let mut observations = BTreeMap::<String, Vec<_>>::new();
    let mut by_tip = BTreeMap::<String, BTreeSet<String>>::new();
    if db.table_exists(None, "observed_delivery_merges")? {
        let mut stmt = db.prepare("SELECT source_commit_sha, task_id, merge_commit_sha, created_at, target_branch
            FROM observed_delivery_merges ORDER BY created_at")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let task = row.get::<_, String>(1)?;
            let tip = row.get::<_, String>(2)?;
            by_tip.entry(tip.clone()).or_default().insert(task.clone());
            if row.get::<_, String>(4)? == "main" {
                observations.entry(row.get(0)?).or_default().push((
                    task, tip, parse_time(&row.get::<_, String>(3)?),
                ));
            }
        }
    }
    let cycles = db.table_exists(None, "delivery_cycles")?;
    // A commit-time cutoff can skip a prebuilt member, even one committed
    // days ago. Walk the chain once and classify only rows in either window.
    let log = git_output(repo, &["log", "--first-parent", "--format=%H %P %cI%x09%s", main_ref])
        .with_context(|| format!("git log {main_ref} failed"))?;
    let mut out = vec![];
    let tips: BTreeMap<_, _> = log.lines().enumerate()
        .filter_map(|(i, line)| Some((line.split_once(' ')?.0, i))).collect();
    let updates = main_updates(repo, &tips);
    for (index, line) in log.lines().enumerate() {
        let Some((metadata, subject)) = line.split_once('\t') else { continue };
        let Some((merge, parents_and_time)) = metadata.split_once(' ') else { continue };
        let fields: Vec<_> = parents_and_time.split_whitespace().collect();
        let [base, source, .., at] = fields[..] else { continue };
        let landed_at = parse_time(at).context("merge commit time unreadable")?;
        let observation = observations.get(source).and_then(|rows| rows.iter()
            .find(|(_, tip, _)| tips.get(tip.as_str()).is_some_and(|&i| i <= index)));
        let bound = observation.map(|(_, tip, _)| tip.as_str());
        let update = updates.get(&index)
            .filter(|u| bound.is_none_or(|limit| tips[u.tip] >= tips[limit]));
        let tip = update.map_or_else(|| bound.unwrap_or(merge), |u| u.tip);
        let observed_at = observation.and_then(|(_, _, at)| *at).filter(|at| *at >= landed_at);
        let published_at = update.and_then(|u| u.pushed_at).filter(|at| *at >= landed_at);
        if !in_window(landed_at, since, until)
            && !in_window(published_at.or(observed_at).unwrap_or(landed_at), since, until)
        {
            continue;
        }
        let class = crate::bounded_process::Command::new("bash")
            .current_dir(repo)
            .arg(&classifier)
            .args([base, merge])
            .output()
            .context("classify-ci-diff.sh could not start")?;
        let mut tasks = BTreeSet::new();
        if cycles {
            let mut stmt = db.prepare("SELECT task_id, anchors FROM delivery_cycles WHERE instr(anchors, ?1) > 0")?;
            for row in stmt.query_map([source], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (task, anchors) = row?;
                if serde_json::from_str::<Vec<String>>(&anchors).is_ok_and(|a| a.iter().any(|s| s == source)) {
                    tasks.insert(task);
                }
            }
        }
        // CI v2 also attached every observation to the tip. Retain this
        // denominator even when the first member predates the window.
        let mut legacy_tasks = by_tip.remove(merge).unwrap_or_default();
        legacy_tasks.extend(tasks.iter().cloned());
        if let Some((task, _, _)) = observation {
            tasks = BTreeSet::from([task.clone()]);
        } else if let Some((_, task)) = subject.strip_prefix("Merge factory/")
            .and_then(|s| s.strip_suffix(") into main"))
            .and_then(|s| s.rsplit_once(" ("))
        {
            tasks = BTreeSet::from([task.to_owned()]);
        }
        if (tasks.is_empty() || legacy_tasks.is_empty())
            // A delivery this machine never recorded: its commits name the task.
            && let Some(task) = git_output(repo, &["log", "-1", "--format=%s", source])
                .and_then(|subject| subject.trim_end().strip_suffix(')')?.rsplit_once('(').map(|(_, id)| id.to_owned()))
            && db.query_row("SELECT 1 FROM tasks WHERE id=?1", [&task], |_| Ok(())).is_ok()
        {
            if legacy_tasks.is_empty() {
                legacy_tasks.insert(task.clone());
            }
            if tasks.is_empty() {
                tasks.insert(task);
            }
        }
        out.push(Landing {
            merge: merge.into(),
            landed_at,
            tip: tip.to_owned(),
            published_at,
            observed_at,
            legacy_tasks,
            tasks: tasks.into_iter().collect(),
            // CI runs the Rust suite for every class but the named Rust-unaffected ones.
            rust: !class.status.success() || String::from_utf8_lossy(&class.stdout).trim() == "rust-touched",
        });
    }
    Ok(out)
}

fn runs(repo: &str, since: DateTime<Utc>, until: DateTime<Utc>) -> Result<Vec<Run>> {
    let mut out = vec![];
    for run in sensors::actions_runs(repo, since, until)? {
        let created = run["created_at"].as_str().and_then(parse_time).context("run creation time missing")?;
        let (event, branch) = (run["event"].as_str().unwrap_or_default(), run["head_branch"].as_str().unwrap_or_default());
        if !in_window(created, since, until) || event != "push" {
            continue;
        }
        let id = run["id"].as_u64().context("run ID missing")?;
        // Jobs are read once per lane or main push run; nothing else needs them.
        let jobs: Vec<Job> = if branch == "main" || branch.starts_with("factory/") {
            sensors::pages(&format!("repos/{repo}/actions/runs/{id}/jobs?filter=all"), Some("jobs"))?
                .iter()
                // A skipped job never takes a runner.
                .filter(|job| job["conclusion"] != "skipped")
                .map(|job| Job {
                    hosted: sensors::runner_pool(job).is_some_and(|pool| pool.starts_with("github-hosted")),
                    started: job["started_at"].as_str().and_then(parse_time),
                    completed: job["completed_at"].as_str().and_then(parse_time),
                })
                .collect()
        } else {
            vec![]
        };
        out.push(Run {
            id,
            path: run["path"].as_str().unwrap_or_default().into(),
            event: event.into(),
            branch: branch.into(),
            conclusion: run["conclusion"].as_str().map(str::to_owned),
            created,
            jobs,
        });
    }
    Ok(out)
}

pub(super) fn measure(root: &Path, since: DateTime<Utc>, until: DateTime<Utc>, main_ref: &str) -> Result<Baseline> {
    ensure!(since < until, "--since must precede --until");
    let repo_root = root.parent().unwrap_or(root);
    let actions = crate::github_issue_attach::default_repo_for(root).context("GitHub repository not configured")?;
    let db = crate::qa_batch::release_close::read_connection(root).map_err(anyhow::Error::msg)?;
    let first_parks = parks(&db)?;
    let landings = landings(repo_root, &db, main_ref, (since, until))?;
    let runs = runs(&actions, since, until)?;
    let tip = git_output(repo_root, &["rev-parse", "--short=10", main_ref]).unwrap_or_default();
    Ok(compute((since, until), &format!("{main_ref}@{tip}"), &landings, &first_parks, &runs))
}

pub(super) fn render(b: &Baseline) -> String {
    let minutes = |m: Option<f64>| m.map_or_else(|| "unknown".into(), |m| format!("{m:.1} min"));
    let mut out = String::new();
    let _ = writeln!(out, "CI baseline [{}, {}) on {}", b.since.to_rfc3339(), b.until.to_rfc3339(), b.main_ref);
    let _ = writeln!(out, "  First park to main push (target 90% under 20 min)");
    for (label, cohort) in [("All", &b.publication.all), ("Rust", &b.publication.rust)] {
        let fraction = cohort.fraction_under_20.map_or_else(|| "unknown".into(), |f| format!("{:.1}%", f * 100.0));
        let _ = writeln!(out, "    {label}: {} timed, {} unknown, {}/{} ({fraction}) under 20 min, p90 {}",
            cohort.timed, cohort.unknown, cohort.under_20, cohort.timed, minutes(cohort.p90_minutes));
    }
    let _ = writeln!(
        out,
        "  CI v2 estimate by merge commit time, Rust deliveries: p50 {}, p90 {} ({} of {} with a park record; {} landed deliveries)",
        minutes(b.park_to_main_median_minutes),
        minutes(b.park_to_main_p90_minutes),
        b.rust_park_to_main_samples,
        b.rust_deliveries,
        b.landed_deliveries,
    );
    let _ = writeln!(
        out,
        "  Hosted runner-minutes per landed delivery: {} ({:.1} min over {} hosted jobs in {} lane and main push runs; {} jobs untimed)",
        b.hosted_runner_minutes_per_landed_delivery.map_or_else(|| "unknown: no landed deliveries".into(), |m| format!("{m:.1}")),
        b.hosted_runner_minutes,
        b.hosted_jobs,
        b.lane_and_main_push_runs,
        b.hosted_jobs_without_timing,
    );
    for (workflow, m) in &b.hosted_runner_minutes_by_workflow {
        let _ = writeln!(out, "    {workflow}: {m:.1} min");
    }
    let _ = writeln!(out, "  Red main CI runs: {} of {}", b.red_main_ci_runs, b.main_ci_runs);
    if !b.publication.merges_without_task.is_empty() {
        let _ = writeln!(out, "  Excluded main merges with no identified task: {}", b.publication.merges_without_task.len());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        parse_time(s).unwrap()
    }

    /// `git` in an isolated config, committer-dated when `date` is given.
    fn git(repo: &Path, date: Option<&str>, args: &[&str]) -> String {
        let mut command = crate::bounded_process::Command::new("git");
        command.current_dir(repo).args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test");
        if let Some(date) = date {
            command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// The day-0 shape: most main merges were landed by another machine, so this
    /// machine has no merge record for them; release PRs land no task; the
    /// Rust suite cost is paid on hosted runners by lane and main pushes.
    #[cfg(unix)]
    #[test]
    fn baseline_counts_every_main_landing_and_only_hosted_lane_and_main_minutes() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, None, &["init", "-q", "-b", "main"]);
        let classifier = repo.join("scripts/classify-ci-diff.sh");
        std::fs::create_dir_all(classifier.parent().unwrap()).unwrap();
        std::fs::write(&classifier, include_str!("../../../scripts/classify-ci-diff.sh")).unwrap();
        git(repo, None, &["add", "-A"]);
        git(repo, Some("2026-12-15T12:00:00Z"), &["commit", "-qm", "root"]);
        git(repo, Some("2026-12-15T12:05:00Z"), &["update-ref", "-m", "fetch origin main",
            "refs/remotes/origin/main", "HEAD"]);
        let mut sources = vec![];
        for (branch, file, message) in [
            ("factory/a", "crates/x/src/lib.rs", "fix(x): a (cas-a)"),
            ("factory/b", "hub-web/src/app.ts", "fix(web): b (cas-b)"),
            ("factory/c", "crates/x/src/c.rs", "fix(x): c (cas-c)"),
            ("release/v1", "notes/v1.txt", "release v1"),
        ] {
            git(repo, None, &["checkout", "-q", "-b", branch, "main"]);
            let path = repo.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, message).unwrap();
            git(repo, None, &["add", "-A"]);
            git(repo, Some("2026-12-15T13:00:00Z"), &["commit", "-qm", message]);
            sources.push(git(repo, None, &["rev-parse", "HEAD"]));
            git(repo, None, &["checkout", "-q", "main"]);
        }
        let landed: Vec<_> = [("factory/a", "19"), ("factory/b", "20"), ("factory/c", "21"), ("release/v1", "22")]
            .into_iter()
            .map(|(branch, hour)| {
                git(repo, Some(format!("2026-12-15T{hour}:00:00Z").as_str()), &["merge", "-q", "--no-ff", "--no-edit", branch]);
                git(repo, None, &["rev-parse", "HEAD"])
            })
            .collect();

        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tasks(id TEXT, notes TEXT); CREATE TABLE prompt_queue(id INTEGER PRIMARY KEY, prompt TEXT);
             CREATE TABLE observed_delivery_merges(task_id TEXT, target_branch TEXT, source_commit_sha TEXT,
                                                   merge_commit_sha TEXT, created_at TEXT);
             CREATE TABLE delivery_cycles(task_id TEXT, anchors TEXT);",
        )
        .unwrap();
        for (task, park) in [("cas-a", "2026-12-15 18:00"), ("cas-b", "2026-12-15 19:30"), ("cas-c", "2026-12-15 20:30")] {
            let notes = format!("[{park}] Close rejected: MERGE REQUIRED. Task parked as awaiting_merge;");
            db.execute("INSERT INTO tasks VALUES(?1, ?2)", rusqlite::params![task, notes]).unwrap();
        }
        // cas-a: recorded merge here; cas-b: delivery cycle; cas-c: only its commit names it.
        db.execute("INSERT INTO observed_delivery_merges VALUES('cas-a','main',?1,?2,'2026-12-15T19:00:05Z')",
            [&sources[0], &landed[0]]).unwrap();
        db.execute("INSERT INTO delivery_cycles VALUES('cas-b', ?1)", [serde_json::json!([sources[1]]).to_string()]).unwrap();

        let window = (at("2026-12-15T18:40:00Z"), at("2026-12-16T18:40:00Z"));
        let found = landings(repo, &db, "main", window).unwrap();
        let first_parks = parks(&db).unwrap();
        let job = |hosted, start: &str, end: &str| Job { hosted, started: Some(at(start)), completed: Some(at(end)) };
        let run = |id, path: &str, event: &str, branch: &str, conclusion: &str, created: &str, jobs| Run {
            id, path: path.into(), event: event.into(), branch: branch.into(),
            conclusion: Some(conclusion.into()), created: at(created), jobs,
        };
        let runs = vec![
            run(1, ".github/workflows/lane.yml", "push", "factory/a", "success", "2026-12-15T18:50:00Z", vec![
                job(true, "2026-12-15T18:51:00Z", "2026-12-15T19:03:00Z"),
                job(false, "2026-12-15T18:51:00Z", "2026-12-15T19:51:00Z"),
                Job { hosted: true, started: Some(at("2026-12-15T18:51:00Z")), completed: None },
            ]),
            run(2, MAIN_CI, "push", "main", "failure", "2026-12-15T19:00:30Z", vec![job(true, "2026-12-15T19:01:00Z", "2026-12-15T19:07:00Z")]),
            run(3, MAIN_CI, "push", "main", "success", "2026-12-15T20:00:30Z", vec![]),
            // Outside the window, a scheduled watchdog, and a pull request run: none count.
            run(4, MAIN_CI, "push", "main", "failure", "2026-12-15T18:00:00Z", vec![job(true, "2026-12-15T18:01:00Z", "2026-12-15T19:01:00Z")]),
            run(5, ".github/workflows/merge-queue-watchdog.yml", "schedule", "main", "failure", "2026-12-15T19:00:00Z", vec![job(true, "2026-12-15T19:00:00Z", "2026-12-15T20:00:00Z")]),
            run(6, MAIN_CI, "pull_request", "release/v1", "failure", "2026-12-15T21:30:00Z", vec![job(true, "2026-12-15T21:30:00Z", "2026-12-15T22:30:00Z")]),
        ];
        let b = compute(window, "main", &found, &first_parks, &runs);

        assert_eq!(b.landed_deliveries, 3, "{:?}", b.deliveries);
        assert_eq!(b.merges_without_task, vec![landed[3].clone()]);
        // The hub-web-only delivery is not a Rust delivery; a: 60 min, c: 30 min.
        assert_eq!((b.rust_deliveries, b.rust_park_to_main_samples), (2, 2));
        assert_eq!(b.park_to_main_median_minutes, Some(45.0));
        assert_eq!(b.park_to_main_p90_minutes, Some(60.0));
        // 12 + 6 hosted minutes over 3 landed deliveries.
        assert_eq!((b.hosted_jobs, b.hosted_jobs_without_timing, b.lane_and_main_push_runs), (3, 1, 3));
        assert_eq!(b.hosted_runner_minutes, 18.0);
        assert_eq!(b.hosted_runner_minutes_per_landed_delivery, Some(6.0));
        assert_eq!((b.main_ci_runs, b.red_main_ci_runs, b.red_main_ci_run_ids.clone()), (2, 1, vec![2]));
        let text = render(&b);
        assert!(text.contains("p50 45.0 min, p90 60.0 min"), "{text}");
        assert!(text.contains("Red main CI runs: 1 of 2"), "{text}");
        assert_eq!((b.publication.all.timed, b.publication.all.unknown), (0, 3));
        assert_eq!(b.publication.all.fraction_under_20, None);

        // Prebuilt A and B share one main push. Only B is under 20 min.
        // Neither a repair nor a relay may move A's exact first park.
        db.execute_batch("DELETE FROM observed_delivery_merges;
            UPDATE tasks SET notes='[2026-12-15 20:00] Close rejected: test. Task parked as awaiting_merge; [CAS_PARK parked_at=2026-12-15T20:00:00Z]
[2026-12-15 20:15] Close rejected: repair. Task parked as awaiting_merge;' WHERE id='cas-a';
            UPDATE tasks SET notes='[2026-12-15 20:00] Close rejected: test. Task parked as awaiting_merge;' WHERE id='cas-b';
            UPDATE tasks SET notes=notes || ' [CAS_PARK parked_at=2026-12-15T20:30:00Z]' WHERE id='cas-c';").unwrap();
        for (i, task) in ["cas-a", "cas-b"].iter().enumerate() {
            db.execute("INSERT INTO observed_delivery_merges VALUES(?1,'main',?2,?3,'2026-12-15T20:20:05Z')",
                [*task, &sources[i], &landed[1]]).unwrap();
            let prompt = format!(r#"<task-lifecycle transition="task_awaiting_merge" task_id="{task}" old="in_progress" new="awaiting_merge" occurrence="2026-12-15T20:00:01Z">"#);
            db.execute("INSERT INTO prompt_queue(prompt) VALUES(?1)", [prompt]).unwrap();
        }
        let pushed = "2026-12-15T20:20:00Z";
        git(repo, Some(pushed), &["update-ref", "-m", "update by push", "refs/remotes/origin/main", &landed[1]]);
        git(repo, Some("2026-12-15T21:05:00Z"), &["update-ref", "-m", "fetch origin main: fast-forward",
            "refs/remotes/origin/main", &landed[2]]);
        let first_parks = parks(&db).unwrap();
        let report = |range| compute(range, "main", &landings(repo, &db, "main", range).unwrap(), &first_parks, &runs);
        let before = report((window.0, at(pushed)));
        assert_eq!(before.landed_deliveries, 2);
        assert!(before.publication.deliveries.is_empty());
        // The historical seven-day window starts at the second commit.
        assert_eq!(report((at("2026-12-15T20:00:00Z"), window.1)).landed_deliveries, 3);
        let after = report((at(pushed), window.1));
        assert_eq!(after.landed_deliveries, 1);
        let p = &after.publication;
        assert_eq!((p.all.timed, p.all.unknown, p.all.under_20), (2, 1, 1));
        assert_eq!(p.all.fraction_under_20, Some(0.5));
        assert_eq!(p.all.p90_minutes, Some(20.0));
        assert_eq!((p.rust.timed, p.rust.unknown, p.rust.under_20), (1, 1, 0));
        assert_eq!(p.deliveries[0].merge, landed[0]);
        assert_eq!(p.deliveries[0].published_at, Some(at(pushed)));
        assert!(render(&after).contains("1/2 (50.0%)"), "{}", render(&after));

        let batch = (at(pushed), at("2026-12-15T20:21:00Z"));
        db.execute("DELETE FROM observed_delivery_merges WHERE task_id='cas-a'", []).unwrap();
        let missing = report(batch);
        assert_eq!(missing.landed_deliveries, 0);
        let p = &missing.publication;
        assert_eq!((p.all.timed, p.all.unknown, p.all.under_20, p.all.p90_minutes), (2, 0, 1, Some(20.0)));
        assert_eq!((p.rust.timed, p.rust.under_20), (1, 0));
        let initiator = &p.deliveries[0];
        assert_eq!(initiator.task_id, "cas-a");
        assert_eq!(initiator.tip, landed[1]);
        assert_eq!(initiator.observed_at, None);
        assert_eq!(initiator.published_at, Some(at(pushed)));
        assert_eq!(initiator.park_to_main_minutes, Some(20.0));
        assert!(render(&missing).contains("2 timed, 0 unknown, 1/2 (50.0%)"));

        // A proof correction observes all three sources at a later containing
        // tip. A and B already shipped together, and C was only fetched here.
        git(repo, Some("2026-12-15T22:10:00Z"), &["update-ref", "-m", "update by push",
            "refs/remotes/origin/main", &landed[3]]);
        db.execute("DELETE FROM observed_delivery_merges", []).unwrap();
        for (task, source) in ["cas-a", "cas-b", "cas-c"].iter().zip(&sources) {
            db.execute("INSERT INTO observed_delivery_merges VALUES(?1,'main',?2,?3,'2026-12-15T22:10:05Z')",
                [*task, source, &landed[3]]).unwrap();
        }
        let early = report(batch).publication;
        assert_eq!(early.all.timed, 2);
        assert!(early.deliveries.iter().all(|d| d.tip == landed[1] && d.published_at == Some(at(pushed))));
        let wide = report(window).publication;
        assert_eq!((wide.all.timed, wide.all.unknown, wide.all.p90_minutes), (2, 1, Some(20.0)));

        // An anchor advance is neither a relay-only park nor a refinement
        // of a minute-only note. The legacy series still refines both.
        db.execute_batch("UPDATE tasks SET notes='' WHERE id='cas-a';
            UPDATE prompt_queue SET prompt=replace(replace(prompt,'in_progress','awaiting_merge'),'20:00:01','20:00:45');
            INSERT INTO prompt_queue(prompt) SELECT replace(replace(prompt,'old=\"awaiting_merge\"','old=\"in_progress\"'),
                '20:00:45','20:00:50') FROM prompt_queue WHERE prompt LIKE '%cas-b%';").unwrap();
        let repaired = parks(&db).unwrap();
        for task in ["cas-a", "cas-b"] {
            assert_eq!(repaired[task].parked_at, at("2026-12-15T20:00:45Z"));
        }
        let result = compute(batch, "main", &landings(repo, &db, "main", batch).unwrap(), &repaired, &runs);
        assert_eq!((result.publication.all.timed, result.publication.all.unknown), (0, 2));

        git(repo, None, &["update-ref", "-d", "refs/remotes/origin/main"]);
        git(repo, Some("2026-12-15T22:30:00Z"), &["update-ref", "-m", "update by push",
            "refs/remotes/origin/main", &landed[3]]);
        let expired = report(window).publication;
        assert_eq!((expired.all.timed, expired.all.unknown), (0, 3));
    }
}
