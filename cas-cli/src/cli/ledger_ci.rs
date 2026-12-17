//! CI baseline sensor (CI v2 phase 0): minutes from first park to landing on
//! main for Rust deliveries, GitHub-hosted runner-minutes per landed delivery,
//! and red main CI runs, over one `[since, until)` window.
//!
//! Landings come from main's first-parent history, not from this machine's
//! merge records, because another machine's supervisor lands deliveries too.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;
use serde::Serialize;

use super::{git_output, median, parse_time, sensors};

/// One first-parent merge on main.
#[derive(Debug)]
pub(super) struct Landing {
    pub merge: String,
    pub landed_at: DateTime<Utc>,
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
pub(super) struct Baseline {
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    main_ref: String,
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
    first_parks: &BTreeMap<String, DateTime<Utc>>,
    runs: &[Run],
) -> Baseline {
    let mut deliveries = vec![];
    let mut seen = BTreeSet::new();
    let mut merges_without_task = vec![];
    let mut ordered: Vec<_> = landings.iter().filter(|l| in_window(l.landed_at, since, until)).collect();
    ordered.sort_by_key(|l| l.landed_at);
    for landing in ordered {
        if landing.tasks.is_empty() {
            merges_without_task.push(landing.merge.clone());
        }
        for task in landing.tasks.iter().filter(|task| seen.insert((*task).clone())) {
            let first_park = first_parks.get(task).copied().filter(|at| *at <= landing.landed_at);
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

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.table_exists(None, name)?)
}

/// First-parent merges on `main_ref` that landed in the window, each mapped to
/// the Cassy tasks it delivered and to CI's own Rust classification.
pub(super) fn landings(
    repo: &Path,
    db: &Connection,
    main_ref: &str,
    (since, until): (DateTime<Utc>, DateTime<Utc>),
) -> Result<Vec<Landing>> {
    let classifier = repo.join("scripts/classify-ci-diff.sh");
    ensure!(classifier.is_file(), "{} is missing; this sensor measures the Cassy source repository", classifier.display());
    let floor = format!("--since={}", (since - Duration::days(2)).to_rfc3339());
    let log = git_output(repo, &["log", "--first-parent", "--merges", "--format=%H %P %cI", floor.as_str(), main_ref])
        .with_context(|| format!("git log {main_ref} failed"))?;
    let mut out = vec![];
    for line in log.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [merge, base, source, .., at] = fields[..] else { continue };
        let landed_at = parse_time(at).context("merge commit time unreadable")?;
        if !in_window(landed_at, since, until) {
            continue;
        }
        let class = crate::bounded_process::Command::new("bash")
            .current_dir(repo)
            .arg(&classifier)
            .args([base, merge])
            .output()
            .context("classify-ci-diff.sh could not start")?;
        let mut tasks = BTreeSet::new();
        if table_exists(db, "observed_delivery_merges")? {
            let mut stmt = db.prepare("SELECT task_id FROM observed_delivery_merges WHERE merge_commit_sha=?1")?;
            for task in stmt.query_map([merge], |r| r.get::<_, String>(0))? {
                tasks.insert(task?);
            }
        }
        if table_exists(db, "delivery_cycles")? {
            let mut stmt = db.prepare("SELECT task_id, anchors FROM delivery_cycles WHERE instr(anchors, ?1) > 0")?;
            for row in stmt.query_map([source], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (task, anchors) = row?;
                if serde_json::from_str::<Vec<String>>(&anchors).is_ok_and(|a| a.iter().any(|s| s == source)) {
                    tasks.insert(task);
                }
            }
        }
        if tasks.is_empty()
            // A delivery this machine never recorded: its commits name the task.
            && let Some(task) = git_output(repo, &["log", "-1", "--format=%s", source])
                .and_then(|subject| subject.trim_end().strip_suffix(')')?.rsplit_once('(').map(|(_, id)| id.to_owned()))
            && db.query_row("SELECT 1 FROM tasks WHERE id=?1", [&task], |_| Ok(())).is_ok()
        {
            tasks.insert(task);
        }
        out.push(Landing {
            merge: merge.into(),
            landed_at,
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
    let first_parks: BTreeMap<_, _> = sensors::parks(&db)?.into_iter().map(|p| (p.task_id, p.parked_at)).collect();
    let landings = landings(repo_root, &db, main_ref, (since, until))?;
    let runs = runs(&actions, since, until)?;
    let tip = git_output(repo_root, &["rev-parse", "--short=10", main_ref]).unwrap_or_default();
    Ok(compute((since, until), &format!("{main_ref}@{tip}"), &landings, &first_parks, &runs))
}

pub(super) fn render(b: &Baseline) -> String {
    let minutes = |m: Option<f64>| m.map_or_else(|| "unknown".into(), |m| format!("{m:.1} min"));
    let mut out = String::new();
    let _ = writeln!(out, "CI baseline [{}, {}) on {}", b.since.to_rfc3339(), b.until.to_rfc3339(), b.main_ref);
    let _ = writeln!(
        out,
        "  First park to main, Rust deliveries: p50 {}, p90 {} ({} of {} with a park record; {} landed deliveries)",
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
    if !b.merges_without_task.is_empty() {
        let _ = writeln!(out, "  Main merges with no Cassy task (release or epic PRs): {}", b.merges_without_task.len());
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
            "CREATE TABLE tasks(id TEXT, notes TEXT); CREATE TABLE prompt_queue(id INTEGER, prompt TEXT);
             CREATE TABLE observed_delivery_merges(task_id TEXT, merge_commit_sha TEXT);
             CREATE TABLE delivery_cycles(task_id TEXT, anchors TEXT);",
        )
        .unwrap();
        for (task, park) in [("cas-a", "2026-12-15 18:00"), ("cas-b", "2026-12-15 19:30"), ("cas-c", "2026-12-15 20:30")] {
            let notes = format!("[{park}] Close rejected: MERGE REQUIRED. Task parked as awaiting_merge;");
            db.execute("INSERT INTO tasks VALUES(?1, ?2)", rusqlite::params![task, notes]).unwrap();
        }
        // cas-a: recorded merge here; cas-b: delivery cycle; cas-c: only its commit names it.
        db.execute("INSERT INTO observed_delivery_merges VALUES('cas-a', ?1)", [&landed[0]]).unwrap();
        db.execute("INSERT INTO delivery_cycles VALUES('cas-b', ?1)", [serde_json::json!([sources[1]]).to_string()]).unwrap();

        let window = (at("2026-12-15T18:40:00Z"), at("2026-12-16T18:40:00Z"));
        let found = landings(repo, &db, "main", window).unwrap();
        let first_parks: BTreeMap<_, _> = sensors::parks(&db).unwrap().into_iter().map(|p| (p.task_id, p.parked_at)).collect();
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
    }
}
