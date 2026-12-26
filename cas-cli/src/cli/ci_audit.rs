//! `cas ci audit`: read-only GitHub Actions history analyzer (cas-3cb68).
//!
//! Reads runs, jobs, steps, annotations and selected logs through `gh api`,
//! changes nothing, and reports nine language-agnostic CI pitfalls with the
//! three costliest fixes first. For this checkout it also counts the fixed
//! waits and long literal assertions in its tests.

mod collect;
mod detect;
mod landings;
mod needs;
mod queue;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use anyhow::Context;
use chrono::{Duration, NaiveDate, Utc};
use clap::{Args, Subcommand};
use serde::Serialize;

use super::Cli;
use cas_factory_ops::test_smells::{self, Kind};
use collect::Snapshot;
use detect::Findings;

/// How long one audit's read of a repository and window serves the next.
const SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

#[derive(Subcommand)]
pub enum CiCommands {
    /// Report CI pitfalls from a repository's GitHub Actions history (read-only)
    Audit(AuditArgs),
}

#[derive(Args)]
pub struct AuditArgs {
    /// GitHub repository as owner/name; defaults to this checkout's repository
    #[arg(long)]
    pub repo: Option<String>,
    /// Days of history to read, ending at --until
    #[arg(long, default_value_t = 7)]
    pub days: u32,
    /// Last UTC day to read, YYYY-MM-DD; defaults to today
    #[arg(long)]
    pub until: Option<NaiveDate>,
    /// Write the collected snapshot JSON to this path
    #[arg(long, hide = true)]
    pub save: Option<PathBuf>,
    /// Analyze a saved snapshot instead of calling GitHub
    #[arg(long, hide = true)]
    pub load: Option<PathBuf>,
}

#[derive(Serialize)]
struct TopFix {
    detector: &'static str,
    minutes: f64,
    fix: String,
}

#[derive(Serialize)]
struct Report {
    repo: String,
    since: String,
    until: String,
    runs: usize,
    jobs: usize,
    api_calls: usize,
    top_fixes: Vec<TopFix>,
    findings: Findings,
    /// Fixed waits and long literal assertions in this checkout's tests.
    #[serde(skip_serializing_if = "Option::is_none")]
    test_smells: Option<BTreeMap<Kind, usize>>,
}

pub fn execute(cmd: &CiCommands, cli: &Cli) -> anyhow::Result<()> {
    let CiCommands::Audit(args) = cmd;
    let (snap, calls) = match &args.load {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
            (serde_json::from_str::<Snapshot>(&text).context("parse snapshot")?, 0)
        }
        None => {
            let repo = match &args.repo {
                Some(repo) => repo.clone(),
                None => current_repo()?,
            };
            let until = args.until.unwrap_or_else(|| Utc::now().date_naive());
            let since = until - Duration::days(i64::from(args.days.max(1)) - 1);
            eprintln!("Reading GitHub Actions history of {repo}, {since} to {until} (read-only)...");
            read_shared(&repo, since, until)?
        }
    };
    if let Some(path) = &args.save {
        std::fs::write(path, serde_json::to_string(&snap)?).with_context(|| format!("write {}", path.display()))?;
    }
    let mut report = report(&snap, calls);
    if args.repo.as_deref().is_none_or(|repo| is_checkout_of(Path::new("."), repo)) {
        report.test_smells = checkout_smells(Path::new("."));
    }
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(())
}

/// One read per repository and window per hour for every audit on this machine.
fn read_shared(repo: &str, since: NaiveDate, until: NaiveDate) -> anyhow::Result<(Snapshot, usize)> {
    let mut calls = 0;
    let key = format!("ci-audit {repo} {since} {until}");
    let bytes = crate::gh_budget::shared_read(&key, SNAPSHOT_TTL, || -> anyhow::Result<Vec<u8>> {
        let (snap, used) = collect::collect(repo, since, until)?;
        calls = used;
        Ok(serde_json::to_vec(&snap)?)
    })?;
    if calls == 0 {
        eprintln!("Reused this machine's read from the last hour: no GitHub API calls.");
    }
    Ok((serde_json::from_slice(&bytes).context("parse snapshot")?, calls))
}

fn is_checkout_of(dir: &Path, repo: &str) -> bool {
    crate::github_repo::origin_slug(dir, std::time::Duration::from_secs(10))
        .ok()
        .flatten()
        .is_some_and(|slug| slug.eq_ignore_ascii_case(repo))
}

fn checkout_smells(dir: &Path) -> Option<BTreeMap<Kind, usize>> {
    let out = Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(dir).output().ok()?;
    out.status.success().then(|| test_smells::inventory(Path::new(String::from_utf8_lossy(&out.stdout).trim())))?
}

fn current_repo() -> anyhow::Result<String> {
    let mut command = Command::new(crate::github_repo::gh_binary());
    command.args(["repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"]);
    let out = crate::gh_budget::output(&mut command, std::time::Duration::from_secs(30)).context("run `gh repo view` (install GitHub CLI)")?;
    if let Some(refusal) = crate::gh_budget::local_refusal(&out) {
        anyhow::bail!("{refusal}");
    }
    let repo = String::from_utf8_lossy(&out.stdout).trim().to_string();
    anyhow::ensure!(out.status.success() && !repo.is_empty(), "no GitHub repository here; pass --repo owner/name");
    Ok(repo)
}

fn report(snap: &Snapshot, api_calls: usize) -> Report {
    let findings = detect::analyze(snap);
    Report {
        repo: snap.repo.clone(),
        since: snap.since.clone(),
        until: snap.until.clone(),
        runs: snap.runs.len(),
        jobs: snap.runs.iter().map(|r| r.jobs.len()).sum(),
        api_calls,
        top_fixes: top_fixes(&findings),
        findings,
        test_smells: None,
    }
}

/// Gates and greens that let breaks through rank first, then a queue that
/// outweighs all the work it delayed, then job-minutes.
fn top_fixes(f: &Findings) -> Vec<TopFix> {
    let mut first = Vec::new();
    if let Some(g) = f.vacuous_gates.first() {
        first.push(TopFix {
            detector: "vacuous_gates",
            minutes: 0.0,
            fix: format!(
                "{} passed {}x on {} with {} of {} jobs skipped; make it fail when its work is skipped",
                g.job, g.vacuous, g.event, g.jobs_skipped, g.jobs_gated
            ),
        });
    }
    if let Some(g) = f.false_greens.first() {
        first.push(TopFix {
            detector: "false_greens",
            minutes: 0.0,
            fix: format!("{} went green {} of {} times with an error; fail the job on it", g.job, g.with_errors, g.sampled),
        });
    }
    let q = &f.queue;
    if let Some(waited) = q.queue_minutes.filter(|waited| *waited > q.run_minutes) {
        let peak = &q.peak_hosted;
        let volume = match q.volume.runs_per_landed_change {
            Some(runs) => format!("cut the {runs} branch runs per landed change"),
            None => "cut branch runs".to_string(),
        };
        first.push(TopFix {
            detector: "queue",
            minutes: waited,
            fix: format!(
                "jobs queued {} min to run {} min ({} waited most), hosted peak {} of plan limit {}; {volume} or add runners",
                n(waited),
                n(q.run_minutes),
                q.jobs.first().map_or("", |j| j.job.as_str()),
                peak.jobs,
                peak.plan_limit
            ),
        });
    }
    let mut cost = Vec::new();
    let b = &f.duplicate_builds;
    if b.extra_minutes > 0.0 {
        cost.push(TopFix {
            detector: "duplicate_builds",
            minutes: b.extra_minutes,
            fix: format!("up to {} jobs build one push; build once and share the output", b.max_jobs),
        });
    }
    let t = &f.duplicate_tests;
    if t.extra_minutes > 0.0 {
        cost.push(TopFix {
            detector: "duplicate_tests",
            minutes: t.extra_minutes,
            fix: format!("{} trees tested more than once; reuse a passing result for the same tree", t.retested),
        });
    }
    if let Some(z) = f.zero_catch.zero.first() {
        let total: f64 = f.zero_catch.zero.iter().map(|z| z.minutes).sum();
        cost.push(TopFix {
            detector: "zero_catch",
            minutes: total,
            fix: format!("{} jobs never alone caught a real break ({} {} min); drop or demote them", f.zero_catch.zero.len(), z.job, z.minutes),
        });
    }
    let d = &f.runner_deaths;
    if d.total > 0 {
        cost.push(TopFix {
            detector: "runner_deaths",
            minutes: d.minutes,
            fix: format!("{} jobs died on the runner (memory, timeout, lost runner); split or size up the heaviest", d.total),
        });
    }
    let r = &f.default_branch_reds;
    if r.stale_test > 0 {
        cost.push(TopFix {
            detector: "default_branch_reds",
            minutes: r.stale_minutes,
            fix: format!("{} of {} red default-branch pushes were stale tests; run changed tests before merge", r.stale_test, r.total),
        });
    }
    let c = &f.cache;
    if c.timeout_minutes > 0.0 {
        cost.push(TopFix {
            detector: "cache",
            minutes: c.timeout_minutes,
            fix: format!("jobs timed out on a cold cache ({}% full); trim cache keys", percent(c.used_bytes, c.limit_bytes)),
        });
    }
    cost.sort_by(|a, b| b.minutes.total_cmp(&a.minutes));
    first.into_iter().chain(cost).take(3).collect()
}

fn percent(part: u64, whole: u64) -> u64 {
    if whole == 0 { 0 } else { part.saturating_mul(100) / whole }
}

fn n(x: f64) -> String {
    let digits = format!("{:.0}", x.max(0.0));
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Wrap a line at word boundaries to 80 columns, indenting continuations.
fn fit(line: String) -> String {
    let body = line.trim_start_matches(' ');
    let mut out = " ".repeat(line.len() - body.len());
    let mut width = out.len();
    for (i, word) in body.split(' ').enumerate() {
        let len = word.chars().count();
        if i > 0 && width + 1 + len > 80 {
            out.push_str("\n            ");
            width = 12;
        } else if i > 0 {
            out.push(' ');
            width += 1;
        }
        out.push_str(word);
        width += len;
    }
    out
}

fn required_lines(c: &detect::RequiredChecks) -> Vec<String> {
    let mut lines = Vec::new();
    if !c.unreadable.is_empty() {
        lines.push(format!("  required  unknown which checks are required: {}", c.unreadable.join(", ")));
    } else if c.contexts.is_empty() {
        lines.push("  required  the default branch requires no checks".to_string());
    } else {
        let runs: Vec<String> = c
            .mislabelled
            .iter()
            .take(2)
            .map(|m| format!("; run {} {} by {}", m.run_id, m.conclusion.as_deref().unwrap_or("red"), m.jobs.join(", ")))
            .collect();
        let unknown = if c.unknown_runs.is_empty() { String::new() } else { format!("; {} more unknown", c.unknown_runs.len()) };
        lines.push(format!("  required  {} red runs passed every required check{}{unknown}", c.mislabelled.len(), runs.concat()));
    }
    if let Some(first) = c.skipped.first() {
        lines.push(format!("  skipped   {} green runs skipped a required check; run {} {}", c.skipped.len(), first.run_id, first.job));
    }
    lines
}

fn landing_line(l: &landings::Landings) -> String {
    if let Some(why) = &l.unreadable {
        return format!("  landings  unknown: {why}");
    }
    let flagged = l.flagged.iter().take(2).map(|f| {
        let change = f.pr.map_or_else(|| format!("merge {}", f.commit.get(..10).unwrap_or(&f.commit)), |pr| format!("PR #{pr}"));
        let checks: Vec<String> = f
            .checks
            .iter()
            .map(|c| match (c.at_landing, c.conclusion.as_deref()) {
                (landings::AtLanding::Pending, Some(end)) => format!("{} pending, then {end}", c.check),
                (landings::AtLanding::Pending, None) => format!("{} pending", c.check),
                (landings::AtLanding::Red, end) => format!("{} {}", c.check, end.unwrap_or("red")),
                (landings::AtLanding::Missing, _) => format!("{} never reported", c.check),
            })
            .collect();
        format!("; {change} {}", checks.join(", "))
    });
    let unknown = if l.unknown.is_empty() { String::new() } else { format!("; {} more unknown", l.unknown.len()) };
    format!(
        "  landings  {} of {} landed without green required checks{}{unknown}",
        l.flagged.len(),
        l.flagged.len() + l.green,
        flagged.collect::<String>()
    )
}

fn render(r: &Report) -> String {
    let f = &r.findings;
    let mut lines = Vec::new();
    let minutes: f64 = r.top_fixes.iter().map(|t| t.minutes).sum();
    let word = if r.top_fixes.is_empty() { "clean" } else { "fix" };
    lines.push(format!("{word}: {} top fixes, {} job-minutes, {} {}..{}", r.top_fixes.len(), n(minutes), r.repo, r.since, r.until));
    for (i, t) in r.top_fixes.iter().enumerate() {
        let cost = if t.minutes > 0.0 { format!("{} min", n(t.minutes)) } else { "lets breaks in".to_string() };
        lines.push(format!("{}. {cost}: {}", i + 1, t.fix));
    }
    lines.push(String::new());
    let b = &f.duplicate_builds;
    lines.push(format!(
        "a builds    {} pushes built; median {} jobs build a push, max {}; {} extra min",
        b.pushes, b.median_jobs, b.max_jobs, n(b.extra_minutes)
    ));
    let t = &f.duplicate_tests;
    let selected = t.tests_selected.iter().max().copied().unwrap_or(0);
    lines.push(format!(
        "b retests   {} of {} trees tested twice, {} extra min; {} of {} tests run",
        t.retested, t.trees, n(t.extra_minutes), selected, t.tests_known
    ));
    match f.vacuous_gates.first() {
        Some(g) => lines.push(format!(
            "c gates     {} passed {} of {} times on {} doing nothing{}",
            g.job,
            g.vacuous,
            g.passes,
            g.event,
            g.evidence.as_deref().map(|e| format!(": \"{e}\"")).unwrap_or_default()
        )),
        None => lines.push("c gates     0 vacuous passes".to_string()),
    }
    lines.extend(required_lines(&f.required_checks));
    lines.push(landing_line(&f.landings));
    for g in f.false_greens.iter().take(2) {
        lines.push(format!("d greens    {} green {} of {} with \"{}\"", g.job, g.with_errors, g.sampled, g.example));
    }
    if f.false_greens.is_empty() {
        lines.push("d greens    0 green jobs with errors".to_string());
    }
    let z = &f.zero_catch;
    let names: Vec<&str> = z.zero.iter().take(3).map(|j| j.job.as_str()).collect();
    lines.push(format!("e catches   {} real breaks; 0 unique catches: {}", z.real_reds, names.join(", ")));
    let d = &f.runner_deaths;
    let kinds: Vec<String> = d.by_kind.iter().take(3).map(|k| format!("{} {}x {}", k.kind, k.count, k.job)).collect();
    lines.push(format!("f deaths    {} jobs, {} min: {}", d.total, n(d.minutes), kinds.join("; ")));
    for p in d.peaks.iter().take(2) {
        let runner = p.runner_gb.map(|gb| format!(" of a {gb} GB runner")).unwrap_or_else(|| " (self-hosted)".to_string());
        lines.push(format!("  peak      {} GB{runner} in {}, {} min", p.gb, p.job, p.minutes));
    }
    let g = &f.default_branch_reds;
    lines.push(format!(
        "g reds      {} red pushes: {} real, {} stale test, {} infra, {} unresolved",
        g.total, g.real, g.stale_test, g.infra, g.unresolved
    ));
    let j = &f.job_reds;
    let counts = |c: &detect::VerdictCounts| format!("{} infra, {} cancelled, {} code", c.infra, c.cancelled, c.code);
    lines.push(format!("  jobs      default branch: {}; other branches: {}", counts(&j.default_branch), counts(&j.other_branches)));
    match j.infra_clusters.first() {
        Some(c) => {
            let ids: Vec<String> = c.run_ids.iter().map(u64::to_string).collect();
            lines.push(format!("  outage    {} hit {} runs within an hour: {}", c.cause, ids.len(), ids.join(", ")));
        }
        None => lines.push("  outage    no infra cause hit 2 runs within an hour".to_string()),
    }
    lines.push(format!("  compile   {} jobs on other branches failed to compile or lint", j.other_branch_compile_reds));
    for c in f.critical_path.iter().take(2) {
        lines.push(format!(
            "h path      {} {} min (slowest {}); {} sets the wall: {} min run, {} min queued on its path",
            c.workflow.rsplit('/').next().unwrap_or(&c.workflow),
            c.median_wall_minutes,
            c.runs,
            c.wall_job,
            c.wall_job_median_minutes,
            c.queue_median_minutes
        ));
    }
    if f.critical_path.is_empty() {
        lines.push("h path      no green run".to_string());
    }
    lines.extend(queue_lines(&f.queue));
    let c = &f.cache;
    let worst = c.jobs.first().map(|j| format!("; {} median {}% hits", j.job, j.median)).unwrap_or_default();
    lines.push(format!("i cache     {}% full{worst}", percent(c.used_bytes, c.limit_bytes)));
    if let Some(smells) = &r.test_smells {
        let count = |kind: &Kind| format!("{} {}", smells.get(kind).copied().unwrap_or(0), kind.name());
        let (waits, pins): (Vec<Kind>, Vec<Kind>) = Kind::ALL.into_iter().partition(|kind| kind.is_wait());
        lines.push(format!("j waits     {}", waits.iter().map(count).collect::<Vec<_>>().join(", ")));
        lines.push(format!("k pins      {}", pins.iter().map(count).collect::<Vec<_>>().join(", ")));
    } else {
        lines.push(format!("j waits     not counted: run this in a checkout of {}", r.repo));
    }
    lines.push(String::new());
    lines.push(format!("{} runs, {} jobs, {} API calls, read-only. Details: --json", r.runs, r.jobs, r.api_calls));
    let mut out: String = lines.into_iter().map(fit).collect::<Vec<_>>().join("\n");
    out.push('\n');
    out
}

fn queue_lines(q: &queue::Queue) -> Vec<String> {
    let at = |t| crate::fs_stamp::eastern(t).format("%b %-d, %-I:%M %p ET").to_string();
    let or_unknown = |x: Option<String>| x.unwrap_or_else(|| "unknown".to_string());
    let mut lines = vec![format!("  queue     {} min queued, {} min run", or_unknown(q.queue_minutes.map(n)), n(q.run_minutes))];
    for j in q.jobs.iter().take(2) {
        if let (Some(median), Some(p90)) = (j.queue_median_seconds, j.queue_p90_seconds) {
            lines.push(format!(
                "  wait      {}: median {} s queued, {} s run; p90 {} s queued, {} s run",
                j.job, n(median), n(j.run_median_seconds), n(p90), n(j.run_p90_seconds)
            ));
        }
    }
    lines.push(match q.stale_runs.as_deref() {
        None => "  stuck     unknown: the queued runs were not read".to_string(),
        Some([]) => "  stuck     0 runs queued over 24 hours".to_string(),
        Some(stale) => {
            let ids: Vec<String> = stale.iter().map(|r| r.run_id.to_string()).collect();
            format!("  stuck     {} runs queued over 24 hours, oldest since {}: {}", ids.len(), at(stale[0].queued_at), ids.join(", "))
        }
    });
    let p = &q.peak_hosted;
    let when = p.at.map(|t| format!(" at {}, {} runs created that hour", at(t), p.runs_that_hour)).unwrap_or_default();
    let unplaced = if p.jobs_on_unknown_runners > 0 { format!("; {} jobs on unknown runners", p.jobs_on_unknown_runners) } else { String::new() };
    lines.push(format!("  hosted    peak {} jobs, plan limit {}{when}{unplaced}", p.jobs, p.plan_limit));
    let v = &q.volume;
    lines.push(format!(
        "  volume    {} branch runs, {} landed changes, {} runs per change",
        v.branch_runs,
        or_unknown(v.landed_changes.map(|x| x.to_string())),
        or_unknown(v.runs_per_landed_change.map(|x| x.to_string()))
    ));
    let w = &q.window;
    if let (true, Some(oldest)) = (w.starts_late, w.oldest_run_at) {
        lines.push(format!("  window    oldest run {}, after the window opened", at(oldest)));
    }
    if !w.cut_days.is_empty() {
        lines.push(format!("  window    cut at GitHub's 1,000 listed runs on {}; older runs are missing", w.cut_days.join(", ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_fixes_put_gates_that_let_breaks_in_before_minutes() {
        let r = report(&detect::tests::cassy(), 0);
        let order: Vec<&str> = r.top_fixes.iter().map(|t| t.detector).collect();
        assert_eq!(order[..2], ["vacuous_gates", "false_greens"]);
        assert_eq!(order.len(), 3);
        assert!(render(&r).lines().all(|l| l.chars().count() <= 80));
    }

    #[test]
    fn a_queue_that_outweighs_run_time_is_a_top_fix() {
        let r = report(&detect::tests::queue_heavy(), 0);
        assert_eq!((r.top_fixes[0].detector, r.top_fixes[0].minutes), ("queue", 138.0));
        let text = render(&r);
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("hosted peak 3 of plan limit unknown; cut the 2.5 branch runs per landed change"), "{text}");
        assert!(flat.contains("peak 3 jobs, plan limit unknown at Dec 16, 10:10 AM ET, 2 runs created that hour"), "{text}");
        assert!(flat.contains("stuck 2 runs queued over 24 hours, oldest since Sep 13, 5:03 AM ET: 34748880342, 9"), "{text}");
        assert!(flat.contains("oldest run Dec 16, 9:00 AM ET, after the window opened"), "{text}");
        assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");
    }

    #[test]
    fn the_report_counts_verdicts_and_names_the_largest_outage_runs() {
        let text = render(&report(&detect::tests::outage(), 0));
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("default branch: 4 infra, 0 cancelled, 1 code; other branches: 4 infra, 1 cancelled, 5 code"), "{text}");
        assert!(flat.contains("Initialize containers hit 3 runs within an hour: 1, 2, 3 "), "{text}");
        assert!(flat.contains("compile 1 jobs on other branches"), "{text}");
    }

    #[test]
    fn the_report_names_the_optional_job_behind_a_red_label() {
        let mut snap = detect::tests::mislabelled();
        let flat = |snap: &Snapshot| render(&report(snap, 0)).split_whitespace().collect::<Vec<_>>().join(" ");
        let text = flat(&snap);
        assert!(text.contains("1 red runs passed every required check; run 1 cancelled by Full lane / Fast Validation — suite archive build (heavy slot); 1 more unknown"), "{text}");
        assert!(text.contains("1 green runs skipped a required check; run 4 Fast Validation"), "{text}");
        snap.required = None;
        assert!(flat(&snap).contains("unknown which checks are required"));
    }

    #[test]
    fn the_report_names_the_change_and_check_that_landed_early() {
        let text = render(&report(&landings::tests::landed(), 0));
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains(
                "landings 5 of 9 landed without green required checks; PR #2990 Fast Validation pending, then failure; \
                 merge m775e Full lane / Fast Validation pending, then failure; 2 more unknown"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_audit_counts_each_kind_of_test_smell_in_this_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(dir.path()).output().unwrap().status.success());
        git(&["init", "-q"]);
        std::fs::write(
            dir.path().join("a.spec.ts"),
            "test('x', async () => {\n  await page.waitForTimeout(5);\n  await page.waitForTimeout(5);\n  await page.waitForLoadState('networkidle');\n});\n",
        ).unwrap();
        git(&["add", "."]);
        let mut r = report(&detect::tests::cassy(), 0);
        assert!(render(&r).contains("j waits     not counted"));
        git(&["remote", "add", "origin", "https://github.com/Owner/name.git"]);
        assert!(is_checkout_of(dir.path(), "owner/name") && !is_checkout_of(dir.path(), "owner/other"));
        r.test_smells = checkout_smells(dir.path());
        let text = render(&r);
        assert!(text.contains("j waits     2 waitForTimeout, 1 networkidle, 0 JS sleep, 0 Rust sleep\n"), "{text}");
        assert!(text.contains("k pins      0 long literal assertion\n"), "{text}");
        assert_eq!(serde_json::to_value(&r).unwrap()["test_smells"]["wait_for_timeout"], 2);
    }

    /// cas-852b replay: five audits in 35 minutes spent the shared quota and
    /// stalled merges. An audit leaves Cassy's floor, even when one run's
    /// fan-out outgrows its estimate; it is logged; a repeat reads nothing,
    /// even for the longest repository name GitHub allows.
    #[cfg(unix)]
    #[test]
    fn an_audit_keeps_the_merge_floor_and_a_repeat_costs_no_calls_cas_852b() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_TEST_GH_BUDGET", "1");
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let script = r#"#!/bin/sh
echo "$*" >> 'DIR/calls'
case "$2" in
  rate_limit) echo '{"resources":{"core":{"remaining":'"$(cat 'DIR/left')"',"reset":1796764138}}}' ;;
  */jobs*) cat 'DIR/jobs' ;;
  *actions/runs*) cat 'DIR/runs' ;;
  repos/*) echo '{"default_branch":"main"}' ;;
  *) echo '{}' ;;
esac
"#;
        crate::test_paths::warm_stub(&path("gh"), &script.replace("DIR", &dir.path().display().to_string()));
        env.set(crate::github_issue_attach::GH_BIN_ENV, path("gh"));
        let sent = || std::fs::read_to_string(path("calls")).unwrap_or_default().lines().count();
        let day = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        // One red push to main whose 400 failed jobs each need an annotation read.
        let run = serde_json::json!({"id": 7, "status": "completed", "conclusion": "failure", "event": "push",
            "head_branch": "main", "head_sha": "abc", "path": ".github/workflows/ci.yml", "created_at": "2026-12-08T10:00:00Z"});
        let jobs: Vec<_> = (1..=400)
            .map(|id| serde_json::json!({"id": id, "name": format!("job {id}"), "conclusion": "failure",
                "started_at": "2026-12-08T10:00:00Z", "completed_at": "2026-12-08T10:05:00Z",
                "steps": [{"name": "test", "conclusion": "failure"}]}))
            .collect();
        std::fs::write(path("runs"), serde_json::json!({"workflow_runs": [run]}).to_string()).unwrap();
        std::fs::write(path("jobs"), serde_json::json!({"jobs": jobs}).to_string()).unwrap();

        // About 305 calls fit in 1,200 left, but not with 1,000 kept for merges.
        std::fs::write(path("left"), "1200").unwrap();
        let refused = read_shared("o/r", day, day).err().expect("refused under the floor").to_string();
        assert!(refused.contains("1200 left until 4:08 PM ET, and Cassy keeps 1000"), "{refused}");
        assert_eq!(sent(), 3, "repository, one day's runs, the free quota read");

        std::fs::write(path("left"), "1305").unwrap();
        let stopped = read_shared("o/r", day, day).err().expect("stopped at the floor").to_string();
        assert!(stopped.contains("Cassy keeps 1000 of the hourly quota"), "{stopped}");
        assert!(sent() - 6 <= 1305 - 1000, "{} calls after admission", sent() - 6);

        std::fs::write(path("runs"), r#"{"workflow_runs":[]}"#).unwrap();
        std::fs::write(path("left"), "4000").unwrap();
        let longest = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        let (_, first) = read_shared(&longest, day, day).unwrap();
        assert!(first > 0);
        let before = sent();
        let (_, repeat) = read_shared(&longest, day, day).unwrap();
        assert_eq!((repeat, sent()), (0, before), "the same window within the hour is not read again");

        let usage = crate::gh_budget::usage(std::time::Duration::from_secs(3600), 20);
        assert!(usage.top.iter().any(|(caller, ..)| caller.starts_with("cli/ci_audit/collect.rs:")), "{:?}", usage.top);
    }
}
