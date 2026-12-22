//! `cas scorecard` (alias `cas ledger report`) and `cas ledger`: north-star numbers and feature verdicts from `quality_events`.
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use crate::bounded_process::Command;

use anyhow::{Context, Result, bail};
use cas_store::{
    AgentStore, CheckOutcome, FeedbackSource, FeedbackVerdict, ObservedDeliveryMerge,
    QualityEvent, QualityPayload, TaskStore,
};
use chrono::{DateTime, Duration, Local, Utc};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};

use super::Cli;

#[path = "ledger_scorers.rs"]
mod scorers;
#[path = "ledger_sensors.rs"]
mod sensors;
#[path = "ledger_health.rs"]
mod health;
#[path = "ledger_window.rs"]
mod window;
#[path = "ledger_time_sinks.rs"]
mod time_sinks;
#[path = "ledger_slips.rs"]
mod slips;
#[path = "ledger_ci.rs"]
mod ci;

#[derive(Args)]
pub struct ScorecardArgs {
    /// Release tag, vX.Y.Z. Omit for work since the last release.
    #[arg(long)]
    release: Option<String>,
    /// Start of a recorded-row window (inclusive, RFC3339).
    #[arg(long, requires = "until", conflicts_with = "release")]
    since: Option<DateTime<Utc>>,
    /// End of a recorded-row window (exclusive, RFC3339).
    #[arg(long, requires = "since", conflicts_with = "release")]
    until: Option<DateTime<Utc>>,
    /// Read local rows only; do not pull from Cloud first
    #[arg(long)]
    offline: bool,
    /// Refresh GitHub sensor rows for this bounded window before replaying it.
    #[arg(long, requires = "since", conflicts_with = "offline")]
    capture: bool,
    /// Exit 76 and name each BROKEN sensor when the report cannot be trusted
    #[arg(long, conflicts_with = "since")]
    check: bool,
}

/// `cas scorecard --check` exit status when a sensor is BROKEN; release prep refuses on it.
const BROKEN_SENSOR_EXIT: i32 = 76;

#[derive(Args)]
pub struct LedgerArgs {
    #[command(subcommand)]
    command: LedgerCommand,
}

#[derive(Subcommand)]
enum LedgerCommand {
    /// Alias of `cas scorecard`
    #[command(hide = true)]
    Report(ScorecardArgs),
    /// Turn history already on disk into events, including filed Cassy problems (safe to rerun)
    Backfill {
        /// How many days of task notes and verifications to read
        #[arg(long, default_value_t = 30)]
        days: i64,
        /// Push/pull the ledger after recording local history
        #[arg(long)]
        sync: bool,
    },
    /// Give a measured range and record who received it; use --preview for a read
    Estimate {
        /// pipeline, walk, task, epic or release
        kind: String,
        /// Stage name, task id or release version
        subject: String,
        /// Bind a pipeline promise to the SHA whose completion will settle it
        #[arg(long)]
        instance: Option<String>,
        #[arg(long, default_value = "operator")]
        recipient: String,
        #[arg(long, default_value_t = 20)]
        runs: usize,
        #[arg(long)]
        preview: bool,
    },
    /// First park to main push (90% under 20 min), CI v2 estimates, hosted minutes and red main CI runs
    Ci {
        /// Window start (inclusive, RFC3339); defaults to seven days before --until
        #[arg(long)]
        since: Option<DateTime<Utc>>,
        /// Window end (exclusive, RFC3339); defaults to now
        #[arg(long)]
        until: Option<DateTime<Utc>>,
        /// Main history to inspect. Use the publishing clone for origin/main push times
        #[arg(long, default_value = "origin/main")]
        main_ref: String,
    },
    /// Record a published release from its latency receipt (the release train runs this)
    #[command(hide = true)]
    RecordRelease {
        /// Path to release-latency.receipt
        #[arg(long)]
        receipt: std::path::PathBuf,
    },
}

pub fn execute_scorecard(args: &ScorecardArgs, cli: &Cli, cas_root: &Path) -> Result<()> {
    if let (Some(since), Some(until)) = (args.since, args.until) {
        if args.capture && since < until {
            sensors::capture(cas_root, since, until);
        }
        let report = window::build(cas_root, since, until)?;
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}{}", render(&report.ledger), window::render(&report.efficiency));
        }
        return Ok(());
    }
    if !args.offline {
        pull_before_report(cas_root);
    }
    let repo = cas_root.parent().unwrap_or(cas_root);
    let mut report = build_report(cas_root, repo, args.release.as_deref())?;
    report.health = health::assess(&report);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    if args.check {
        let broken: Vec<_> = report.health.iter().filter(|h| h.state == health::Health::Broken).collect();
        if !broken.is_empty() {
            eprintln!("scorecard: {} sensor(s) BROKEN for {}", broken.len(), report.release);
            for h in broken {
                eprintln!("  {}: {}", h.sensor, h.reason);
            }
            std::process::exit(BROKEN_SENSOR_EXIT);
        }
    }
    Ok(())
}

pub fn execute(args: &LedgerArgs, cli: &Cli, cas_root: &Path) -> Result<()> {
    match &args.command {
        LedgerCommand::Report(report) => execute_scorecard(report, cli, cas_root)?,
        LedgerCommand::Backfill { days,sync } => {
            let since = Utc::now() - Duration::days(*days);
            let inserted = crate::quality_ledger::backfill(cas_root, since)?;
            let gh = std::env::var_os(crate::github_issue_attach::GH_BIN_ENV)
                .filter(|value| !value.is_empty())
                .map_or_else(|| std::path::PathBuf::from("gh"), std::path::PathBuf::from);
            let pipeline = crate::quality_ledger::estimates::github_history(cas_root, 20, since);
            let (pipeline_inserted, pipeline_skipped) = match pipeline {
                Ok(n) => (n,None), Err(error) => (0,Some(error.to_string())),
            };
            let friction = crate::quality_ledger::backfill_friction(cas_root, since, &gh)?;
            let cloud_sync=if *sync { sync_ledger(cas_root)? } else { None };
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({
                        "cloud_sync": cloud_sync,
                        "inserted": inserted + pipeline_inserted + friction.tasks + friction.issues,
                        "pipeline_samples": pipeline_inserted,
                        "pipeline_skipped": pipeline_skipped,
                        "friction_tasks": friction.tasks,
                        "friction_issues": friction.issues,
                        "friction_issues_skipped": friction.issues_skipped,
                    })
                );
            } else {
                if *sync { println!("Cloud sync: {}",cloud_sync.map_or_else(||"not logged in".into(),|s|format!("{} pushed, {} pulled, {} refused, unavailable={}",s.pushed,s.pulled,s.refused,s.capability_absent))); }
                println!("Recorded {pipeline_inserted} measured pipeline samples.");
                if let Some(reason)=pipeline_skipped { println!("Pipeline history skipped: {reason}"); }
                println!("Recorded {inserted} events from the last {days} days of history.");
                println!(
                    "Recorded {} friction row(s): {} Cassy bug task(s), {} Cassy issue(s).",
                    friction.tasks + friction.issues,
                    friction.tasks,
                    friction.issues
                );
                if let Some(reason) = &friction.issues_skipped {
                    println!("Cassy issues skipped: {reason}");
                }
            }
        }
        LedgerCommand::Estimate { kind,subject,instance,recipient,runs,preview } => {
            if kind == "pipeline" && !preview && instance.is_none() {
                bail!("pipeline estimates need --instance <sha> so completion can settle the promise; use --preview for a read");
            }
            let result=crate::quality_ledger::estimates::estimate(cas_root,kind,subject,instance.as_deref(),recipient,*runs,!preview)?;
            if cli.json { println!("{}",serde_json::to_string_pretty(&result)?); }
            else { println!("{}",result.render());
                for reference in result.references { println!("  {}: {:.1} min",reference.id,reference.minutes); }
            }
        }
        LedgerCommand::Ci { since, until, main_ref } => {
            let until = until.unwrap_or_else(Utc::now);
            let baseline = ci::measure(cas_root, since.unwrap_or(until - Duration::days(7)), until, main_ref)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&baseline)?);
            } else {
                print!("{}", ci::render(&baseline));
            }
        }
        LedgerCommand::RecordRelease { receipt } => {
            let repo = cas_root.parent().unwrap_or(cas_root);
            let version = record_release(cas_root, repo, receipt)?;
            println!("Recorded release {version}.");
        }
    }
    Ok(())
}

/// A report reads the fleet's rows, so it asks for them first. Being offline or
/// on a server without the route still leaves a correct local report.
fn pull_before_report(cas_root: &Path) {
    match sync_ledger(cas_root) {
        Ok(Some(summary)) if summary.deferred => eprintln!("scorecard: showing local rows; another cloud sync round is running, so fleet rows may be stale"),
        Ok(_) => {}
        Err(error) => tracing::warn!(%error,"scorecard: showing local rows; cloud sync failed"),
    }
}
fn sync_ledger(cas_root:&Path)->Result<Option<crate::cloud::syncer::quality_events::QualitySyncSummary>> {
    use crate::cloud::{CloudConfig,CloudSyncer,CloudSyncerConfig,SyncQueue};
    let config=CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)?;
    if !config.is_logged_in() { return Ok(None); }
    let queue=std::sync::Arc::new(SyncQueue::open(cas_root)?); queue.init()?;
    let project_id=crate::cloud::resolve_canonical_id_for_sync(cas_root)?;
    let syncer=CloudSyncer::new_for_project(queue,config,CloudSyncerConfig::default(),project_id,cas_root);
    Ok(Some(syncer.sync_quality_events(true)?))
}

/// Trimmed stdout of a successful git command, empty output included.
fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").current_dir(repo).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    git_output(repo, args).filter(|text| !text.is_empty())
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.trim()).ok().map(|time| time.with_timezone(&Utc))
}

fn tag_time(repo: &Path, tag: &str) -> Option<DateTime<Utc>> {
    parse_time(&git(repo, &["log", "-1", "--format=%cI", tag])?)
}

fn previous_tag(repo: &Path, tag: &str) -> Option<String> {
    git(repo, &["describe", "--tags", "--abbrev=0", &format!("{tag}^")])
}

fn minutes_between(from: DateTime<Utc>, to: DateTime<Utc>) -> f64 {
    (to - from).num_seconds().max(0) as f64 / 60.0
}

pub(crate) fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    })
}

/// Median minutes from a commit's author time to its landing on the first-parent
/// line, across the commits this tag added.
fn commit_to_main_minutes(repo: &Path, tag: &str) -> Option<f64> {
    let previous = previous_tag(repo, tag)?;
    let landings = git(
        repo,
        &["log", "--first-parent", "--format=%H %cI", &format!("{previous}..{tag}")],
    )?;
    let mut minutes = Vec::new();
    for landing in landings.lines() {
        let (sha, landed_at) = landing.split_once(' ')?;
        let landed_at = parse_time(landed_at)?;
        let range = format!("{sha}^1..{sha}");
        let authored = git(repo, &["log", "--no-merges", "--format=%aI", &range]).unwrap_or_default();
        minutes.extend(
            authored
                .lines()
                .filter_map(parse_time)
                .map(|authored_at| minutes_between(authored_at, landed_at)),
        );
    }
    median(minutes)
}

/// A measured value, or the reason it could not be measured. Missing data is
/// never reported as zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Measure<T> {
    Known(T),
    Unknown { unknown: String },
}

fn unknown<T>(reason: impl Into<String>) -> Measure<T> {
    Measure::Unknown { unknown: reason.into() }
}

impl<T> Measure<T> {
    fn render(&self, known: impl FnOnce(&T) -> String) -> String {
        match self {
            Measure::Known(value) => known(value),
            Measure::Unknown { unknown } => format!("unknown ({unknown})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct LandingSpread {
    median_minutes: f64,
    p90_minutes: f64,
    deliveries: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct LineChurn {
    added: u64,
    removed: u64,
}

/// New checks: net `#[test]` attributes in Rust sources plus CI workflow jobs
/// that did not exist at the start of the range.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct NewChecks {
    total: i64,
    tests: i64,
    ci_jobs: i64,
}

#[derive(Debug, Serialize)]
struct SpeedRow {
    commit_to_main: Measure<LandingSpread>,
    main_to_published_minutes: Measure<f64>,
}

#[derive(Debug, Serialize)]
struct ComplexityRow {
    lines: Measure<LineChurn>,
    config_keys: Measure<i64>,
    checks: Measure<NewChecks>,
}

/// Where `cas config set` keys are declared (`ConfigMeta { key: .. }`): the
/// runtime crate, or cas-cli at revisions before the crate split.
const CONFIG_REGISTRY_PATHS: [&str; 2] = ["crates/cas-runtime/src/config/meta", "cas-cli/src/config/meta"];
const WORKFLOWS_PATH: &str = ".github/workflows";

/// Git revisions bounding a release: its previous tag to its tag, or the
/// newest tag to HEAD for work in progress.
fn release_range(repo: &Path, release: &str, published: bool) -> Result<(String, String), String> {
    if !published {
        let newest = git(repo, &["describe", "--tags", "--abbrev=0"])
            .ok_or("no release tag bounds the work in progress")?;
        return Ok((newest, "HEAD".to_string()));
    }
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("{release}^{{commit}}")])
        .ok_or_else(|| format!("tag {release} is not in this repository"))?;
    let previous = previous_tag(repo, release).ok_or_else(|| format!("no earlier tag bounds {release}"))?;
    Ok((previous, release.to_string()))
}


/// First-parent main landings carry a train's individual deliveries. Recorded
/// merges identify train boundaries; Git also retains deliveries whose local
/// observation was lost. A release preparation commit is not another delivery.
fn delivery_landing_spread(
    db: &rusqlite::Connection,
    recorded: &[ObservedDeliveryMerge],
    repo: &Path,
    from: &str,
    to: &str,
) -> Measure<LandingSpread> {
    let Some(landings) = git_output(repo, &["log", "--first-parent", "--format=%H %cI", &format!("{from}..{to}")]) else {
        return unknown(format!("git log {from}..{to} failed"));
    };
    let known: std::collections::BTreeSet<_> = recorded.iter().map(|m| m.merge_commit_sha.as_str()).collect();
    let mut minutes = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for landing in landings.lines() {
        let Some((sha, at)) = landing.split_once(' ') else { continue };
        let Some(at) = parse_time(at) else { continue };
        let incoming = git(repo, &["log", "--first-parent", "--format=%H %P", &format!("{sha}^1..{sha}^2")])
            .unwrap_or_default();
        let train = incoming.lines().any(|line| line.split_whitespace().next().is_some_and(|id| known.contains(id)));
        let deliveries: Vec<_> = if train {
            incoming.lines().filter_map(|line| {
                let parts: Vec<_> = line.split_whitespace().collect();
                (parts.len() >= 3 || parts.first().is_some_and(|id| known.contains(id))).then(|| parts[0].to_string())
            }).collect()
        } else { vec![sha.to_string()] };
        for delivery in deliveries {
            let recorded = recorded.iter().find(|m| m.merge_commit_sha == delivery);
            let identity = recorded.and_then(|m| {
                let cycles = cas_store::delivery_cycles_with_conn(db, &m.task_id).ok()?;
                cycles.into_iter().find(|c| c.anchors.contains(&m.source_commit_sha)).map(|c| c.cycle_id)
            }).unwrap_or_else(|| recorded.map_or_else(|| delivery.clone(), |m| m.task_id.clone()));
            if !seen.insert(identity) { continue }
            let authored = git(repo, &["log", "--no-merges", "--format=%aI", &format!("{delivery}^1..{delivery}"), "--not", from])
                .unwrap_or_default();
            if let Some(first) = authored.lines().filter_map(parse_time).min() {
                minutes.push(minutes_between(first, at));
            }
        }
    }
    if minutes.is_empty() { return unknown(format!("no deliveries landed in {from}..{to}")) }
    minutes.sort_by(f64::total_cmp);
    Measure::Known(LandingSpread {
        median_minutes: median(minutes.clone()).unwrap_or_default(),
        p90_minutes: crate::quality_ledger::estimates::percentile(&minutes, 0.9),
        deliveries: minutes.len(),
    })
}

/// Minutes from the release commit to publication: the release record's own
/// measure, else its publish time, else the annotated tag's date.
fn main_to_published(
    repo: &Path,
    release: &str,
    published: bool,
    recorded: Option<f64>,
    published_at: Option<DateTime<Utc>>,
) -> Measure<f64> {
    if !published {
        return unknown("not published yet");
    }
    if let Some(minutes) = recorded {
        return Measure::Known(minutes);
    }
    let Some(released) = tag_time(repo, release) else {
        return unknown(format!("tag {release} is not in this repository"));
    };
    let tagged = || {
        git(repo, &["for-each-ref", "--format=%(taggerdate:iso-strict)", &format!("refs/tags/{release}")])
            .and_then(|date| parse_time(&date))
    };
    match published_at.or_else(tagged) {
        Some(at) => Measure::Known(minutes_between(released, at)),
        None => unknown(format!("no release record, and {release} is a lightweight tag")),
    }
}

fn line_churn(repo: &Path, from: &str, to: &str) -> Measure<LineChurn> {
    let Some(stat) = git_output(repo, &["diff", "--shortstat", from, to]) else {
        return unknown(format!("git diff {from} {to} failed"));
    };
    let count = |suffix: &str| -> u64 {
        stat.split(',')
            .find(|part| part.contains(suffix))
            .and_then(|part| part.split_whitespace().next()?.parse().ok())
            .unwrap_or(0)
    };
    Measure::Known(LineChurn { added: count("insertion"), removed: count("deletion") })
}

fn config_keys_at(repo: &Path, rev: &str) -> Option<std::collections::BTreeSet<String>> {
    let registry = CONFIG_REGISTRY_PATHS
        .into_iter()
        .find(|path| git_output(repo, &["cat-file", "-e", &format!("{rev}:{path}")]).is_some())?;
    // `git grep` exits 1 when nothing matches: a registry with no keys yet.
    let found = git_output(repo, &["grep", "-h", "-o", "-E", r#"key: *"[^"]+""#, rev, "--", registry])
        .unwrap_or_default();
    Some(found.lines().filter_map(|line| line.split('"').nth(1).map(str::to_string)).collect())
}

fn new_config_keys(repo: &Path, from: &str, to: &str) -> Measure<i64> {
    let Some(after) = config_keys_at(repo, to) else {
        return unknown(format!("no config registry at {}", CONFIG_REGISTRY_PATHS.join(" or ")));
    };
    let before = config_keys_at(repo, from).unwrap_or_default();
    Measure::Known(after.difference(&before).count() as i64)
}

/// Job ids under a workflow's top-level `jobs:` map.
fn workflow_jobs(text: &str) -> Vec<String> {
    let mut jobs = Vec::new();
    let mut indent: Option<usize> = None;
    let mut in_jobs = false;
    for line in text.lines() {
        let body = line.trim_start();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let depth = line.len() - body.len();
        if depth == 0 {
            in_jobs = line.trim_end() == "jobs:";
            continue;
        }
        if in_jobs && *indent.get_or_insert(depth) == depth
            && let Some((name, _)) = body.split_once(':')
        {
            jobs.push(name.trim().trim_matches(['"', '\'']).to_string());
        }
    }
    jobs
}

fn ci_jobs_at(repo: &Path, rev: &str) -> std::collections::BTreeSet<String> {
    let files = git_output(repo, &["ls-tree", "-r", "--name-only", rev, "--", WORKFLOWS_PATH]).unwrap_or_default();
    files
        .lines()
        .filter(|file| file.ends_with(".yml") || file.ends_with(".yaml"))
        .flat_map(|file| {
            let text = git_output(repo, &["show", &format!("{rev}:{file}")]).unwrap_or_default();
            workflow_jobs(&text).into_iter().map(move |job| format!("{file}#{job}"))
        })
        .collect()
}

fn new_checks(repo: &Path, from: &str, to: &str) -> Measure<NewChecks> {
    let Some(diff) = git_output(repo, &["diff", "-U0", from, to, "--", "*.rs"]) else {
        return unknown(format!("git diff {from} {to} failed"));
    };
    let is_test = |line: &str| {
        let line = line.trim_start();
        line.starts_with("#[test]") || line.starts_with("#[tokio::test")
    };
    let tests = diff
        .lines()
        .map(|line| match line.split_at_checked(1) {
            Some(("+", body)) if !line.starts_with("+++") && is_test(body) => 1,
            Some(("-", body)) if !line.starts_with("---") && is_test(body) => -1,
            _ => 0,
        })
        .sum::<i64>();
    let before = ci_jobs_at(repo, from);
    let ci_jobs = ci_jobs_at(repo, to).difference(&before).count() as i64;
    Measure::Known(NewChecks { total: tests + ci_jobs, tests, ci_jobs })
}

fn release_shape(
    db: &rusqlite::Connection,
    merges: &[ObservedDeliveryMerge],
    repo: &Path,
    release: &str,
    published: bool,
    recorded_publish_minutes: Option<f64>,
    published_at: Option<DateTime<Utc>>,
) -> (SpeedRow, ComplexityRow) {
    let main_to_published_minutes =
        main_to_published(repo, release, published, recorded_publish_minutes, published_at);
    match release_range(repo, release, published) {
        Ok((from, to)) => (
            SpeedRow { commit_to_main: delivery_landing_spread(db, merges, repo, &from, &to), main_to_published_minutes },
            ComplexityRow {
                lines: line_churn(repo, &from, &to),
                config_keys: new_config_keys(repo, &from, &to),
                checks: new_checks(repo, &from, &to),
            },
        ),
        Err(reason) => (
            SpeedRow { commit_to_main: unknown(reason.clone()), main_to_published_minutes },
            ComplexityRow { lines: unknown(reason.clone()), config_keys: unknown(reason.clone()), checks: unknown(reason) },
        ),
    }
}

fn record_release(cas_root: &Path, repo: &Path, receipt: &Path) -> Result<String> {
    let text = std::fs::read_to_string(receipt)
        .with_context(|| format!("read {}", receipt.display()))?;
    let fields: BTreeMap<&str, &str> = text.lines().filter_map(|line| line.split_once('=')).collect();
    let tag = fields.get("TAG").copied().context("receipt has no TAG")?;
    let version = cas_store::normalize_release_version(tag)
        .with_context(|| format!("receipt TAG is not a version: {tag}"))?;
    let published_at = fields
        .get("PUBLISHED_AT")
        .and_then(|value| parse_time(value))
        .context("receipt has no valid PUBLISHED_AT")?;
    let main_to_published = fields
        .get("MAIN_LANDED_AT")
        .and_then(|value| parse_time(value))
        .map(|landed_at| minutes_between(landed_at, published_at));
    let previous = previous_tag(repo, tag).and_then(|previous| tag_time(repo, &previous));
    let ejections = cas_store::quality_events_between(cas_root, previous, Some(published_at))?
        .iter()
        .filter(|event| {
            event.project_id.is_empty()
                && matches!(
                    &event.payload,
                    QualityPayload::CheckRun { stage: cas_store::CheckStage::Queue, outcome: CheckOutcome::Fail, .. }
                )
        })
        .count() as u32;
    let mut event = cas_store::NewQualityEvent::new(
        format!("release|{version}"),
        QualityPayload::Release {
            commit_to_main_minutes: commit_to_main_minutes(repo, tag),
            main_to_published_minutes: main_to_published,
            ejections,
            rescues: fields
                .get("INTERVENTIONS")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
        },
    );
    event.occurred_at = published_at;
    event.release_version = Some(version.clone());
    crate::quality_ledger::emit(cas_root, &event);
    // A full release sample uses the receipt's request-to-publication endpoint.
    if let Some(seconds)=fields.get("REQUEST_TO_PUBLISHED_SECS").and_then(|v|v.parse::<f64>().ok()) {
        let mut sample=cas_store::NewQualityEvent::new(format!("release_duration|{version}"),
            QualityPayload::CheckRun { review: None, check_id:"release_total".into(),stage:cas_store::CheckStage::Lane,
                outcome:CheckOutcome::Pass,sha:None,minutes:Some(seconds/60.0) });
        sample.occurred_at=published_at; sample.release_version=Some(version.clone());
        crate::quality_ledger::emit(cas_root,&sample);
    }
    crate::quality_ledger::estimates::complete(cas_root,"release",&version,published_at,None,Some(&version));
    Ok(version)
}

#[derive(Debug, Default, Serialize)]
struct FeatureRow {
    measured: BTreeMap<&'static str, u32>,
    supervisors: BTreeMap<&'static str, u32>,
    injected: u64,
    opened: u64,
    used: u64,
}

#[derive(Debug, Serialize)]
struct EscapeRow {
    project: String,
    task: Option<String>,
    title: Option<String>,
    found_in: String,
    missed_stage: Option<String>,
}

/// One identified Cassy problem and where it stands now (cas-87a2).
#[derive(Debug, Serialize)]
struct FrictionRow {
    reference: String,
    severity: Option<String>,
    title: Option<String>,
    project: Option<String>,
    link: Option<String>,
    /// open, in progress, blocked, awaiting merge, fixed, closed, cancelled or filed.
    state: &'static str,
    status: String,
}

#[derive(Debug, Default, Serialize)]
struct CheckRow {
    pass: u32,
    fail: u32,
    flaky: u32,
    error: u32,
    /// Sum of observed durations, absent when none was observed; rows without
    /// one count in `untimed`, never as zero.
    minutes: Option<f64>,
    /// Longest single observed duration, for spotting impossible samples.
    max_minutes: Option<f64>,
    timed: u32,
    untimed: u32,
}

impl CheckRow {
    fn add(&mut self, outcome: CheckOutcome, minutes: Option<f64>) {
        match outcome {
            CheckOutcome::Pass => self.pass += 1,
            CheckOutcome::Fail => self.fail += 1,
            CheckOutcome::Flaky => self.flaky += 1,
            CheckOutcome::Error => self.error += 1,
        }
        if let Some(minutes) = minutes {
            *self.minutes.get_or_insert(0.0) += minutes;
            self.max_minutes = Some(self.max_minutes.map_or(minutes, |most| most.max(minutes)));
        }
        self.timed += u32::from(minutes.is_some());
        self.untimed += u32::from(minutes.is_none());
    }
}

/// What a check row measures. Only `result` rows are workflow, job or review
/// outcomes; the rest must never enter a failure rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum CheckCohort {
    Result,
    /// `worktree_merge` admission of a lane into its target, not a CI run.
    MergeAdmission,
    /// A queue ejection relayed without its failed run.
    QueueNotice,
    /// Success-only timing samples recorded for estimates.
    DurationSample,
}

fn check_cohort(check_id: &str, outcome: CheckOutcome, minutes: Option<f64>, link: Option<&str>) -> CheckCohort {
    use crate::quality_ledger::{MERGE_GATE_CHECK, MERGE_QUEUE_CHECK};
    match check_id {
        MERGE_GATE_CHECK => CheckCohort::MergeAdmission,
        MERGE_QUEUE_CHECK if outcome == CheckOutcome::Fail && link.is_none() => CheckCohort::QueueNotice,
        // Relay outcomes carry no duration; timed queue rows are pass-only run samples.
        MERGE_QUEUE_CHECK if minutes.is_some() => CheckCohort::DurationSample,
        "release_total" | "release_publish" | "train_tip_suite" | "lane_ci"
            | crate::quality_ledger::RENDERED_PARK_TO_MERGE => CheckCohort::DurationSample,
        id if id.starts_with("task_duration:") => CheckCohort::DurationSample,
        _ => CheckCohort::Result,
    }
}

/// One project's rows for one check in one cohort.
#[derive(Debug, Serialize)]
struct CheckCohortRow {
    project: String,
    cohort: CheckCohort,
    stage: String,
    check_id: String,
    #[serde(flatten)]
    row: CheckRow,
}

/// A run-linked result row, kept with its own run identity.
#[derive(Debug, Serialize)]
struct CheckRunRow {
    check_id: String,
    stage: String,
    outcome: CheckOutcome,
    run_id: Option<u64>,
    /// Workflow and job, when the emitter recorded them.
    title: Option<String>,
    link: String,
    task: Option<String>,
    sha: Option<String>,
    minutes: Option<f64>,
    at: DateTime<Utc>,
}

/// Sums of measured usage, with explicit counts for missing measurements.
#[derive(Debug, Default, Serialize)]
struct TurnTotals {
    wakes: u64,
    no_op_wakes: u64,
    input_tokens: u64,
    output_tokens: u64,
    minutes: f64,
    missing_tokens: u64,
    missing_minutes: u64,
}

impl TurnTotals {
    fn add(&mut self, no_op: bool, input: Option<u64>, output: Option<u64>, minutes: Option<f64>) {
        self.wakes += 1;
        self.no_op_wakes += u64::from(no_op);
        self.input_tokens = self.input_tokens.saturating_add(input.unwrap_or(0));
        self.output_tokens = self.output_tokens.saturating_add(output.unwrap_or(0));
        self.minutes += minutes.unwrap_or(0.0);
        self.missing_tokens += u64::from(input.is_none() || output.is_none());
        self.missing_minutes += u64::from(minutes.is_none());
    }
}

/// Tokens and minutes spent, with the cached share of input kept apart.
/// `input_tokens` includes all cached input. `cached_input_tokens` sums the
/// reported samples and stays absent when no turn reported a cache count.
#[derive(Debug, Default, Serialize)]
struct Spend {
    turns: u64,
    input_tokens: u64,
    cached_input_tokens: Option<u64>,
    missing_cached_turns: u64,
    output_tokens: u64,
    minutes: f64,
}

impl Spend {
    fn add(&mut self, input: Option<u64>, cached: Option<u64>, output: Option<u64>, minutes: Option<f64>) {
        self.turns += 1;
        self.input_tokens = self.input_tokens.saturating_add(input.unwrap_or(0));
        if let Some(cached) = cached {
            self.cached_input_tokens = Some(self.cached_input_tokens.unwrap_or(0).saturating_add(cached));
        } else {
            self.missing_cached_turns += 1;
        }
        self.output_tokens = self.output_tokens.saturating_add(output.unwrap_or(0));
        self.minutes += minutes.unwrap_or(0.0);
    }
}

/// One task's spend, split by `harness/model/effort`.
#[derive(Debug, Default, Serialize)]
struct TaskSpend {
    #[serde(flatten)]
    total: Spend,
    by_split: BTreeMap<String, Spend>,
}

/// How many turns could be attributed, so a mostly-unknown split is visible.
#[derive(Debug, Default, Serialize)]
struct SpendCoverage {
    turns: u64,
    with_model: u64,
    with_task: u64,
}

const NO_TASK: &str = "(no task)";

#[derive(Debug, Serialize)]
struct ReviewRound {
    verification_id: String,
    outcome: CheckOutcome,
    provenance: String,
    at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct DeliveryReviews {
    project: String,
    task: String,
    cycle_id: Option<String>,
    rounds: Vec<ReviewRound>,
}

#[derive(Debug, Serialize)]
struct InterventionRow {
    kind: &'static str,
    title: Option<String>,
    at: DateTime<Utc>,
    actor: Option<String>,
    source: Option<String>,
}

/// Detail rows retain each verdict, including errors and legacy unknowns.
fn review_rows<'a>(events: impl Iterator<Item = &'a QualityEvent> + Clone) -> Vec<DeliveryReviews> {
    let superseded: std::collections::BTreeSet<_> = events.clone().filter_map(|e| match &e.payload {
        QualityPayload::CheckRun { review: Some(r), .. } => r.supersedes.as_deref().map(|id| (e.project_id.as_str(), id)),
        _ => None,
    }).collect();
    let mut rows = BTreeMap::<(String, String, Option<String>), Vec<ReviewRound>>::new();
    let mut seen = std::collections::BTreeSet::new();
    for event in events {
        let QualityPayload::CheckRun { check_id, outcome, review, .. } = &event.payload else { continue };
        if check_id != "task_verifier" || superseded.contains(&(event.project_id.as_str(), event.id.as_str())) { continue }
        let Some(task) = &event.task_id else { continue };
        let id = review.as_ref().map_or(event.id.as_str(), |r| r.verification_id.as_str());
        if !seen.insert((event.project_id.clone(), id.to_string())) { continue }
        rows.entry((project_name(event), task.clone(), review.as_ref().and_then(|r| r.cycle_id.clone())))
            .or_default().push(ReviewRound {
                verification_id: id.to_string(), outcome: *outcome,
                provenance: review.as_ref().map_or_else(|| "unknown".into(), |r| if r.provenance == "legacy" { "unknown".into() } else { r.provenance.clone() }),
                at: event.occurred_at,
            });
    }
    rows.into_iter().map(|((project, task, cycle_id), mut rounds)| {
        rounds.sort_by_key(|r| (r.at, r.verification_id.clone()));
        DeliveryReviews { project, task, cycle_id, rounds }
    }).collect()
}

#[derive(Debug, Serialize)]
struct LedgerReport {
    release: String,
    published: bool,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    events: usize,
    projects: Vec<String>,
    turns: TurnTotals,
    turns_by_notice_kind: BTreeMap<String, TurnTotals>,
    inbox_notices_by_kind: BTreeMap<String, usize>,
    wake_classification_missing_inputs: BTreeMap<String, usize>,
    turns_by_channel: BTreeMap<&'static str, TurnTotals>,
    /// Spend per task (local tasks by id, other projects' as `project/id`), then
    /// by `harness/model/effort`; turns outside any task sit under `(no task)`.
    spend_by_task: BTreeMap<String, TaskSpend>,
    spend_by_split: BTreeMap<String, Spend>,
    spend_coverage: SpendCoverage,
    /// Every sensor as ok, empty or broken, with its reason.
    health: Vec<health::SensorHealth>,
    /// Turns per supervisor (its agent id), then per wake channel.
    turns_by_actor: BTreeMap<String, BTreeMap<&'static str, TurnTotals>>,
    /// Distinct tasks whose delivery merged in the window, from the merge record:
    /// the per-delivery denominator. Unknown when the record does not cover the window.
    deliveries: Measure<usize>,
    /// The merges behind `deliveries`, oldest first.
    merged: Vec<MergedRow>,
    /// Skills, guards, rules and gates the release changed, from git between its tags.
    changes: Measure<Vec<String>>,
    reviews: Vec<DeliveryReviews>,
    /// Weekly per-project supervisor slips and the minutes they cost (cas-4f05).
    slips: slips::Slips,
    /// Rubric scorers with cited hits (cas-a5eb); measurement only.
    scorers: Vec<scorers::Scorer>,
    sensors: sensors::Sensors,
    intervention_rows: Vec<InterventionRow>,
    interventions_total: u32,
    interventions: BTreeMap<&'static str, u32>,
    commit_to_main_minutes: Option<f64>,
    main_to_published_minutes: Option<f64>,
    ejections: u32,
    /// Git-derived speed over the release range; `unknown` carries the reason.
    speed: SpeedRow,
    complexity: ComplexityRow,
    escapes: Vec<EscapeRow>,
    /// This project's workflow, job and review results per stage, inside the
    /// report window. Merge admissions, queue notices, duration samples and
    /// other projects' rows are only in `check_cohorts`.
    checks: BTreeMap<String, CheckRow>,
    check_cohorts: Vec<CheckCohortRow>,
    /// This project's run-linked results; a failed queue run counts once in
    /// `checks` however many deliveries it ejected.
    check_runs: Vec<CheckRunRow>,
    features: BTreeMap<String, FeatureRow>,
    excluded_unscoped_measurements: usize,
    friction: Vec<FrictionRow>,
}

/// `(from, to]` for a release. A release ends at its release event, or at its tag
/// when no event exists yet (history before this ledger). An unknown or omitted
/// release is work in progress since the newest known release.
fn release_window(
    events: &[&QualityEvent],
    repo: &Path,
    release: Option<&str>,
) -> Result<(String, bool, Option<DateTime<Utc>>, Option<DateTime<Utc>>)> {
    let wanted = release
        .map(|raw| {
            cas_store::normalize_release_version(raw)
                .with_context(|| format!("--release must look like vX.Y.Z, got {raw}"))
        })
        .transpose()?;
    let end_of = |version: &str| {
        events
            .iter()
            .find(|event| event.release_version.as_deref() == Some(version))
            .map(|event| event.occurred_at)
            .or_else(|| tag_time(repo, version))
    };
    if let Some(version) = wanted.as_deref()
        && let Some(end) = end_of(version)
    {
        let previous = previous_tag(repo, version)
            .and_then(|previous| end_of(&previous))
            .or_else(|| events.iter().map(|event| event.occurred_at).find(|at| *at < end));
        return Ok((version.to_string(), true, previous, Some(end)));
    }
    let newest_tag = git(repo, &["describe", "--tags", "--abbrev=0"]).and_then(|tag| end_of(&tag));
    let newest_event = events.first().map(|event| event.occurred_at);
    let from = newest_tag.into_iter().chain(newest_event).max();
    Ok((wanted.unwrap_or_else(|| "unreleased".to_string()), false, from, None))
}

fn open_report_db(cas_root: &Path) -> Result<rusqlite::Connection> {
    let path = cas_root.join("cas.db");
    if path.try_exists()? {
        return Ok(cas_store::shared_db::open_read_only(&path)?);
    }
    // Git can still describe a release before this checkout records local rows.
    let db = rusqlite::Connection::open_in_memory()?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}

fn build_report(cas_root: &Path, repo: &Path, release: Option<&str>) -> Result<LedgerReport> {
    let db = open_report_db(cas_root)?;
    let history = cas_store::quality_report_history(&db)?;
    let has_tasks = db.table_exists(None, "tasks")?;
    let releases: Vec<_> = history.iter().rev()
        .filter(|event| event.project_id.is_empty() && matches!(event.payload, QualityPayload::Release { .. }))
        .collect();
    let (name, published, from, to) = release_window(&releases, repo, release)?;
    if from.is_some() && from == to {
        bail!("release {name} has an empty window");
    }
    let in_window = |event: &QualityEvent| {
        // The ledger persists timestamps at whole-second precision.
        from.is_none_or(|at| event.occurred_at.timestamp() > at.timestamp())
            && to.is_none_or(|at| event.occurred_at.timestamp() <= at.timestamp())
    };
    let mut events: Vec<_> = history.iter().filter(|event| in_window(event)).collect();
    // An escape belongs to the release it escaped into, however much later it was
    // found. Work in progress has no such release, so it lists what its window found.
    if published {
        events.retain(|event| !matches!(event.payload, QualityPayload::Escape { .. }));
        events.extend(
            history.iter()
                .filter(|event| {
                    matches!(&event.payload, QualityPayload::Escape { found_in, .. } if *found_in == name)
                }),
        );
    }
    events.retain(|event| !matches!(event.payload, QualityPayload::Intervention { .. })
        || event.release_version.as_deref().is_none_or(|version| version == name));
    events.extend(history.iter().filter(|e| matches!(e.payload, QualityPayload::Intervention { .. })
        && e.release_version.as_deref() == Some(name.as_str())
        && !in_window(e)));
    let merges = cas_store::observed_delivery_merges_with_conn(&db);
    let conn = Arc::new(Mutex::new(db));
    let mut task_store: Arc<dyn TaskStore> =
        Arc::new(cas_store::SqliteTaskStore::with_connection(Arc::clone(&conn)));
    if let Ok(queue) = crate::cloud::SyncQueue::open_read_only(cas_root) {
        task_store = Arc::new(crate::store::QuarantineFilteringTaskStore::new(task_store, Arc::new(queue)));
    }
    let tasks = if has_tasks { task_store.list(None)? } else { Vec::new() };
    let duplicate_rebinds = crate::quality_ledger::duplicate_rebind_ids(cas_root, &history, &tasks);
    events.retain(|event| !event.project_id.is_empty() || !duplicate_rebinds.contains(&event.id));
    let mut report = aggregate(name, published, from, to, &events);
    // Review is the delivery's history, not merely checks that happened between
    // tag timestamps. Keep later/earlier rounds visible with their own dates.
    let reviewed: std::collections::BTreeSet<_> = report.reviews.iter().map(|r| (r.project.clone(), r.task.clone())).collect();
    report.reviews = review_rows(history.iter().filter(|e| {
        matches!(&e.payload, QualityPayload::CheckRun { check_id, review, .. }
            if review.is_some() || check_id == "task_verifier")
            && e.task_id.as_ref().is_some_and(|task| reviewed.contains(&(project_name(e), task.clone())))
    }));
    report.slips = slips::compute(&history, slips::read(cas_root), repo,
        |at| from.is_none_or(|from| at > from) && to.is_none_or(|to| at <= to));
    report.scorers = scorers::score(cas_root, &report);
    report.sensors = sensors::local(cas_root, report.from, report.to);
    let actors = cas_store::SqliteAgentStore::with_connection(Arc::clone(&conn)).list(None).ok();
    let retirements = cas_store::SqliteEventStore::with_connection(Arc::clone(&conn));
    // The replay rebuilds an actor from the agent store or its retirement event.
    let retained = |actor: Option<&str>| actor.is_some_and(|id| {
        actors.as_deref().is_some_and(|rows| rows.iter().any(|a| a.id == id))
            || crate::ui::factory::daemon::runtime::retired_agent(&retirements, id).is_some()
    });
    let superseded: std::collections::BTreeSet<_> = events.iter().filter_map(|e| match &e.payload {
        QualityPayload::Turn { supersedes, .. } => supersedes.as_ref().map(|id| (e.project_id.clone(), id.clone())), _ => None,
    }).collect();
    let has_kind = |kind: &Option<String>| kind.as_ref().is_some_and(|k| k != "unknown" && !k.bytes().all(|b| b.is_ascii_digit()));
    let noticing: std::collections::BTreeSet<_> = events.iter().filter(|e| !superseded.contains(&(e.project_id.clone(), e.id.clone())))
        .filter(|e| matches!(&e.payload, QualityPayload::Turn { notice_kind, .. } if has_kind(notice_kind)))
        .map(|e| e.project_id.clone()).collect();
    for e in &events {
        if superseded.contains(&(e.project_id.clone(), e.id.clone())) { continue }
        if matches!(&e.payload, QualityPayload::Turn { notice_kind, .. } if !has_kind(notice_kind)) {
            let reason = wake_gap_reason(e, retained(e.actor.as_deref()), noticing.contains(&e.project_id));
            *report.wake_classification_missing_inputs.entry(reason.into()).or_default() += 1;
        }
    }
    let published_at = releases.iter()
        .find(|event| published && event.release_version.as_deref() == Some(report.release.as_str()))
        .map(|event| event.occurred_at);
    report.friction = friction_rows(cas_root, repo, &events, tasks);
    (report.speed, report.complexity) = {
        let db = conn.lock().map_err(|_| anyhow::anyhow!("scorecard database lock poisoned"))?;
        report.inbox_notices_by_kind = inbox_notices_by_kind(&db, from, to, false)?;
        release_shape(
            &db, merges.as_deref().unwrap_or_default(), repo, &report.release, published,
            report.main_to_published_minutes, published_at,
        )
    };
    (report.deliveries, report.merged) = merged_in_window(merges, task_store.as_ref(), from, to);
    report.changes = match release_range(repo, &report.release, published) {
        Ok((from, to)) => gate_changes(repo, &from, &to),
        Err(reason) => unknown(reason),
    };
    Ok(report)
}

fn inbox_notices_by_kind(
    db: &rusqlite::Connection,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    inclusive_start: bool,
) -> Result<BTreeMap<String, usize>> {
    if !db.table_exists(None, "prompt_queue")? {
        return Ok(BTreeMap::new());
    }
    let mut columns = db.prepare("PRAGMA table_info(prompt_queue)")?;
    let names: std::collections::HashSet<String> = columns
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;
    if !names.contains("kind") || !names.contains("created_at") {
        return Ok(BTreeMap::new());
    }
    let mut stmt = db.prepare(
        "SELECT kind, created_at FROM prompt_queue
          WHERE kind IS NOT NULL AND (
              kind = 'state'
              OR kind LIKE 'state:%'
              OR kind IN ('notice_digest', 'supervisor_digest', 'worker_peer_copy')
          )",
    )?;
    let mut counts = BTreeMap::new();
    for row in stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
        let (kind, created_at) = row?;
        let Some(at) = scorers::sqlite_time(&created_at) else { continue };
        let after_start = match from {
            None => true,
            Some(start) if inclusive_start => at >= start,
            Some(start) => at.timestamp() > start.timestamp(),
        };
        let before_end = match to {
            None => true,
            Some(end) if inclusive_start => at < end,
            Some(end) => at.timestamp() <= end.timestamp(),
        };
        if !(after_start && before_end) {
            continue;
        }
        let label = cas_store::state_kind_name(&kind).unwrap_or(&kind).to_string();
        *counts.entry(label).or_default() += 1;
    }
    Ok(counts)
}

/// Why a wake has no notice kind. Only this project's own agents can be looked
/// up in this project's agent store: another project's actor is never there, so
/// its absence says nothing. Such a project is judged by what it emits instead.
/// `actor_retained` is whether the replay can rebuild this wake's actor.
fn wake_gap_reason(event: &QualityEvent, actor_retained: bool, project_emits_kinds: bool) -> &'static str {
    if !event.project_id.is_empty() {
        return if project_emits_kinds { "foreign_wake_notice_missing" } else { "emitting_project_records_no_notice_kind" };
    }
    if actor_retained { "notice_kind_not_recovered_from_retained_inputs" } else { health::UNRECOVERABLE_WAKE }
}

/// Where a task stands: `fixed in vX` once a release tag holds its delivery.
fn task_state(repo: &Path, task: &cas_types::Task) -> (&'static str, String) {
    use cas_types::TaskStatus;
    match task.status {
        TaskStatus::Closed => crate::issue_reconcile::delivery_commits(task)
            .into_iter()
            .find_map(|sha| crate::issue_reconcile::release_tag_containing(repo, sha))
            .map_or(("closed", "closed, not in a release yet".to_string()), |tag| {
                ("fixed", format!("fixed in {tag}"))
            }),
        TaskStatus::Open => ("open", "open".into()),
        TaskStatus::InProgress => ("in progress", "in progress".into()),
        TaskStatus::Blocked => ("blocked", "blocked".into()),
        TaskStatus::AwaitingMerge => ("awaiting merge", "awaiting merge".into()),
        TaskStatus::Cancelled => ("cancelled", "cancelled".into()),
    }
}

/// cas-87a2: every identified problem in the window with its found→fixed
/// status. An issue whose local task has its own row is counted once.
fn friction_rows(cas_root: &Path, repo: &Path, events: &[&QualityEvent], tasks: Vec<cas_types::Task>) -> Vec<FrictionRow> {
    use cas_store::FrictionSource;
    let tasks: BTreeMap<_, _> = tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let default_repo = crate::github_issue_attach::default_repo_for(cas_root);
    let task_rows: Vec<&str> = events
        .iter()
        .filter_map(|event| match &event.payload {
            QualityPayload::Friction { source: FrictionSource::Task, reference, .. }
                if event.project_id.is_empty() => Some(reference.as_str()),
            _ => None,
        })
        .collect();
    let mut rows = Vec::new();
    for event in events {
        let QualityPayload::Friction { source, reference, severity, project } = &event.payload
        else {
            continue;
        };
        let (state, status) = if !event.project_id.is_empty() {
            ("filed", format!("reported by {}", event.project_id))
        } else if *source == FrictionSource::Estimate {
            ("missed", "actual exceeded the bad-day estimate".into())
        } else if *source == FrictionSource::Task {
            tasks.get(reference.as_str()).map_or(("filed", "task not found here".into()), |task| {
                task_state(repo, task)
            })
        } else {
            let fixing = tasks.values().find(|task| {
                crate::issue_reconcile::task_issue_refs(task, default_repo.as_deref())
                    .iter()
                    .any(|issue| {
                        format!("{}/{}/issues/{}", issue.owner, issue.repo, issue.number)
                            .eq_ignore_ascii_case(reference)
                    })
            });
            if fixing.is_some_and(|task| task_rows.contains(&task.id.as_str())) {
                continue;
            }
            fixing.map_or(("filed", "filed; no task here yet".into()), |task| {
                let (state, status) = task_state(repo, task);
                (state, format!("{status} ({})", task.id))
            })
        };
        rows.push(FrictionRow {
            reference: reference.clone(),
            severity: severity.clone(),
            title: event.title.clone(),
            project: project.clone(),
            link: event.link.clone(),
            state,
            status,
        });
    }
    rows
}

fn project_name(event: &QualityEvent) -> String {
    if event.project_id.is_empty() {
        "this project".to_string()
    } else {
        event.project_id.clone()
    }
}

fn aggregate(
    release: String,
    published: bool,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    events: &[impl Borrow<QualityEvent>],
) -> LedgerReport {
    let events = events.iter().map(Borrow::borrow);
    let mut report = LedgerReport {
        release,
        published,
        from,
        to,
        events: events.len(),
        projects: Vec::new(),
        turns: TurnTotals::default(),
        turns_by_notice_kind: BTreeMap::new(),
        inbox_notices_by_kind: BTreeMap::new(),
        wake_classification_missing_inputs: BTreeMap::new(),
        turns_by_channel: BTreeMap::new(),
        spend_by_task: BTreeMap::new(),
        spend_by_split: BTreeMap::new(),
        spend_coverage: SpendCoverage::default(),
        health: Vec::new(),
        turns_by_actor: BTreeMap::new(),
        deliveries: unknown("no merge record read"),
        merged: Vec::new(),
        changes: unknown("no repository read"),
        reviews: review_rows(events.clone()),
        slips: slips::Slips::default(),
        scorers: Vec::new(),
        sensors: sensors::Sensors::default(),
        intervention_rows: Vec::new(),
        interventions_total: 0,
        interventions: BTreeMap::new(),
        commit_to_main_minutes: None,
        main_to_published_minutes: None,
        ejections: 0,
        speed: SpeedRow {
            commit_to_main: unknown("no repository read"),
            main_to_published_minutes: unknown("no repository read"),
        },
        complexity: ComplexityRow {
            lines: unknown("no repository read"),
            config_keys: unknown("no repository read"),
            checks: unknown("no repository read"),
        },
        escapes: Vec::new(),
        checks: BTreeMap::new(),
        check_cohorts: Vec::new(),
        check_runs: Vec::new(),
        features: BTreeMap::new(),
        excluded_unscoped_measurements: 0,
        friction: Vec::new(),
    };
    let superseded: std::collections::BTreeSet<_> = events.clone().filter_map(|e| match &e.payload {
        QualityPayload::CheckRun { review: Some(r), .. } => r.supersedes.as_deref().map(|id| (e.project_id.as_str(), id)),
        QualityPayload::Turn { supersedes, .. } => supersedes.as_deref().map(|id| (e.project_id.as_str(), id)),
        _ => None,
    }).collect();
    let mut cohorts = BTreeMap::<(String, CheckCohort, String, String), CheckRow>::new();
    let mut failed_queue_runs = std::collections::BTreeSet::new();
    for event in events.clone() {
        if superseded.contains(&(event.project_id.as_str(), event.id.as_str())) { continue }
        let project = project_name(event);
        if !report.projects.contains(&project) {
            report.projects.push(project.clone());
        }
        match &event.payload {
            QualityPayload::Turn { woken_by, notice_kind, no_op, input_tokens, output_tokens, minutes, spend, .. } => {
                let identity = |value: Option<&String>| value.map_or("unknown", String::as_str).to_owned();
                let mut split = format!("{}/{}/{}",
                    identity(spend.as_ref().and_then(|s| s.harness.as_ref())),
                    identity(spend.as_ref().and_then(|s| s.model.as_ref())),
                    identity(spend.as_ref().and_then(|s| s.effort.as_ref())));
                if let Some(lane) = spend.as_ref().and_then(|s| s.lane.as_ref()) {
                    split.push_str(&format!(" lane={lane}"));
                }
                let cached = spend.as_ref().and_then(|s| s.cached_input_tokens);
                let task = event.task_id.as_ref().map_or_else(|| NO_TASK.to_owned(), |task|
                    if event.project_id.is_empty() { task.clone() } else { format!("{project}/{task}") });
                report.spend_coverage.turns += 1;
                report.spend_coverage.with_model += u64::from(spend.as_ref().is_some_and(|s| s.model.is_some()));
                report.spend_coverage.with_task += u64::from(event.task_id.is_some());
                report.spend_by_split.entry(split.clone()).or_default().add(*input_tokens, cached, *output_tokens, *minutes);
                let row = report.spend_by_task.entry(task).or_default();
                row.total.add(*input_tokens, cached, *output_tokens, *minutes);
                row.by_split.entry(split).or_default().add(*input_tokens, cached, *output_tokens, *minutes);
                report.turns_by_notice_kind.entry(notice_kind.as_ref()
                    .filter(|kind| !kind.bytes().all(|b| b.is_ascii_digit())).cloned()
                    .unwrap_or_else(|| "unknown".into())).or_default()
                    .add(*no_op, *input_tokens, *output_tokens, *minutes);
                report.turns.add(*no_op, *input_tokens, *output_tokens, *minutes);
                report.turns_by_channel.entry(woken_by.as_str()).or_default()
                    .add(*no_op, *input_tokens, *output_tokens, *minutes);
                if let Some(actor) = &event.actor {
                    report.turns_by_actor.entry(actor.clone()).or_default()
                        .entry(woken_by.as_str()).or_default()
                        .add(*no_op, *input_tokens, *output_tokens, *minutes);
                }
            }
            QualityPayload::Intervention { intervention, .. } => {
                report.intervention_rows.push(InterventionRow { kind: intervention.as_str(), title: event.title.clone(), at: event.occurred_at,
                    actor: event.actor.clone(), source: event.local_note.clone() });
                report.interventions_total += 1;
                *report.interventions.entry(intervention.as_str()).or_default() += 1;
            }
            QualityPayload::CheckRun { check_id, stage, outcome, sha, minutes, .. } => {
                let stage = serde_json::to_value(stage)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                let cohort = check_cohort(check_id, *outcome, *minutes, event.link.as_deref());
                cohorts.entry((project.clone(), cohort, stage.clone(), check_id.clone()))
                    .or_default().add(*outcome, *minutes);
                if cohort != CheckCohort::Result || !event.project_id.is_empty() { continue }
                // One failed merge-group run ejects every delivery in its group.
                if let Some(link) = &event.link {
                    let ejection = check_id == crate::quality_ledger::MERGE_QUEUE_CHECK && *outcome == CheckOutcome::Fail;
                    if ejection && !failed_queue_runs.insert(link.clone()) { continue }
                    report.check_runs.push(CheckRunRow {
                        check_id: check_id.clone(), stage: stage.clone(), outcome: *outcome,
                        run_id: link.rsplit_once("/runs/").and_then(|(_, run)| run.split('/').next()?.parse().ok()),
                        title: event.title.clone(), link: link.clone(), task: event.task_id.clone(),
                        sha: sha.clone(), minutes: *minutes, at: event.occurred_at,
                    });
                }
                report.checks.entry(stage).or_default().add(*outcome, *minutes);
            }
            QualityPayload::Escape { found_in, missed_stage } => report.escapes.push(EscapeRow {
                project,
                task: event.task_id.clone(),
                title: event.title.clone(),
                found_in: found_in.clone(),
                missed_stage: missed_stage.and_then(|stage| {
                    serde_json::to_value(stage).ok()?.as_str().map(str::to_string)
                }),
            }),
            QualityPayload::Release {
                commit_to_main_minutes,
                main_to_published_minutes,
                ejections,
                ..
            } => {
                if event.release_version.as_deref() == Some(report.release.as_str()) {
                    report.commit_to_main_minutes = *commit_to_main_minutes;
                    report.main_to_published_minutes = *main_to_published_minutes;
                    report.ejections = *ejections;
                }
            }
            // Status needs the task store; build_report resolves these rows.
            QualityPayload::Friction { .. } | QualityPayload::Estimate { .. } | QualityPayload::EstimateOutcome { .. } => {}
            QualityPayload::FeatureFeedback { feature, verdict, source, injected, opened, used } => {
                // Old backfills dated lifetime totals as new measured rows.
                // Their keys were hashed and the rows may already be synced, so
                // use the missing actor to conservatively exclude unknown scope.
                // The real SessionEnd emitter always supplies its ending agent.
                if *source == FeedbackSource::Measured && event.actor.is_none() {
                    report.excluded_unscoped_measurements += 1;
                    continue;
                }
                let row = report.features.entry(feature.clone()).or_default();
                let tally = match source {
                    FeedbackSource::Measured => &mut row.measured,
                    FeedbackSource::Supervisor => &mut row.supervisors,
                };
                *tally.entry(verdict_name(*verdict)).or_default() += 1;
                row.injected += injected.unwrap_or(0);
                row.opened += opened.unwrap_or(0);
                row.used += used.unwrap_or(0);
            }
        }
    }
    report.check_cohorts = cohorts.into_iter()
        .map(|((project, cohort, stage, check_id), row)| CheckCohortRow { project, cohort, stage, check_id, row })
        .collect();
    // Recovered facts can arrive after an immutable release snapshot. Keep
    // snapshot counts as a floor when older relay history has been pruned.
    let observed_ejections = events.filter(|event| event.project_id.is_empty()
        && matches!(&event.payload, QualityPayload::CheckRun { check_id, stage: cas_store::CheckStage::Queue,
            outcome: CheckOutcome::Fail, .. } if check_id == crate::quality_ledger::MERGE_QUEUE_CHECK)).count() as u32;
    report.ejections = report.ejections.max(observed_ejections);
    report
}

/// One delivery that merged in the window (cas-3dd7).
#[derive(Debug, Serialize)]
struct MergedRow {
    task: String,
    title: Option<String>,
    merged_at: DateTime<Utc>,
}

/// Distinct tasks whose delivery merged in `(from, to]`, first merge each. The
/// record must already exist before the window opens, or the count would read
/// a partly recorded window as a small number.
fn merged_in_window(
    merges: cas_store::Result<Vec<ObservedDeliveryMerge>>,
    tasks: &dyn TaskStore,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
) -> (Measure<usize>, Vec<MergedRow>) {
    let merges = match merges {
        Ok(merges) => merges,
        Err(error) => return (unknown(format!("merge record unreadable: {error}")), Vec::new()),
    };
    let Some(from) = from else { return (unknown("the window has no start"), Vec::new()) };
    if !merges.first().is_some_and(|first| first.created_at <= from) {
        return (unknown("the merge record starts inside this window"), Vec::new());
    }
    let mut rows: Vec<MergedRow> = Vec::new();
    for merge in merges.into_iter().filter(|merge| merge.created_at > from && to.is_none_or(|to| merge.created_at <= to)) {
        if rows.iter().any(|row| row.task == merge.task_id) {
            continue;
        }
        let title = tasks.get(&merge.task_id).ok().map(|task| task.title);
        rows.push(MergedRow { task: merge.task_id, title, merged_at: merge.created_at });
    }
    (Measure::Known(rows.len()), rows)
}

/// Paths whose change alters how work is gated or guided, and what to call it.
const GATE_PATHS: &[(&str, &str)] = &[
    ("cas-cli/src/builtins/skills/", "skill"),
    // Every hook module, its HooksHost seam (integration.rs) and cas-cli's host.
    ("crates/cas-hooks/src/", "guard"),
    // Its path before the cas-hooks crate, for release ranges that span the move.
    ("cas-cli/src/hooks/", "guard"),
    ("cas-cli/src/ops/hooks_adapter.rs", "guard"),
    ("crates/cas-factory-runtime/src/factory/daemon/runtime/delivery/provenance.rs", "guard"),
    ("cas-cli/src/ops/factory_ops_host.rs", "guard"),
    ("crates/cas-factory-ops/build.rs", "guard"),
    ("crates/cas-factory-ops/src/gates/", "guard"),
    ("crates/cas-factory-ops/src/worktree/git/porcelain.rs", "guard"),
    // Its path before the cas-factory-ops crate, for release ranges that span the move.
    ("cas-cli/src/worktree/git/porcelain.rs", "guard"),
    // The cas-workflow host every workflow hook goes through.
    ("cas-cli/src/ops/workflow_host.rs", "guard"),
    ("crates/cas-workflow/src/host.rs", "guard"),
    ("crates/cas-workflow/src/qa_batch/release_close.rs", "close gate"),
    ("crates/cas-workflow/src/factory_worker_check.rs", "guard"),
    // The cas-delivery host every delivery hook goes through, and its handle.
    ("cas-cli/src/ops/delivery_host.rs", "guard"),
    ("crates/cas-delivery/src/host.rs", "guard"),
    // Explicit peer merge holds.
    ("crates/cas-delivery/src/peer_ask_gate.rs", "merge gate"),
    // Phase outcomes and model proof bind close and merge; design review pauses staffing.
    ("crates/cas-delivery/src/phase_outcome.rs", "close gate"),
    ("crates/cas-delivery/src/model_eval.rs", "close gate"),
    ("crates/cas-delivery/src/epic_design_review.rs", "guard"),
    ("cas-cli/src/epic_design_review.rs", "guard"),
    (".claude/rules/", "rule"),
    ("crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops.rs", "close gate"),
    ("crates/cas-mcp-server/src/tools/core/task/lifecycle/merge_close.rs", "merge gate"),
    // Verification and decision holds, and the no-delivery close hold.
    ("crates/cas-notices/src/close_recovery.rs", "close gate"),
    ("crates/cas-notices/src/holds.rs", "close gate"),
    ("cas-cli/src/mcp/tools/core/workflow_bindings.rs", "merge gate"),
    ("crates/cas-mcp-server/src/tools/core/workflow_bindings.rs", "merge gate"),
    ("cas-cli/src/mcp/host.rs", "guard"),
    ("crates/cas-mcp-server/src/host.rs", "guard"),
    ("crates/cas-mcp-server/src/tools/core/workflow/worktree_ops.rs", "merge gate"),
    // The landing facts those gates read moved out of close_ops and worktree_ops.
    ("crates/cas-landing/src/close_target.rs", "close gate"),
    ("crates/cas-landing/src/commit_identity.rs", "close gate"),
    ("crates/cas-landing/src/delivery_branch.rs", "close gate"),
    ("crates/cas-landing/src/delivery_git.rs", "close gate"),
    ("crates/cas-landing/src/generated_output.rs", "close gate"),
    ("crates/cas-landing/src/landed_commit.rs", "close gate"),
    ("crates/cas-landing/src/other_task.rs", "close gate"),
    ("crates/cas-landing/src/verification_cycle.rs", "close gate"),
    ("crates/cas-landing/src/branch_ci.rs", "merge gate"),
    ("crates/cas-landing/src/merge_target.rs", "merge gate"),
    // The review facts those gates and merge_close read.
    ("crates/cas-review-facts/src/assembly_proof.rs", "close gate"),
    ("crates/cas-review-facts/src/verdict.rs", "close gate"),
    ("crates/cas-review-facts/src/check_runs.rs", "merge gate"),
    ("crates/cas-review-facts/src/pushed_delivery.rs", "merge gate"),
];

/// The skills, guards, rules and gates touched between a release's tags:
/// "skill cas-worker", "guard handlers", "rule rule-176", "close gate".
fn gate_changes(repo: &Path, from: &str, to: &str) -> Measure<Vec<String>> {
    let range = format!("{from}..{to}");
    let mut args = vec!["log", "--format=", "--name-only", range.as_str(), "--"];
    // Git requires separate pathspecs for name.rs and name/. A build script
    // is a standalone target, not a parent module.
    let mut specs = Vec::new();
    for &(path, kind) in GATE_PATHS {
        specs.push((path.to_owned(), path, kind));
        if let Some(root) = path.strip_suffix(".rs") && !root.ends_with("/build") {
            specs.push((format!("{root}/"), path, kind));
        } else if let Some(root) = path.strip_suffix('/') && root.contains("/src/") && kind == "guard" {
            // Directory-backed guards keep their per-file labels across a move to name.rs.
            specs.push((format!("{root}.rs"), path, kind));
        }
    }
    args.extend(specs.iter().map(|(spec, ..)| spec.as_str()));
    let Some(paths) = git_output(repo, &args) else {
        return unknown(format!("git log {range} failed"));
    };
    let mut changes: Vec<String> = paths
        .lines()
        .filter_map(|path| {
            let (_, prefix, kind) = specs.iter().find(|(spec, ..)| path.starts_with(spec))?;
            // A split guard keeps its module name even for mod.rs and tests.rs.
            let label = if prefix.ends_with(".rs") { *prefix } else { path };
            Some(match *kind {
                "skill" => format!("skill {}", path[prefix.len()..].split('/').next()?),
                "guard" | "rule" => format!("{kind} {}", Path::new(label).file_stem()?.to_string_lossy()),
                gate => gate.to_string(),
            })
        })
        .collect();
    changes.sort();
    changes.dedup();
    Measure::Known(changes)
}

/// Commander's Quality sheet (cas-3dd7): the newest `published` releases, oldest
/// first, then work in progress, plus names for the supervisors their turns name.
/// Local SQLite and git only; the CLI's Cloud pull is not the hub's job.
pub(crate) fn quality_reports(cas_root: &Path, published: usize) -> Result<serde_json::Value> {
    let repo = cas_root.parent().unwrap_or(cas_root);
    // Published releases are the tags, plus any release event without one; a
    // tag with no event still has a window (release_window falls back to tag time).
    let mut versions: Vec<String> = git_output(repo, &["tag", "--list", "v*.*.0"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    for event in cas_store::quality_release_events(cas_root)? {
        if let Some(version) = event.release_version.filter(|version| !versions.contains(version)) {
            versions.push(version);
        }
    }
    let order = |version: &str| -> Vec<u64> {
        version.trim_start_matches('v').split('.').map(|part| part.parse().unwrap_or(0)).collect()
    };
    versions.sort_by_key(|version| std::cmp::Reverse(order(version)));
    let mut releases: Vec<Option<String>> = versions.into_iter().take(published).map(Some).collect();
    releases.reverse();
    releases.push(None);
    // Each report shells out to git; build them side by side.
    let reports: Vec<LedgerReport> = std::thread::scope(|scope| {
        let builds: Vec<_> = releases
            .iter()
            .map(|release| scope.spawn(move || build_report(cas_root, repo, release.as_deref()).map(|mut report| {
                report.health = health::assess(&report);
                report
            })))
            .collect();
        builds.into_iter().filter_map(|build| build.join().ok()?.ok()).collect()
    });
    let agents = crate::store::open_agent_store(cas_root).ok();
    let supervisors: BTreeMap<&str, String> = reports
        .iter()
        .flat_map(|report| report.turns_by_actor.keys())
        .filter_map(|id| Some((id.as_str(), agents.as_ref()?.get(id).ok()?.name)))
        .collect();
    Ok(serde_json::json!({ "releases": reports, "supervisors": supervisors }))
}

fn verdict_name(verdict: FeedbackVerdict) -> &'static str {
    verdict.as_str()
}

fn tally(values: &BTreeMap<&'static str, u32>) -> String {
    values
        .iter()
        .map(|(name, count)| format!("{name} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn when(time: DateTime<Utc>) -> String {
    time.with_timezone(&Local).format("%b %-d, %-I:%M %p").to_string()
}

fn duration(minutes: Option<f64>) -> String {
    minutes.map_or_else(|| "not measured".to_string(), |minutes| format!("{minutes:.0} min"))
}

fn render_spend(out: &mut String, report: &LedgerReport) {
    use std::fmt::Write;
    let line = |label: &str, s: &Spend| {
        let cache = match (s.cached_input_tokens, s.missing_cached_turns) {
            (None, _) => "cached unrecorded".to_owned(),
            (Some(cached), 0) => format!("{cached} cached"),
            (Some(cached), missing) => format!("{cached} cached, unrecorded for {missing} of {} turns", s.turns),
        };
        format!("{label}: {} turns, {} input ({cache}), {} output, {:.1} min",
            s.turns, s.input_tokens, s.output_tokens, s.minutes)
    };
    let _ = writeln!(out, "\nSpend by harness/model/effort");
    for (split, spend) in &report.spend_by_split {
        let _ = writeln!(out, "  {}", line(split, spend));
    }
    let _ = writeln!(out, "\nSpend by task");
    let mut tasks: Vec<_> = report.spend_by_task.iter().collect();
    tasks.sort_by_key(|(_, t)| std::cmp::Reverse(t.total.input_tokens));
    for (task, spend) in tasks {
        let _ = writeln!(out, "  {}", line(task, &spend.total));
        for (split, part) in &spend.by_split {
            let _ = writeln!(out, "    {}", line(split, part));
        }
    }
}

fn render(report: &LedgerReport) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let state = if report.published || report.release == "window" { "" } else { " (in progress)" };
    let _ = writeln!(out, "Scorecard: {}{state}", report.release);
    let window = match (report.from, report.to) {
        (Some(from), Some(to)) => format!("{} to {}", when(from), when(to)),
        (Some(from), None) => format!("since {}", when(from)),
        (None, Some(to)) => format!("through {}", when(to)),
        (None, None) => "all recorded history".to_string(),
    };
    let _ = writeln!(
        out,
        "{window}. {} events from {} project(s).",
        report.events,
        report.projects.len()
    );

    health::render(&mut out, &report.health);

    let _ = writeln!(out, "\nModel turns: {} wakes, {} no-op wakes", report.turns.wakes, report.turns.no_op_wakes);
    let _ = writeln!(out, "  measured usage: {} input tokens, {} output tokens, {:.2} minutes",
        report.turns.input_tokens, report.turns.output_tokens, report.turns.minutes);
    let _ = writeln!(out, "  missing usage: {} turn(s) without tokens, {} without minutes",
        report.turns.missing_tokens, report.turns.missing_minutes);
    for (channel, row) in &report.turns_by_channel {
        let _ = writeln!(out, "  {channel}: {} wakes, {} no-op", row.wakes, row.no_op_wakes);
        let _ = writeln!(out, "    {} input, {} output tokens; {:.2} minutes", row.input_tokens, row.output_tokens, row.minutes);
        if row.missing_tokens > 0 || row.missing_minutes > 0 {
            let _ = writeln!(out, "    missing tokens: {}; missing minutes: {}", row.missing_tokens, row.missing_minutes);
        }
    }

    for (kind, row) in &report.turns_by_notice_kind {
        let _ = writeln!(out, "  notice {kind}: {} wakes, {} no-op", row.wakes, row.no_op_wakes);
    }
    for (kind, count) in &report.inbox_notices_by_kind {
        let _ = writeln!(out, "  inbox-only {kind}: {count}");
    }
    for (input, count) in &report.wake_classification_missing_inputs {
        let _ = writeln!(out, "    unknown input {input}: {count} wakes");
    }
    render_spend(&mut out, report);
    let _ = writeln!(out, "\nDelivery review history");
    for row in &report.reviews {
        let _ = writeln!(out, "  {} {}: {} rounds", row.task, row.cycle_id.as_deref().unwrap_or("cycle unknown"), row.rounds.len());
        for (index, round) in row.rounds.iter().enumerate() {
            let _ = writeln!(out, "    {}. {:?} {} {} ({})", index + 1, round.outcome, round.provenance, round.verification_id, when(round.at));
        }
    }
    slips::render(&mut out, &report.slips);
    scorers::render(&mut out, &report.scorers);
    let _ = writeln!(out, "\nInterventions: {}", report.interventions_total);
    for (kind, count) in &report.interventions {
        let _ = writeln!(out, "  {kind:<16}{count:>4}");
    }

    for row in report.intervention_rows.iter().filter(|r| r.source.as_deref().is_some_and(|s| s.starts_with("supervisor-attested:"))) {
        let _ = writeln!(out, "  {} {} {}: {}", when(row.at), row.kind, row.title.as_deref().unwrap_or_default(), row.source.as_deref().unwrap_or_default());
    }

    let minutes = |minutes: &f64| duration(Some(*minutes));
    let _ = writeln!(out, "\nSpeed");
    let _ = writeln!(out, "  commit to main  {}", report.speed.commit_to_main.render(|spread| format!(
        "median {}, p90 {} over {} deliveries",
        minutes(&spread.median_minutes), minutes(&spread.p90_minutes), spread.deliveries)));
    let _ = writeln!(out, "  main to publish {}", report.speed.main_to_published_minutes.render(minutes));
    if report.published {
        let _ = writeln!(out, "  queue ejections {}", report.ejections);
    }

    let _ = writeln!(out, "\nComplexity added");
    let _ = writeln!(out, "  lines           {}", report.complexity.lines.render(|churn| format!(
        "+{} / -{}", churn.added, churn.removed)));
    let _ = writeln!(out, "  config keys     {}", report.complexity.config_keys.render(|keys| format!("{keys} new")));
    let _ = writeln!(out, "  new checks      {}", report.complexity.checks.render(|checks| format!(
        "{} ({} tests, {} CI jobs)", checks.total, checks.tests, checks.ci_jobs)));

    let _ = writeln!(out, "\nEscapes: {}", report.escapes.len());
    for escape in &report.escapes {
        let _ = writeln!(
            out,
            "  {} {} (found in {}, should have been caught at {}; {})",
            escape.task.as_deref().unwrap_or("unknown task"),
            escape.title.as_deref().unwrap_or("untitled"),
            escape.found_in,
            escape.missed_stage.as_deref().unwrap_or("unknown stage"),
            escape.project,
        );
    }

    let mut states: BTreeMap<&'static str, u32> = BTreeMap::new();
    for row in &report.friction {
        *states.entry(row.state).or_default() += 1;
    }
    let _ = writeln!(out, "\nFriction found: {}", report.friction.len());
    if !states.is_empty() {
        let _ = writeln!(out, "  {}", tally(&states));
    }
    for row in &report.friction {
        let severity = row.severity.as_deref().map(|s| format!(" [{s}]")).unwrap_or_default();
        let _ = writeln!(
            out,
            "  {}{severity} {}: {}",
            row.reference,
            row.title.as_deref().unwrap_or("untitled"),
            row.status,
        );
    }

    let counts = |row: &CheckRow| {
        let timing = row.minutes.map_or_else(String::new, |minutes| format!(", {minutes:.0} min over {} timed", row.timed));
        format!("{}/{}/{}/{}{timing}, {} untimed", row.pass, row.fail, row.flaky, row.error, row.untimed)
    };
    let _ = writeln!(out, "\nCheck results for this project, {window} (pass/fail/flaky/could not run)");
    if report.checks.is_empty() {
        let _ = writeln!(out, "  none recorded");
    }
    for (stage, row) in &report.checks {
        let _ = writeln!(out, "  {stage:<10}{}", counts(row));
    }
    for run in &report.check_runs {
        let _ = writeln!(out, "    {} {:?} run {} {}", run.check_id, run.outcome,
            run.run_id.map_or_else(|| run.link.clone(), |id| id.to_string()), run.title.as_deref().unwrap_or("workflow not recorded"));
    }
    let _ = writeln!(out, "\nCheck events by project and cohort (not run rates)");
    for row in &report.check_cohorts {
        let cohort = serde_json::to_value(row.cohort).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        let _ = writeln!(out, "  {} {cohort} {} {}: {}", row.project, row.stage, row.check_id, counts(&row.row));
    }

    sensors::render(&mut out, &report.sensors);

    let _ = writeln!(out, "\nFeature feedback");
    if report.excluded_unscoped_measurements > 0 {
        let _ = writeln!(out,
            "  Excluded {} unscoped measurement(s); may include lifetime totals.",
            report.excluded_unscoped_measurements,
        );
    }
    if report.features.is_empty() {
        let _ = writeln!(out, "  {}", if report.excluded_unscoped_measurements == 0 {
            "none recorded"
        } else { "none with known scope" });
    }
    for (feature, row) in &report.features {
        let mut parts = Vec::new();
        if !row.measured.is_empty() {
            parts.push(format!(
                "measured {} ({} injected, {} opened, {} used)",
                tally(&row.measured),
                row.injected,
                row.opened,
                row.used
            ));
        }
        if !row.supervisors.is_empty() {
            parts.push(format!("supervisors {}", tally(&row.supervisors)));
        }
        let _ = writeln!(out, "  {feature}: {}", parts.join("; "));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn estimate_outcomes_link_to_their_promise_without_early_friction() {
        use crate::quality_ledger::estimates::{estimate,complete};
        let mut env=crate::test_support::TestEnvGuard::temp_home();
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

    use super::*;
    use cas_store::{InterventionKind, NewQualityEvent};
    use chrono::TimeZone;

    pub(super) fn git_in(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn gate_changes_tracks_module_files_and_children_but_ignores_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git_in(repo, &["init", "-q"]);
        git_in(repo, &["commit", "-qm", "base", "--allow-empty"]);
        for (path, expected) in [
            ("crates/cas-factory-ops/src/worktree/git/porcelain.rs", Some("guard porcelain")),
            ("cas-cli/src/ops/hooks_adapter.rs", Some("guard hooks_adapter")),
            ("crates/cas-factory-runtime/src/factory/daemon/runtime/delivery/provenance.rs", Some("guard provenance")),
            ("crates/cas-hooks/src/integration.rs", Some("guard integration")),
            ("crates/cas-hooks/src/handlers/handlers_events/pre_tool.rs", Some("guard pre_tool")),
            ("crates/cas-hooks/src/handlers/handlers_events/pre_tool/workspace_contract.rs", Some("guard workspace_contract")),
            ("crates/cas-hooks/src/handlers/handlers_events/publication_gate.rs", Some("guard publication_gate")),
            ("crates/cas-hooks/src/handlers/handlers_events/worker_denied_tools.rs", Some("guard worker_denied_tools")),
            ("crates/cas-hooks/src/handlers/handlers_middle/session_stop/stop_flow.rs", Some("guard stop_flow")),
            ("cas-cli/src/hooks/handlers.rs", Some("guard handlers")),
            ("cas-cli/src/hooks.rs", Some("guard hooks")),
            ("crates/cas-hooks/src.rs", None),
            ("cas-cli/src/builtins/skills.rs", None),
            (".claude/rules.rs", None),
            ("cas-cli/src/hooks_app_tests/fixtures.rs", None),
            ("cas-cli/src/ops/workflow_host.rs", Some("guard workflow_host")),
            ("crates/cas-workflow/src/host.rs", Some("guard host")),
            ("crates/cas-workflow/src/host/mod.rs", Some("guard host")),
            ("crates/cas-workflow/src/host_tools/mod.rs", None),
            ("crates/cas-workflow/src/factory_worker_check/stability/rust.rs", Some("guard factory_worker_check")),
            ("crates/cas-delivery/src/phase_outcome/mod.rs", Some("close gate")),
            ("crates/cas-mcp-server/src/tools/core/workflow_bindings/verifier.rs", Some("merge gate")),
            ("crates/cas-factory-ops/build/other.rs", None),
            ("crates/cas-workflow/src/qa_batch/release_close.rs", Some("close gate")),
            ("crates/cas-workflow/src/factory_worker_check.rs", Some("guard factory_worker_check")),
            ("crates/cas-workflow/src/account_selection.rs", None),
            ("cas-cli/src/ops/factory_ops_host.rs", Some("guard factory_ops_host")),
            ("cas-cli/src/ops/delivery_host.rs", Some("guard delivery_host")),
            ("crates/cas-delivery/src/host.rs", Some("guard host")),
            ("crates/cas-delivery/src/peer_ask_gate.rs", Some("merge gate")),
            ("crates/cas-delivery/src/phase_outcome.rs", Some("close gate")),
            ("crates/cas-delivery/src/model_eval.rs", Some("close gate")),
            ("crates/cas-delivery/src/epic_design_review.rs", Some("guard epic_design_review")),
            ("cas-cli/src/epic_design_review.rs", Some("guard epic_design_review")),
            ("crates/cas-delivery/src/epic_eta.rs", None),
            ("crates/cas-factory-ops/build.rs", Some("guard build")),
            ("crates/cas-factory-ops/src/gates/declarations.rs", Some("guard declarations")),
            ("crates/cas-factory-ops/src/gates.rs", Some("guard gates")),
            ("crates/cas-factory-ops/src/gates_extra.rs", None),
            ("crates/cas-factory-ops/src/worktree/git/branch_ops.rs", None),
            ("cas-cli/src/worktree/git/porcelain.rs", Some("guard porcelain")),
            ("crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops.rs", Some("close gate")),
            ("crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/close_context.rs", Some("close gate")),
            ("crates/cas-mcp-server/src/tools/core/task/lifecycle/merge_close.rs", Some("merge gate")),
            ("crates/cas-mcp-server/src/tools/core/task/lifecycle/merge_close/receipt.rs", Some("merge gate")),
            ("crates/cas-notices/src/close_recovery.rs", Some("close gate")),
            ("crates/cas-notices/src/holds.rs", Some("close gate")),
            ("crates/cas-notices/src/supervisors.rs", None),
            ("cas-cli/src/mcp/tools/core/workflow_bindings.rs", Some("merge gate")),
            ("cas-cli/src/mcp/tools/core/workflow_bindings/verifier_socket.rs", Some("merge gate")),
            ("crates/cas-mcp-server/src/tools/core/workflow/worktree_ops.rs", Some("merge gate")),
            ("crates/cas-mcp-server/src/tools/core/workflow/worktree_ops/merge_attempt.rs", Some("merge gate")),
            ("crates/cas-mcp-server/src/tools/core/workflow/worktree_ops_extra/merge.rs", None),
            ("crates/cas-landing/src/commit_identity/tests.rs", Some("close gate")),
            ("crates/cas-landing/src/branch_ci.rs", Some("merge gate")),
            ("crates/cas-landing/src/project_ownership.rs", None),
            ("crates/cas-review-facts/src/pushed_delivery/tests.rs", Some("merge gate")),
            ("crates/cas-review-facts/src/epic_branch.rs", None),
        ] {
            let file = repo.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, path).unwrap();
            git_in(repo, &["add", "-A"]);
            git_in(repo, &["commit", "-qm", path]);
            assert_eq!(
                gate_changes(repo, "HEAD^", "HEAD"),
                Measure::Known(expected.into_iter().map(String::from).collect()),
                "{path}"
            );
        }
    }

    /// Runs git with fixed identity and the given author/committer dates.
    fn git_dated(repo: &Path, args: &[&str], authored: &str, committed: &str) {
        let status = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_AUTHOR_DATE", authored)
            .env("GIT_COMMITTER_DATE", committed)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    const REGISTRY: &str = "crates/cas-runtime/src/config/meta/seed/keys.rs";
    const WORKFLOW: &str = ".github/workflows/ci.yml";

    /// v1.0.0 (lightweight) then three deliveries to v1.1.0 (annotated, tagged
    /// 15 min after its release commit): a merged branch whose first commit
    /// landed 120 min later, and two direct commits that landed after 30 and
    /// 10 min. Across the range: one new config key, two new `#[test]`s and
    /// one removed, one new CI job.
    fn release_fixture(repo: &Path) -> std::path::PathBuf {
        let write = |path: &str, text: &str| {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let at = |time: &str| format!("2026-10-01T{time}:00Z");
        let commit = |message: &str, authored: &str, committed: &str| {
            git_in(repo, &["add", "-A"]);
            git_dated(repo, &["commit", "-q", "-m", message], &at(authored), &at(committed));
        };
        git_in(repo, &["init", "-q", "-b", "main"]);
        write(REGISTRY, "    key: \"a.one\", section: \"a\",\n");
        write(WORKFLOW, "name: ci\njobs:\n  test:\n    runs-on: ubuntu\n");
        write("src/lib.rs", "#[test]\nfn old() {}\n");
        commit("base", "09:00", "09:00");
        git_in(repo, &["tag", "v1.0.0"]);

        git_in(repo, &["checkout", "-q", "-b", "feature"]);
        write("src/feature.rs", "#[test]\nfn one() {}\n");
        commit("feature one", "11:00", "11:00");
        write("src/feature.rs", "#[test]\nfn one() {}\n#[test]\nfn two() {}\n");
        commit("feature two", "11:30", "11:30");
        git_in(repo, &["checkout", "-q", "main"]);
        git_dated(repo, &["merge", "-q", "--no-ff", "-m", "land feature", "feature"], &at("13:00"), &at("13:00"));
        write(REGISTRY, "    key: \"a.one\", section: \"a\",\n    key: \"a.two\", section: \"a\",\n");
        commit("config key", "13:30", "14:00");
        write(WORKFLOW, "name: ci\njobs:\n  test:\n    runs-on: ubuntu\n  lint:\n    runs-on: ubuntu\n");
        write("src/lib.rs", "fn old() {}\n");
        commit("lint job", "14:00", "14:10");
        git_dated(repo, &["tag", "-a", "v1.1.0", "-m", "v1.1.0"], &at("14:25"), &at("14:25"));
        let cas_root = repo.join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        cas_root
    }

    /// v4.0.0 (cas-6114): lane read merge admissions, a downstream project's
    /// admission and duration samples; queue counted a run once per ejected
    /// delivery plus unlinked notices.
    #[test]
    fn check_rates_count_only_this_projects_runs() {
        let run = "https://github.com/o/r/actions/runs/41855101589";
        let row = |project: &str, check: &str, stage: &str, outcome: &str, link: Option<&str>, minutes: Option<f64>| QualityEvent {
            seq: 0, id: format!("{project}{check}{outcome}{link:?}{minutes:?}"), occurred_at: Utc::now(), task_id: Some("cas-1".into()),
            release_version: None, actor: None, title: None, link: link.map(str::to_string), local_note: None, from_cloud: false,
            project_id: project.into(),
            payload: serde_json::from_value(serde_json::json!({"kind": "check_run", "check_id": check, "stage": stage,
                "outcome": outcome, "minutes": minutes})).unwrap(),
        };
        let mut events = vec![
            row("", "worktree_merge", "lane", "pass", None, None),
            row("", "worktree_merge", "lane", "fail", None, None),
            row("gabber-studio", "worktree_merge", "lane", "fail", None, None),
            row("", "task_duration:bug", "lane", "pass", None, Some(30.0)),
            row("", "train_full_gate", "lane", "fail", Some("https://github.com/o/r/actions/runs/7"), Some(12.0)),
            row("", "merge_queue", "queue", "fail", Some(run), None),
            row("", "merge_queue", "queue", "fail", None, None),
            row("", "merge_queue", "queue", "pass", None, None),
        ];
        let mut second_ejection = row("", "merge_queue", "queue", "fail", Some(run), None);
        second_ejection.id = "other-delivery".into();
        events.push(second_ejection);
        let json = serde_json::to_value(aggregate("v4.0.0".into(), true, None, None, &events)).unwrap();
        let rates = |stage: &str| (json["checks"][stage]["pass"].clone(), json["checks"][stage]["fail"].clone(), json["checks"][stage]["untimed"].clone());
        assert_eq!(rates("lane"), (0.into(), 1.into(), 0.into()));
        assert_eq!(rates("queue"), (1.into(), 1.into(), 2.into()));
        assert_eq!(json["check_runs"].as_array().map(|runs| runs.iter().map(|r| r["run_id"].clone()).collect::<Vec<_>>()),
            Some(vec![7.into(), 41855101589u64.into()]));
        let cohort = |project: &str, cohort: &str, check: &str| json["check_cohorts"].as_array().unwrap().iter()
            .find(|r| r["project"] == project && r["cohort"] == cohort && r["check_id"] == check).map(|r| (r["pass"].clone(), r["fail"].clone()));
        assert_eq!(cohort("this project", "merge_admission", "worktree_merge"), Some((1.into(), 1.into())));
        assert_eq!(cohort("gabber-studio", "merge_admission", "worktree_merge"), Some((0.into(), 1.into())));
        assert_eq!(cohort("this project", "queue_notice", "merge_queue"), Some((0.into(), 1.into())));
        assert_eq!(cohort("this project", "duration_sample", "task_duration:bug"), Some((1.into(), 0.into())));
    }

    #[test]
    fn report_keeps_review_rounds_and_wake_notice_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let mut events = Vec::new();
        for (id, outcome, provenance) in [("ver-1", "fail", "independent"), ("ver-2", "fail", "independent"), ("ver-3", "pass", "supervisor_direct")] {
            let payload = serde_json::from_value(serde_json::json!({
                "kind": "check_run", "check_id": "task_verifier", "stage": "verifier", "outcome": outcome,
                "review": {"verification_id": id, "cycle_id": "dc-delivery", "provenance": provenance}
            })).unwrap();
            let mut event = cas_store::NewQualityEvent::new(id, payload);
            event.task_id = Some("cas-b5cd".into());
            cas_store::record_quality_event(dir.path(), &event).unwrap();
        }
        let payload = serde_json::from_value(serde_json::json!({"kind": "turn", "woken_by": "daemon",
            "notice_kind": "ci_completed", "actions": [], "no_op": true,
            "input_tokens": null, "output_tokens": null, "minutes": null})).unwrap();
        let mut wake = cas_store::NewQualityEvent::new("wake", payload);
        let mut old = wake.clone();
        if let QualityPayload::Turn { notice_kind, .. } = &mut old.payload { *notice_kind = None; }
        old.task_id = Some("cas-c0ade".into());
        crate::quality_ledger::emit_checked(dir.path(), &old).unwrap();
        let original_id = cas_store::quality_events_between(dir.path(), None, None).unwrap().last().unwrap().id.clone();
        let mut legacy_detail = wake.clone();
        legacy_detail.natural_key = "turn_detail|wake".into();
        if let QualityPayload::Turn { notice_kind, supersedes, .. } = &mut legacy_detail.payload {
            *notice_kind = Some("102644".into());
            *supersedes = Some(original_id);
        }
        crate::quality_ledger::emit_checked(dir.path(), &legacy_detail).unwrap();
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &wake, &[]).unwrap(), (true, false));
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &wake, &[]).unwrap(), (false, false));
        let mut missing_stamp = wake.clone();
        if let QualityPayload::Turn { notice_kind, .. } = &mut missing_stamp.payload { *notice_kind = None; }
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &missing_stamp, &[]).unwrap(), (false, false));
        // A new completed turn remains one new wake.
        wake.natural_key = "fresh-wake".into();
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &wake, &[]).unwrap(), (true, true));
        let mut untyped = wake.clone();
        untyped.natural_key = "untyped-wake".into();
        if let QualityPayload::Turn { notice_kind, .. } = &mut untyped.payload { *notice_kind = None; }
        crate::quality_ledger::emit_checked(dir.path(), &untyped).unwrap();
        let original_id = cas_store::quality_events_between(dir.path(), None, None).unwrap().last().unwrap().id.clone();
        let mut legacy_detail = untyped.clone();
        legacy_detail.natural_key = "turn_detail|untyped-wake".into();
        if let QualityPayload::Turn { notice_kind, supersedes, .. } = &mut legacy_detail.payload {
            *notice_kind = Some("102644".into());
            *supersedes = Some(original_id);
        }
        crate::quality_ledger::emit_checked(dir.path(), &legacy_detail).unwrap();
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &untyped, &[]).unwrap(), (false, false));
        assert_eq!(crate::quality_ledger::emit_turn_checked(dir.path(), &untyped, &[]).unwrap(), (false, false));
        events.extend(cas_store::quality_events_between(dir.path(), None, None).unwrap());
        let report = aggregate("v9.99.0".into(), true, None, None, &events);
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["reviews"][0]["rounds"].as_array().map(Vec::len), Some(3));
        assert_eq!(json["reviews"][0]["cycle_id"], "dc-delivery");
        assert_eq!(json["reviews"][0]["rounds"][2]["provenance"], "supervisor_direct");
        assert_eq!(json["turns_by_notice_kind"]["ci_completed"]["no_op_wakes"], 2);
        assert_eq!(json["turns"]["wakes"], 3);
        // A replay carries no task; the notice detail keeps the one its original row recorded.
        assert_eq!(json["spend_by_task"]["cas-c0ade"]["turns"], 1);
        assert_eq!(json["turns_by_notice_kind"]["unknown"]["wakes"], 1);
        assert!(json["turns_by_notice_kind"].get("102644").is_none());
    }

    #[test]
    fn report_measures_deliveries_inside_a_release_train() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = release_fixture(dir.path());
        // The release train carries three recorded deliveries in one main merge.
        for (task, rev, source) in [("cas-feature", "v1.1.0~2", "v1.1.0~2^2"),
            ("cas-config", "v1.1.0~1", "v1.1.0~1"), ("cas-lint", "v1.1.0", "v1.1.0")] {
            let merge = git(dir.path(), &["rev-parse", &format!("{rev}^{{commit}}")]).unwrap();
            let anchor = git(dir.path(), &["rev-parse", &format!("{source}^{{commit}}")]).unwrap();
            cas_store::record_observed_delivery_merge(&root, task, "factory/worker", "epic/train", &anchor, &merge, "supervisor").unwrap();
        }
        git_in(dir.path(), &["branch", "train"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);
        git_in(dir.path(), &["reset", "--hard", "v1.0.0"]);
        git_dated(dir.path(), &["merge", "-q", "--no-ff", "-m", "land train", "train"],
            "2026-10-01T15:00:00Z", "2026-10-01T15:00:00Z");
        git_in(dir.path(), &["tag", "-f", "v1.1.0"]);
        let report = build_report(&root, dir.path(), Some("v1.1.0")).unwrap();
        assert_eq!(report.speed.commit_to_main,
            Measure::Known(LandingSpread { median_minutes: 90.0, p90_minutes: 240.0, deliveries: 3 }));
    }

    /// Commit to main is per delivery, from its first commit to its landing.
    #[test]
    fn report_shows_commit_to_main_median_and_p90_per_delivery() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let cas_root = release_fixture(dir.path());
        let report = build_report(&cas_root, dir.path(), Some("v1.1.0")).unwrap();
        assert_eq!(
            report.speed.commit_to_main,
            Measure::Known(LandingSpread { median_minutes: 30.0, p90_minutes: 120.0, deliveries: 3 })
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["speed"]["commit_to_main"]["p90_minutes"], 120.0);
        // The first release has no earlier tag to bound it.
        let first = build_report(&cas_root, dir.path(), Some("v1.0.0")).unwrap();
        assert!(matches!(first.speed.commit_to_main, Measure::Unknown { .. }));
    }

    /// Without a release record, an annotated tag dates the publication; a
    /// lightweight tag leaves it unknown rather than zero.
    #[test]
    fn report_shows_main_to_published_from_the_tag_or_why_not() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let cas_root = release_fixture(dir.path());
        let report = build_report(&cas_root, dir.path(), Some("v1.1.0")).unwrap();
        assert_eq!(report.speed.main_to_published_minutes, Measure::Known(15.0));
        let first = build_report(&cas_root, dir.path(), Some("v1.0.0")).unwrap();
        assert!(matches!(first.speed.main_to_published_minutes, Measure::Unknown { .. }));
    }

    /// Complexity added: line churn, new config registry keys, and new checks.
    #[test]
    fn report_shows_complexity_added_over_the_release() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let cas_root = release_fixture(dir.path());
        let report = build_report(&cas_root, dir.path(), Some("v1.1.0")).unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["complexity"]["lines"], serde_json::json!({"added": 7, "removed": 1}));
        assert_eq!(json["complexity"]["config_keys"], 1);
        assert_eq!(json["complexity"]["checks"], serde_json::json!({"total": 2, "tests": 1, "ci_jobs": 1}));
    }

    /// cas-87a2: filed Cassy problems become friction rows, a rerun adds none,
    /// and the report shows each with its found→fixed status. An issue whose
    /// local task has its own row counts once; feature requests are not friction.
    #[test]
    fn friction_backfill_and_report_show_found_to_fixed() {
        use cas_types::{Priority, Task, TaskStatus, TaskType};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join("cas-cli")).unwrap();
        std::fs::write(repo.join("cas-cli/Cargo.toml"), "[package]\nname = \"cas\"\n").unwrap();
        git_in(repo, &["init", "-q", "-b", "main"]);
        let commit = Command::new("git")
            .current_dir(repo)
            .args(["commit", "-q", "--allow-empty", "-m", "fix"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_AUTHOR_DATE", "2026-10-01T12:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-10-01T12:00:00Z")
            .status()
            .unwrap();
        assert!(commit.success());
        git_in(repo, &["tag", "v1.0.0"]);
        let fix = git(repo, &["rev-parse", "HEAD"]).unwrap();

        let cas_root = crate::store::init_cas_dir(repo).unwrap();
        let mut config = crate::config::Config::load(&cas_root).unwrap_or_default();
        config.set("issues.components.cassy", "owner/cassy").unwrap();
        config.save(&cas_root).unwrap();
        let store = crate::store::open_task_store(&cas_root).unwrap();
        let mut fixed = Task::new("cas-f1x".into(), "Shutdown loses work".into());
        fixed.task_type = TaskType::Bug;
        fixed.priority = Priority(0);
        fixed.status = TaskStatus::Closed;
        fixed.deliverables.merge_commit = Some(fix);
        let mut open = Task::new("cas-0pen".into(), "Status lies (owner/cassy#7)".into());
        open.task_type = TaskType::Bug;
        let feature = Task::new("cas-feat".into(), "A new idea".into());
        for task in [&fixed, &open, &feature] {
            store.add(task).unwrap();
        }

        let since = Utc::now() - Duration::days(30);
        let missing = crate::quality_ledger::backfill_friction(&cas_root, since, Path::new("/nonexistent/gh")).unwrap();
        assert_eq!((missing.tasks, missing.issues), (2, 0));
        assert!(missing.issues_skipped.is_some());

        let created = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let issues = format!(
            r#"[{{"url":"https://github.com/owner/cassy/issues/7","title":"Status lies","createdAt":"{created}","labels":[]}},
               {{"url":"https://github.com/owner/cassy/issues/8","title":"Exit strands commits","createdAt":"{created}","labels":[{{"name":"bug"}}]}},
               {{"url":"https://github.com/owner/cassy/issues/9","title":"Wish","createdAt":"{created}","labels":[{{"name":"enhancement"}}]}}]"#
        );
        let gh = repo.join("fake-gh");
        std::fs::write(repo.join("issues.json"), issues).unwrap();
        std::fs::write(&gh, format!("#!/bin/sh\ncat '{}'\n", repo.join("issues.json").display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let found = crate::quality_ledger::backfill_friction(&cas_root, since, &gh).unwrap();
        assert_eq!(found, crate::quality_ledger::FrictionBackfill { tasks: 0, issues: 2, issues_skipped: None });
        assert_eq!(crate::quality_ledger::backfill_friction(&cas_root, since, &gh).unwrap().issues, 0);

        let report = build_report(&cas_root, repo, None).unwrap();
        let text = render(&report);
        assert!(text.contains("Friction found: 3"), "{text}");
        assert!(text.contains("cas-f1x [p0] Shutdown loses work: fixed in v1.0.0"), "{text}");
        assert!(text.contains("cas-0pen [p2]"), "{text}");
        assert!(text.contains("owner/cassy/issues/8 Exit strands commits: filed; no task here yet"), "{text}");
        assert!(!text.contains("issues/7 ") && !text.contains("issues/9"), "{text}");
        assert!(text.contains("filed 1, fixed 1, open 1"), "{text}");
    }

    /// The train's receipt becomes a release event, and the report for that
    /// release shows its speed, the window's interventions and the fleet's rows.
    #[test]
    fn receipt_becomes_a_release_and_the_report_reads_the_window() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let cas_root = repo.join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        git_in(repo, &["init", "-q", "-b", "main"]);
        for (tag, date) in [("v1.0.0", "2026-10-01T12:00:00Z"), ("v1.1.0", "2026-10-02T12:00:00Z")] {
            if tag == "v1.1.0" {
                // A skill and a rule changed inside the release are its change markers.
                for path in ["cas-cli/src/builtins/skills/cas-worker/SKILL.md", ".claude/rules/rule-176.md"] {
                    let file = repo.join(path);
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(&file, "changed\n").unwrap();
                    git_in(repo, &["add", path]);
                }
            }
            let commit = Command::new("git")
                .current_dir(repo)
                .args(["commit", "-q", "--allow-empty", "-m", tag])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.test")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.test")
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .status()
                .unwrap();
            assert!(commit.success());
            git_in(repo, &["tag", tag]);
        }

        let at = |day, hour| Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap();
        let intervention = |key: &str, occurred_at| {
            let mut event = NewQualityEvent::new(
                key,
                QualityPayload::Intervention {
                    intervention: InterventionKind::Rebind,
                    minutes: None,
                },
            );
            event.occurred_at = occurred_at;
            crate::quality_ledger::emit(&cas_root, &event);
        };
        intervention("before the window", at(1, 6));
        intervention("in the window", at(2, 6));
        intervention("after the window", at(3, 6));
        for (key, occurred_at, channel, no_op, usage) in [
            ("old turn", at(1, 6), cas_store::WakeChannel::Director, false, Some(900)),
            ("acted turn", at(2, 6), cas_store::WakeChannel::Director, false, Some(30)),
            ("no-op turn", at(2, 7), cas_store::WakeChannel::Worker, true, None),
            ("future turn", at(3, 6), cas_store::WakeChannel::Director, false, Some(900)),
        ] {
            let mut event = NewQualityEvent::new(key, QualityPayload::Turn { supersedes: None, notice_kind: None,
                woken_by: channel, actions: if no_op { vec![] } else { vec![cas_store::TurnAction::TaskMutation] },
                no_op, failure: None, input_tokens: usage, output_tokens: usage.map(|_| 5), minutes: usage.map(|_| 0.5), spend: None,
            });
            event.occurred_at = occurred_at;
            event.actor = Some("sup-a".into());
            crate::quality_ledger::emit(&cas_root, &event);
        }
        // The merge record: one task merged twice and another once inside v1.1.0,
        // one before it (so the record covers the window) and one after it.
        cas_store::record_observed_delivery_merge(&cas_root, "cas-late", "factory/w-late", "main", "s0", "m0", "sup").unwrap();
        let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
        for (task, merge, merged_at) in [("cas-old", "m1", at(1, 6)), ("cas-a", "m2", at(2, 8)), ("cas-a", "m3", at(2, 9)), ("cas-b", "m4", at(2, 10))] {
            db.execute("INSERT INTO observed_delivery_merges VALUES (?1, 'factory/w', 'main', ?2, ?2, 'sup', ?3)",
                rusqlite::params![task, merge, merged_at.to_rfc3339()]).unwrap();
        }
        // Found two days after the release, it still counts against that release.
        let mut escape = NewQualityEvent::new(
            "late escape",
            QualityPayload::Escape { found_in: "v1.1.0".into(), missed_stage: None },
        );
        escape.occurred_at = at(4, 6);
        crate::quality_ledger::emit(&cas_root, &escape);
        let other_project = cas_store::QualityEventWire {
            id: "qe-other".into(),
            kind: "feature_feedback".into(),
            occurred_at: at(2, 7),
            task_id: None,
            release_version: None,
            actor: Some("ending-supervisor".into()),
            title: None,
            link: None,
            payload: QualityPayload::FeatureFeedback {
                feature: "ambient_recall".into(),
                verdict: FeedbackVerdict::Noise,
                source: FeedbackSource::Measured,
                injected: Some(283),
                opened: Some(1),
                used: Some(0),
            },
            project_id: Some("acme/other".into()),
        };
        // Older backfills emitted lifetime totals dated at the time of backfill.
        // They remain immutable after sync, and a second day could repeat them.
        let mut legacy = other_project.clone();
        legacy.id = "qe-lifetime-day-one".into();
        legacy.actor = None;
        legacy.payload = QualityPayload::FeatureFeedback {
            feature: "ambient_recall".into(),
            verdict: FeedbackVerdict::Noise,
            source: FeedbackSource::Measured,
            injected: Some(39_852),
            opened: Some(1_095),
            used: Some(5),
        };
        legacy.occurred_at = at(1, 13);
        let mut repeated = legacy.clone();
        repeated.id = "qe-lifetime-day-two".into();
        repeated.occurred_at = at(2, 8);
        let mut supervisor = repeated.clone();
        supervisor.id = "qe-supervisor".into();
        supervisor.payload = QualityPayload::FeatureFeedback {
            feature: "handoff".into(), verdict: FeedbackVerdict::Helped,
            source: FeedbackSource::Supervisor, injected: None, opened: None, used: None,
        };
        cas_store::import_quality_events(&cas_root, &[other_project, legacy, repeated, supervisor], "acme/this").unwrap();

        let receipt = repo.join("release-latency.receipt");
        std::fs::write(
            &receipt,
            "TAG=v1.1.0\nMAIN_LANDED_AT=2026-10-02T12:00:00Z\n\
             PUBLISHED_AT=2026-10-02T12:09:00Z\nINTERVENTIONS=2\n",
        )
        .unwrap();
        assert_eq!(record_release(&cas_root, repo, &receipt).unwrap(), "v1.1.0");
        record_release(&cas_root, repo, &receipt).unwrap();

        // cas-c28c: an already-consumed ejection relay predates the ledger.
        // Backfill must recover its original time, then the report must count
        // it even though the immutable release snapshot recorded zero.
        git_in(repo, &["remote", "add", "origin", "https://github.com/example/project.git"]);
        // cas-df19: v3.94-3.98 already emitted this fact under its queue-exit
        // alias. The append-only ledger retains that row across the upgrade.
        let mut old_ejection = NewQualityEvent::new(
            "merge_queue|cas-legacy|1447|queue-exit:2026-10-02T05:00:00Z:merge-group-run:41246801444",
            QualityPayload::CheckRun { review: None, check_id: crate::quality_ledger::MERGE_QUEUE_CHECK.into(),
                stage: cas_store::CheckStage::Queue, outcome: CheckOutcome::Fail,
                sha: None, minutes: None },
        );
        old_ejection.task_id = Some("cas-legacy".into());
        old_ejection.occurred_at = at(2, 5);
        // The old emitter stored no run link; identity must use its hashed key.
        assert!(crate::quality_ledger::emit(&cas_root, &old_ejection));
        let queue = crate::store::open_supervisor_queue_store(&cas_root).unwrap();
        for (task, pr) in [("cas-release", 1446), ("cas-legacy", 1447)] {
        for occurrence in ["queue-exit:2026-10-02T05:00:00Z:merge-group-run:41246801444", "merge-group-run:41246801444"] {
        let relay = queue.notify("old-supervisor", "merge_queue_ejected", &serde_json::json!({
            "task_id":task, "pr_number":pr, "failed_run_id":41246801444_u64,
            "occurrence":occurrence, "failing_job":"Rust tests shard 1"
        }).to_string(), cas_store::NotificationPriority::High).unwrap();
        queue.mark_prompt_delivered(relay).unwrap();
        queue.ack(relay).unwrap();
        rusqlite::Connection::open(cas_root.join("cas.db")).unwrap().execute(
            "UPDATE supervisor_queue SET created_at=?1 WHERE id=?2",
            rusqlite::params![at(2, 5).to_rfc3339(), relay]).unwrap();
        }
        }
        crate::quality_ledger::backfill(&cas_root, at(1, 12)).unwrap();
        assert_eq!(build_report(&cas_root, repo, Some("v1.1.0")).unwrap().ejections, 2,
            "historical queue ejection must survive a zero release snapshot");
        assert_eq!(crate::quality_ledger::backfill(&cas_root, at(1, 12)).unwrap(), 0,
            "replaying consumed relay history must not add another ejection");
        let recovered = cas_store::quality_events_for_task(&cas_root, "cas-release").unwrap();
        assert_eq!(recovered.len(), 1, "one ejection across both historical relay aliases");
        assert_eq!(recovered[0].occurred_at, at(2, 5));
        assert_eq!(recovered[0].title.as_deref(), Some("Rust tests shard 1"));
        assert_eq!(recovered[0].link.as_deref(), Some("https://github.com/example/project/actions/runs/41246801444"));
        let legacy = cas_store::quality_events_for_task(&cas_root, "cas-legacy").unwrap();
        assert_eq!(legacy.len(), 1, "backfill must preserve the old emitter's fact without adding another");
        assert!(legacy[0].link.is_none(), "append-only history must not be rewritten");

        for (id, occurred_at, outcome) in [("ver-first", at(2, 8), "fail"), ("ver-late", at(4, 7), "pass")] {
            let payload = serde_json::from_value(serde_json::json!({
                "kind": "check_run", "check_id": "task_verifier", "stage": "verifier",
                "outcome": outcome,
                "review": {"verification_id": id, "cycle_id": "dc-delivery", "provenance": "independent"}
            })).unwrap();
            let mut event = NewQualityEvent::new(id, payload);
            event.occurred_at = occurred_at;
            event.task_id = Some("cas-a".into());
            assert!(crate::quality_ledger::emit_checked(&cas_root, &event).unwrap());
        }
        let report = build_report(&cas_root, repo, Some("v1.1.0")).unwrap();
        assert_eq!(report.interventions.get("rebind"), Some(&1), "{report:?}");
        assert_eq!(report.main_to_published_minutes, Some(9.0));
        assert_eq!(report.commit_to_main_minutes, Some(0.0));
        assert_eq!(report.projects.len(), 2, "{report:?}");
        assert_eq!(report.escapes.len(), 1, "{report:?}");
        let feature = &report.features["ambient_recall"];
        assert_eq!((feature.injected, feature.opened, feature.used), (283, 1, 0));
        assert_eq!(feature.measured.get("noise"), Some(&1));
        assert_eq!(report.features["handoff"].supervisors.get("helped"), Some(&1));
        let json = serde_json::to_value(&report).unwrap();
        let reviews = report.reviews.iter().find(|review| review.task == "cas-a").unwrap();
        assert_eq!(reviews.rounds.iter().map(|round| round.verification_id.as_str()).collect::<Vec<_>>(),
            ["ver-first", "ver-late"], "keep review rounds outside the release window");
        assert_eq!(json["excluded_unscoped_measurements"], 2);
        assert_eq!(json["turns"]["wakes"], 2);
        assert_eq!(json["turns"]["no_op_wakes"], 1);
        assert_eq!(json["turns"]["input_tokens"], 30);
        assert_eq!(json["turns"]["output_tokens"], 5);
        assert_eq!(json["turns"]["minutes"], 0.5);
        assert_eq!(json["turns"]["missing_tokens"], 1);
        assert_eq!(json["turns_by_channel"]["director"]["wakes"], 1);
        assert_eq!(json["turns_by_actor"]["sup-a"]["worker"]["no_op_wakes"], 1);
        assert_eq!(json["turns_by_actor"]["sup-a"]["director"]["input_tokens"], 30);
        assert_eq!(json["deliveries"], 2, "distinct tasks merged in the window");
        assert_eq!(json["merged"][0]["task"], "cas-a");
        assert_eq!(json["changes"], serde_json::json!(["rule rule-176", "skill cas-worker"]));
        let quality = quality_reports(&cas_root, 5).unwrap();
        let shown: Vec<_> = quality["releases"].as_array().unwrap().iter().map(|r| r["release"].clone()).collect();
        // v1.0.0 is tagged but has no release event: it still appears, in order.
        assert_eq!(shown, ["v1.0.0", "v1.1.0", "unreleased"], "oldest release first, work in progress last");
        let text = render(&report);
        for expected in [
            "Interventions: 1",
            "Model turns: 2 wakes, 1 no-op wakes",
            "measured usage: 30 input tokens, 5 output tokens, 0.50 minutes",
            "missing usage: 1 turn(s) without tokens, 1 without minutes",
            "main to publish 9 min",
            "ambient_recall: measured noise 1 (283 injected, 1 opened, 0 used)",
            "Excluded 2 unscoped measurement(s); may include lifetime totals.",
        ] {
            assert!(text.contains(expected), "missing {expected}:\n{text}");
        }

        let unreleased = build_report(&cas_root, repo, None).unwrap();
        assert!(!unreleased.published);
        assert_eq!(unreleased.interventions.get("rebind"), Some(&1), "{unreleased:?}");
        let mut empty = unreleased;
        empty.features.clear();
        for excluded in [0, 2] {
            empty.excluded_unscoped_measurements = excluded;
            let text = render(&empty);
            assert!(text.contains(if excluded == 0 {
                "Feature feedback\n  none recorded"
            } else { "none with known scope" }), "{text}");
        }

        // A fresh immutable release snapshot must also count the legacy run
        // once, independently of the report's observed-ejection floor above.
        git_in(repo, &["tag", "v1.1.1", "v1.1.0"]);
        std::fs::write(&receipt, "TAG=v1.1.1\nPUBLISHED_AT=2026-10-02T12:10:00Z\n").unwrap();
        record_release(&cas_root, repo, &receipt).unwrap();
        let release = cas_store::quality_release_events(&cas_root).unwrap().into_iter()
            .find(|event| event.release_version.as_deref() == Some("v1.1.1")).unwrap();
        assert!(matches!(release.payload, QualityPayload::Release { ejections: 2, .. }),
            "release snapshot double-counted the old emitter and recovered alias: {release:?}");
    }
    fn turn(project: &str, task: Option<&str>, spend: Option<cas_store::TurnSpend>, input: u64, notice: Option<&str>) -> QualityEvent {
        QualityEvent {
            seq: 0,
            id: format!("turn-{project}-{task:?}-{input}"),
            occurred_at: Utc::now(),
            task_id: task.map(str::to_owned),
            release_version: None,
            actor: Some("agent-1".into()),
            title: None,
            link: None,
            payload: QualityPayload::Turn {
                woken_by: cas_store::WakeChannel::Worker, notice_kind: notice.map(str::to_owned), supersedes: None,
                actions: vec![], no_op: true, failure: None, input_tokens: Some(input), output_tokens: Some(10), minutes: Some(1.0), spend,
            },
            local_note: None,
            from_cloud: false,
            project_id: project.into(),
        }
    }

    fn spend(harness: &str, model: &str, effort: &str, cached: u64) -> Option<cas_store::TurnSpend> {
        Some(cas_store::TurnSpend {
            harness: Some(harness.into()), model: Some(model.into()), effort: Some(effort.into()), cached_input_tokens: Some(cached),
            ..Default::default()
        })
    }

    #[test]
    fn spend_is_split_per_task_and_reconciles_with_the_actor_totals() {
        let heavy = spend("codex", "gpt-6.1-sol", "xhigh", 5).map(|s| cas_store::TurnSpend { lane: Some("heavy".into()), ..s });
        let events = [
            turn("", Some("cas-a"), spend("claude", "claude-opus-5-5", "high", 60), 100, Some("merge_ready")),
            turn("", Some("cas-a"), heavy, 50, Some("merge_ready")),
            turn("", None, None, 20, Some("merge_ready")),
            turn("other", Some("cas-a"), spend("claude", "claude-opus-5-5", "high", 0), 7, Some("merge_ready")),
        ];
        let report = aggregate("v9.99.0".into(), true, None, None, &events);
        let a = &report.spend_by_task["cas-a"];
        assert_eq!((a.total.input_tokens, a.total.cached_input_tokens, a.total.output_tokens), (150, Some(65), 20));
        assert_eq!(a.by_split.keys().map(String::as_str).collect::<Vec<_>>(),
            ["claude/claude-opus-5-5/high", "codex/gpt-6.1-sol/xhigh lane=heavy"]);
        assert_eq!(report.spend_by_task["other/cas-a"].total.input_tokens, 7, "another project's task id is its own row");
        assert!(report.spend_by_task[NO_TASK].by_split.contains_key("unknown/unknown/unknown"));
        assert_eq!(report.spend_by_task.values().map(|t| t.total.input_tokens).sum::<u64>(), report.turns.input_tokens);
        assert_eq!((report.spend_coverage.turns, report.spend_coverage.with_model, report.spend_coverage.with_task), (4, 3, 3));
        let health = health::assess(&report);
        let state = |name: &str| health.iter().find(|h| h.sensor == name).map(|h| h.state).unwrap();
        assert_eq!(state("turn_spend"), health::Health::Ok);
        assert_eq!(state("feature_feedback"), health::Health::Empty);
        assert_eq!(state("park_to_train_merge"), health::Health::Broken, "an unread sensor is not a zero");
    }

    #[test]
    fn scorecard_distinguishes_unrecorded_cache_from_measured_zero() {
        let sample = |cached_input_tokens| turn("", Some("cas-a"), Some(cas_store::TurnSpend {
            harness: Some("codex".into()), model: Some("gpt-6.1-sol".into()), cached_input_tokens,
            ..Default::default()
        }), 100, None);
        let report = |events: &[QualityEvent]| aggregate("window".into(), false, None, None, events);
        let unrecorded = report(&[sample(None), sample(None)]);
        let mixed = report(&[sample(None), sample(Some(0))]);
        let measured_zero = report(&[sample(Some(0)), sample(Some(0))]);
        let view = |report: &LedgerReport| {
            let mut text = String::new();
            render_spend(&mut text, report);
            let json = serde_json::to_value(&report.spend_by_task["cas-a"].total).unwrap();
            (text, json["cached_input_tokens"].clone(), json["missing_cached_turns"].clone())
        };
        let (unrecorded_text, cached, missing) = view(&unrecorded);
        assert!(cached.is_null());
        assert_eq!(missing, 2);
        let (mixed_text, cached, missing) = view(&mixed);
        assert_eq!(cached, 0);
        assert_eq!(missing, 1);
        let (zero_text, cached, missing) = view(&measured_zero);
        assert_eq!(cached, 0);
        assert_eq!(missing, 0);
        assert_ne!(unrecorded_text, zero_text);
        assert_ne!(mixed_text, zero_text);
        assert_ne!(unrecorded_text, mixed_text);
    }

    #[test]
    fn scorecard_turn_spend_is_broken_below_half_model_attribution() {
        use health::Health::{Broken, Empty, Ok};
        for (with_model, turns, expected) in [(0, 0, Empty), (0, 100, Broken), (49, 100, Broken), (50, 100, Ok)] {
            let events: Vec<_> = (0..turns).map(|i| {
                let spend = if i < with_model { spend("codex", "gpt-6.1-sol", "high", 0) } else { None };
                turn("", None, spend, i, None)
            }).collect();
            let report = aggregate("window".into(), false, None, None, &events);
            let state = health::assess(&report).into_iter().find(|row| row.sensor == "turn_spend").unwrap().state;
            assert_eq!(state, expected, "model attribution {with_model}/{turns}");
        }
    }

    #[test]
    fn sensors_that_cannot_be_trusted_are_broken_not_ok() {
        let run = |check: &str, minutes| QualityEvent { payload: QualityPayload::CheckRun { review: None, check_id: check.into(),
            stage: cas_store::CheckStage::Lane, outcome: CheckOutcome::Pass, sha: None, minutes: Some(minutes) },
            ..turn("domdms", None, None, 0, None) };
        let states = |report: &LedgerReport| health::assess(report).into_iter().map(|h| (h.sensor, h.state)).collect::<BTreeMap<_, _>>();
        // A task's duration is wall-clock from first claim to close: a bug that sat 11 days is real.
        for check in ["task_duration:bug", "task_duration:epic"] {
            let long = aggregate("v9.99.0".into(), true, None, None, &[run(check, 16143.0), run("task_duration:task", 500.0)]);
            assert_eq!(states(&long)["durations"], health::Health::Ok, "{check} may run for weeks");
        }
        let sixty_years = 60.0 * 365.0 * 24.0 * 60.0;
        let mut report = aggregate("v9.99.0".into(), true, None, None, &[run("task_duration:bug", sixty_years)]);
        assert_eq!(states(&report)["durations"], health::Health::Broken, "no task is older than the product");
        let ci = aggregate("v9.99.0".into(), true, None, None, &[run("lane_ci", 15.0 * 24.0 * 60.0)]);
        assert_eq!(states(&ci)["durations"], health::Health::Broken, "no CI job runs for two weeks");

        // A wake whose actor the replay cannot rebuild is history; one it can rebuild is a fault.
        for (why, state) in [(health::UNRECOVERABLE_WAKE, health::Health::Ok), ("notice_kind_not_recovered_from_retained_inputs", health::Health::Broken)] {
            report.wake_classification_missing_inputs = BTreeMap::from([(why.to_owned(), 2)]);
            assert_eq!(states(&report)["wake_classification"], state, "{why}");
        }

        // The incident: 28 first parks, none counted as merged, and the row read OK.
        let parks = |merged| {
            let mut parks = sensors::ParkLatency::default();
            parks.first_parks = 28;
            parks.merged = merged;
            Measure::Known(parks)
        };
        report.sensors.park_to_train_merge = parks(0);
        assert_eq!(states(&report)["park_to_train_merge"], health::Health::Broken);
        report.sensors.park_to_train_merge = parks(27);
        assert_eq!(states(&report)["park_to_train_merge"], health::Health::Ok);
    }

    #[test]
    fn an_actor_from_another_project_is_never_blamed_on_this_projects_agent_store() {
        let wake = |project: &str| turn(project, None, None, 1, None);
        assert_eq!(wake_gap_reason(&wake("travel-trak"), false, false), "emitting_project_records_no_notice_kind");
        assert_eq!(wake_gap_reason(&wake("travel-trak"), false, true), "foreign_wake_notice_missing");
        assert_eq!(wake_gap_reason(&wake(""), false, true), health::UNRECOVERABLE_WAKE);
        assert_eq!(wake_gap_reason(&wake(""), true, true), "notice_kind_not_recovered_from_retained_inputs");
    }
    #[test]
    fn scorecard_and_the_old_ledger_report_name_read_the_same_release() {
        use clap::Parser;
        let release = |args: &[&str]| match super::super::Cli::try_parse_from(args).unwrap().command {
            Some(super::super::Commands::Scorecard(a)) => a.release,
            Some(super::super::Commands::Ledger(LedgerArgs { command: LedgerCommand::Report(a) })) => a.release,
            _ => panic!("not a report command: {args:?}"),
        };
        assert_eq!(release(&["cas", "scorecard", "--release", "v9.99.0"]).as_deref(), Some("v9.99.0"));
        assert_eq!(release(&["cas", "ledger", "report", "--release", "v9.99.0"]).as_deref(), Some("v9.99.0"));
    }

    #[test]
    fn scorecard_reports_inbox_only_kinds_separately_cas_5bde() {
        use cas_store::{
            AgentStore, NotificationPriority, PromptQueueStore, QueueOrigin, SupervisorQueueStore,
            TaskStore,
        };
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut supervisor = cas_types::Agent::new_with_role(
            "sup-id".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("scorecard-sess".into());
        agents.register(&supervisor).unwrap();

        let tasks = crate::store::open_task_store_local(&root).unwrap();
        let mut merged = cas_types::Task::new("cas-merged".into(), "Merged".into());
        merged.status = cas_types::TaskStatus::Closed;
        merged.deliverables.green_merge_commit = Some("b".repeat(40));
        tasks.add(&merged).unwrap();

        let notices = crate::store::open_supervisor_queue_store(&root).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let at = Utc::now().to_rfc3339();
        let enqueue = |key: &str, source: &str, body: &str| {
            queue
                .enqueue_idempotent(
                    source, "supervisor", body, Some("scorecard-sess"), None, None, key,
                    Some(&QueueOrigin::Daemon),
                )
                .unwrap();
        };

        let skew_n = notices
            .notify("sup-id", "supervisor_notice", r#"{"kind":"factory_binary_skew"}"#, NotificationPriority::High)
            .unwrap();
        enqueue(
            "sc-skew",
            &format!("supervisor-notice:{skew_n}"),
            &format!("<cas-supervisor-notice kind=\"factory_binary_skew\" notification_id=\"{skew_n}\">\nold mcp\n</cas-supervisor-notice>"),
        );

        let held_n = notices
            .notify(
                "sup-id",
                "supervisor_notice",
                &serde_json::json!({"kind":"merge_outcome","context":{"task_id":"cas-held","task_status":"awaiting_merge","no_action":true}}).to_string(),
                NotificationPriority::Normal,
            )
            .unwrap();
        enqueue(
            "sc-held",
            &format!("supervisor-notice:{held_n}"),
            &format!("<cas-supervisor-notice kind=\"merge_outcome\" notification_id=\"{held_n}\">\nheld\n</cas-supervisor-notice>"),
        );

        let landed_n = notices
            .notify(
                "sup-id",
                "supervisor_notice",
                &serde_json::json!({"kind":"merge_outcome","context":{"task_id":"cas-merged","task_status":"closed","landed":true}}).to_string(),
                NotificationPriority::High,
            )
            .unwrap();
        enqueue(
            "sc-landed",
            &format!("supervisor-notice:{landed_n}"),
            &format!("<cas-supervisor-notice kind=\"merge_outcome\" notification_id=\"{landed_n}\">\nlanded\n</cas-supervisor-notice>"),
        );

        enqueue(
            "sc-closed",
            "lifecycle:1",
            &format!("<task-lifecycle transition=\"task_closed\" task_id=\"cas-merged\" old=\"awaiting_merge\" new=\"closed\" actor=\"w\" occurrence=\"{at}\">closed</task-lifecycle>"),
        );
        enqueue(
            "sc-started",
            "lifecycle:2",
            &format!("<task-lifecycle transition=\"task_started\" task_id=\"cas-start\" old=\"open\" new=\"in_progress\" actor=\"w\" occurrence=\"{at}\">started</task-lifecycle>"),
        );
        enqueue(
            "sc-stall-1",
            "lifecycle-wake:worker-attention:1",
            "<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"1\">\nidle\n</worker-attention>\n\n<cas-blocker worker=\"ready work\">BLOCKED</cas-blocker>",
        );
        enqueue(
            "sc-stall-2",
            "lifecycle-wake:worker-attention:2",
            "<worker-attention kind=\"progress_stalled\" worker=\"supervisor\" notification_id=\"2\">\nquiet\n</worker-attention>\n\n<cas-blocker worker=\"no factory progress\">BLOCKED</cas-blocker>",
        );

        let report = build_report(&root, dir.path(), None).unwrap();
        let json = serde_json::to_value(&report).unwrap();
        let expected = serde_json::json!({
            "factory_binary_skew": 1,
            "merge_outcome_held": 1,
            "progress_stalled": 1,
            "task_closed_after_merge": 1,
            "task_started": 1,
        });
        assert_eq!(json["inbox_notices_by_kind"], expected);
        assert!(json["inbox_notices_by_kind"].get("state").is_none());

        let text = render(&report);
        for line in [
            "inbox-only factory_binary_skew: 1",
            "inbox-only merge_outcome_held: 1",
            "inbox-only progress_stalled: 1",
            "inbox-only task_closed_after_merge: 1",
            "inbox-only task_started: 1",
        ] {
            assert!(text.contains(line), "missing `{line}` in:\n{text}");
        }

        let since = Utc::now() - chrono::Duration::minutes(5);
        let until = Utc::now() + chrono::Duration::minutes(5);
        let window_report = window::build(&root, since, until).unwrap();
        let window_json = serde_json::to_value(&window_report).unwrap();
        assert_eq!(window_json["inbox_notices_by_kind"], expected);
    }
}
