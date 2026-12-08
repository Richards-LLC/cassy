//! The nine detectors. Each judges only job and step names, durations,
//! conclusions, log lines, annotations and the workflow's `needs`, so any
//! language's CI qualifies.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;

use super::collect::{Fix, Job, Run, Snapshot, Step};

fn rx(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

static SHARD: LazyLock<Regex> = LazyLock::new(|| rx(r"\b\d+/(\d+)\b"));
static BOOK: LazyLock<Regex> = LazyLock::new(|| {
    rx(r"(?i)^(set up job|complete job|set up runner|complete runner|post |run actions/(checkout|upload-artifact|download-artifact|cache))")
});
static BUILD: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)(\bbuild\b|compil|clippy|doctest|check workspace|typecheck)"));
static NOT_BUILD: LazyLock<Regex> =
    LazyLock::new(|| rx(r"(?i)(no-build|upload|download|cache|decide|measure|audit|publish|benchmark|timings)"));
static TEST: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)\btests?\b|\bshard\b|\bspecs?\b|\bjourneys?\b|\be2e\b"));
/// Steps that prepare the runner; a failure there is infrastructure, not code.
static SETUP: LazyLock<Regex> =
    LazyLock::new(|| rx(r"(?i)^(set ?up|install|checkout|download|cache|login)\b|[/ ]setup[-_ ]|actions/(checkout|cache|setup-)"));
static DEFER: LazyLock<Regex> =
    LazyLock::new(|| rx(r"(?i)\b(is|was|are|were|been|being) deferred\b|\bdeferr(ed|ing) to\b|\bnothing to (do|validate|test|check)\b"));
static DEATHS: LazyLock<[(&str, Regex); 4]> = LazyLock::new(|| {
    [
        ("exit 143/137", rx(r"exit code (143|137)")),
        ("lost runner", rx(r"(?i)lost communication|runner has received a shutdown signal")),
        ("queue starved", rx(r"(?i)maximum execution time while awaiting a runner")),
        ("timeout", rx(r"(?i)exceeded the maximum execution time of")),
    ]
});
static STRONG: LazyLock<Regex> = LazyLock::new(|| rx(r"panicked at|error\[E\d+\]|AssertionError|Traceback|^FAIL\b|^not ok\b|\bFAILED\b|✕|✗"));
static WEAK: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)^(##\[error\])?\s*error\b"));
static FILE: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        rx(r"panicked at ([^\s:]+\.[A-Za-z]{1,6}):(\d+)"),
        rx(r"--> ([^\s:]+\.[A-Za-z]{1,6}):(\d+)"),
        rx(r#"File "([^"]+\.[A-Za-z]{1,6})", line (\d+)"#),
        rx(r"([A-Za-z0-9_.\-/]+/[A-Za-z0-9_.\-]+\.[A-Za-z]{1,6}):(\d+)"),
        rx(r"(?:FAIL|ERROR|[Ee]rror)\b.*?\s\.?/?((?:[A-Za-z0-9_.\-]+/)+[A-Za-z0-9_.\-]+\.[A-Za-z]{1,6})\b"),
    ]
});
static WORKSPACE: LazyLock<Regex> = LazyLock::new(|| rx(r"^.*?/(work|__w)/[^/]+/[^/]+/"));
static VENDOR: LazyLock<Regex> = LazyLock::new(|| rx(r"(\.cargo/registry|node_modules|/rustc/|site-packages|^/usr/)"));
static TESTPATH: LazyLock<Regex> =
    LazyLock::new(|| rx(r"(?i)(^|/)(tests?|spec|specs|__tests__|e2e)/|(^|/)test[-_][^/]*$|[-_.](test|tests|spec)\.[a-z]+$"));
static ASSERT: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)assert|expect|should|\.to[A-Z]|ensure|\bverify\b"));
/// Test-runner summary lines: (selected, skipped) per runner family.
static TEST_COUNT: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        rx(r"Starting (\d+) tests? across \d+ binar(?:y|ies)(?: \((\d+) tests? skipped\))?"),
        rx(r"=+ (\d+) passed(?:, (\d+) skipped)?"),
        rx(r"Tests:\s+(?:\d+ failed, )?(?:(\d+) skipped, )?(\d+) passed"),
    ]
});
static PEAK: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)peak[^0-9\n]{0,60}?([0-9]+(?:\.[0-9]+)?)\s*(GB|GiB|MB|MiB)"));
static MAX_RSS: LazyLock<Regex> = LazyLock::new(|| rx(r"Maximum resident set size \(kbytes\): (\d+)"));
static HOSTED: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)^(ubuntu|windows)-"));
static HIT_COUNT: LazyLock<Regex> = LazyLock::new(|| rx(r"(\d+) hits? / (\d+) miss"));
static HIT_RATE: LazyLock<Regex> = LazyLock::new(|| rx(r"(?i)hit rate (\d+(?:\.\d+)?)%"));

fn ts(s: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?).ok().map(|d| d.with_timezone(&Utc))
}

fn secs(a: Option<&str>, b: Option<&str>) -> f64 {
    match (ts(a), ts(b)) {
        (Some(a), Some(b)) => (b - a).num_milliseconds() as f64 / 1000.0,
        _ => 0.0,
    }
}

pub fn job_secs(j: &Job) -> f64 {
    secs(j.started_at.as_deref(), j.completed_at.as_deref())
}

fn step_secs(s: &Step) -> f64 {
    secs(s.started_at.as_deref(), s.completed_at.as_deref())
}

fn is(c: &Option<String>, want: &str) -> bool {
    c.as_deref() == Some(want)
}

/// Text of a stored log line without its timestamp.
fn text(line: &str) -> &str {
    line.split_once(' ').map_or(line, |(_, t)| t)
}

/// Job identity across runs: last ` / ` segment, shard numbers folded (`2/3` → `*/3`).
pub fn ident(name: &str) -> String {
    let last = name.rsplit(" / ").next().unwrap_or(name);
    SHARD.replace_all(last, "*/${1}").into_owned()
}

fn worked(s: &Step) -> bool {
    matches!(s.conclusion.as_deref(), Some("success" | "failure"))
}

fn build_steps(j: &Job) -> Vec<&Step> {
    j.steps.iter().filter(|s| worked(s) && BUILD.is_match(&s.name) && !NOT_BUILD.is_match(&s.name) && step_secs(s) >= 60.0).collect()
}

pub fn test_steps(j: &Job) -> Vec<&Step> {
    j.steps
        .iter()
        .filter(|s| worked(s) && TEST.is_match(&s.name) && !NOT_BUILD.is_match(&s.name) && !BUILD.is_match(&s.name) && step_secs(s) >= 60.0)
        .collect()
}

fn ran(j: &Job) -> bool {
    !matches!(j.conclusion.as_deref(), Some("skipped") | None) && job_secs(j) > 0.0
}

/// The fan-in job: the last to start, after every other job that ran had finished.
pub fn fan_in(r: &Run) -> Option<usize> {
    let jobs: Vec<usize> = (0..r.jobs.len())
        .filter(|&i| !is(&r.jobs[i].conclusion, "skipped") && r.jobs[i].started_at.is_some() && r.jobs[i].completed_at.is_some())
        .collect();
    if r.jobs.len() < 3 || jobs.len() < 2 {
        return None;
    }
    let last = jobs.iter().copied().max_by(|a, b| r.jobs[*a].started_at.cmp(&r.jobs[*b].started_at))?;
    let start = ts(r.jobs[last].started_at.as_deref())?;
    let after = jobs.iter().filter(|&&i| i != last).all(|&i| {
        ts(r.jobs[i].completed_at.as_deref()).is_some_and(|done| done <= start + chrono::Duration::seconds(2))
    });
    after.then_some(last)
}

fn skipped_others(r: &Run, fan: usize) -> (usize, usize) {
    let others = r.jobs.len() - 1;
    let skipped = r.jobs.iter().enumerate().filter(|(i, j)| *i != fan && is(&j.conclusion, "skipped")).count();
    (skipped, others)
}

/// A green fan-in gate over a run where at least half the other jobs were skipped.
pub fn gate_candidate(r: &Run, fan: usize) -> bool {
    let (skipped, others) = skipped_others(r, fan);
    is(&r.jobs[fan].conclusion, "success") && others > 0 && skipped * 2 >= others
}

fn deferral(j: &Job) -> Option<String> {
    j.log.iter().map(|l| text(l)).find(|t| DEFER.is_match(t)).map(str::to_string)
}

/// Vacuous: the gate passed while it printed a deferral, or while three
/// quarters of the jobs it gates and most of its own work steps were skipped.
fn vacuous(r: &Run, fan: usize) -> bool {
    if !gate_candidate(r, fan) {
        return false;
    }
    let (skipped, others) = skipped_others(r, fan);
    let work: Vec<&Step> = r.jobs[fan].steps.iter().filter(|s| !BOOK.is_match(&s.name)).collect();
    let did = work.iter().filter(|s| is(&s.conclusion, "success")).count();
    deferral(&r.jobs[fan]).is_some() || (skipped * 4 >= others * 3 && did * 2 <= work.len())
}

pub fn deaths(j: &Job) -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> =
        j.annotations.iter().filter_map(|a| DEATHS.iter().find(|(_, re)| re.is_match(&a.message)).map(|(k, _)| *k)).collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

pub fn is_infra(j: &Job) -> bool {
    !deaths(j).is_empty()
}

/// First error line inside the failing step's log window and the repository
/// file it points at, skipping vendored and toolchain paths.
pub fn first_error(j: &Job) -> (Option<String>, Option<String>) {
    let failing = j.steps.iter().find(|s| is(&s.conclusion, "failure"));
    let lo = failing.and_then(|s| s.started_at.as_deref()).unwrap_or("");
    let hi = failing.and_then(|s| s.completed_at.as_deref()).unwrap_or("9999");
    let (lo, hi) = (lo.get(..19).unwrap_or(lo), hi.get(..19).unwrap_or(hi));
    let lines: Vec<&str> = j
        .log
        .iter()
        .filter(|l| {
            let stamp = l.get(..19).unwrap_or("");
            lo <= stamp && stamp <= hi
        })
        .map(|l| text(l))
        .filter(|t| !t.contains("Process completed with exit code"))
        .collect();
    let Some(idx) = lines.iter().position(|l| STRONG.is_match(l)).or_else(|| lines.iter().position(|l| WEAK.is_match(l))) else {
        return (None, None);
    };
    let err = Some(lines[idx].to_string());
    for l in &lines[idx.saturating_sub(2)..(idx + 60).min(lines.len())] {
        for re in FILE.iter() {
            if let Some(c) = re.captures(l) {
                let path = WORKSPACE.replace(&c[1], "").into_owned();
                if !VENDOR.is_match(&path) {
                    return (err, Some(path));
                }
            }
        }
    }
    (err, None)
}

fn median(xs: &mut [f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.sort_by(f64::total_cmp);
    let m = xs.len() / 2;
    if xs.len().is_multiple_of(2) { (xs[m - 1] + xs[m]) / 2.0 } else { xs[m] }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

pub struct Heur {
    default_branch: String,
}

impl Heur {
    pub fn new(s: &Snapshot) -> Self {
        Self { default_branch: s.default_branch.clone() }
    }

    pub fn is_default_push(&self, r: &Run) -> bool {
        r.event == "push" && r.branch.as_deref() == Some(self.default_branch.as_str())
    }
}

#[derive(Serialize)]
pub struct Findings {
    pub duplicate_builds: Builds,
    pub duplicate_tests: Retests,
    pub vacuous_gates: Vec<Gate>,
    pub false_greens: Vec<FalseGreen>,
    pub zero_catch: ZeroCatch,
    pub runner_deaths: Deaths,
    pub default_branch_reds: Reds,
    pub critical_path: Vec<Critical>,
    pub cache: CacheHealth,
}

#[derive(Serialize)]
pub struct Builds {
    pub pushes: usize,
    pub median_jobs: f64,
    pub max_jobs: usize,
    pub jobs: Vec<(String, usize)>,
    pub extra_minutes: f64,
}

#[derive(Serialize)]
pub struct Retests {
    pub trees: usize,
    pub retested: usize,
    pub by_events: BTreeMap<String, usize>,
    pub extra_minutes: f64,
    pub tests_selected: Vec<u64>,
    pub tests_known: u64,
}

#[derive(Serialize)]
pub struct Gate {
    pub job: String,
    pub event: String,
    pub passes: usize,
    pub vacuous: usize,
    pub jobs_skipped: usize,
    pub jobs_gated: usize,
    pub evidence: Option<String>,
}

#[derive(Serialize)]
pub struct FalseGreen {
    pub job: String,
    pub sampled: usize,
    pub with_errors: usize,
    pub example: String,
}

#[derive(Serialize)]
pub struct JobCatch {
    pub job: String,
    pub runs: usize,
    pub reds: usize,
    pub real: usize,
    pub unique: usize,
    pub minutes: f64,
}

#[derive(Serialize)]
pub struct ZeroCatch {
    pub real_reds: usize,
    pub zero: Vec<JobCatch>,
    pub catchers: Vec<JobCatch>,
}

#[derive(Serialize)]
pub struct Death {
    pub kind: &'static str,
    pub job: String,
    pub count: usize,
}

#[derive(Serialize)]
pub struct Peak {
    pub job: String,
    pub gb: f64,
    pub minutes: f64,
    pub runner_gb: Option<u32>,
}

#[derive(Serialize)]
pub struct Deaths {
    pub total: usize,
    pub minutes: f64,
    pub by_kind: Vec<Death>,
    pub peaks: Vec<Peak>,
}

#[derive(Serialize)]
pub struct Red {
    pub run_id: u64,
    pub verdict: &'static str,
    pub job: String,
    pub file: Option<String>,
    pub fix_commit: Option<String>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct Reds {
    pub total: usize,
    pub real: usize,
    pub stale_test: usize,
    pub infra: usize,
    pub unresolved: usize,
    pub stale_minutes: f64,
    pub runs: Vec<Red>,
}

#[derive(Serialize)]
pub struct Critical {
    pub workflow: String,
    pub runs: usize,
    pub median_wall_minutes: f64,
    pub chain: Vec<String>,
    pub chain_runs: usize,
    pub wall_job: String,
    /// Median minutes the wall job ran, not counting its queue.
    pub wall_job_median_minutes: f64,
    /// Median minutes the chain's jobs sat queued before starting.
    pub queue_median_minutes: f64,
}

#[derive(Serialize)]
pub struct CacheRate {
    pub job: String,
    pub median: f64,
    pub min: f64,
    pub samples: usize,
    pub timeouts_at: Vec<f64>,
}

#[derive(Serialize)]
pub struct CacheHealth {
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub jobs: Vec<CacheRate>,
    pub timeout_minutes: f64,
}

pub fn analyze(s: &Snapshot) -> Findings {
    let h = Heur::new(s);
    let dpush: Vec<&Run> = s.runs.iter().filter(|r| h.is_default_push(r)).collect();
    let reds = default_branch_reds(s, &dpush);
    Findings {
        duplicate_builds: duplicate_builds(&dpush),
        duplicate_tests: duplicate_tests(s, &dpush),
        vacuous_gates: vacuous_gates(s),
        false_greens: false_greens(s),
        zero_catch: zero_catch(&dpush, &reds),
        runner_deaths: runner_deaths(s),
        critical_path: critical_path(s),
        cache: cache_health(s),
        default_branch_reds: reds,
    }
}

/// (a) Jobs that each spend a minute or more building the same default-branch push.
fn duplicate_builds(dpush: &[&Run]) -> Builds {
    let mut per_sha: BTreeMap<&str, BTreeMap<String, f64>> = BTreeMap::new();
    for r in dpush {
        for j in &r.jobs {
            let b = build_steps(j);
            if !b.is_empty() {
                *per_sha.entry(&r.sha).or_default().entry(ident(&j.name)).or_default() += b.iter().map(|x| step_secs(x)).sum::<f64>() / 60.0;
            }
        }
    }
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra = 0.0;
    let mut dup_counts = Vec::new();
    for v in per_sha.values() {
        for k in v.keys() {
            *names.entry(k.clone()).or_default() += 1;
        }
        let max = v.values().copied().fold(0.0, f64::max);
        extra += v.values().sum::<f64>() - max;
        if v.len() > 1 {
            dup_counts.push(v.len() as f64);
        }
    }
    let mut jobs: Vec<(String, usize)> = names.into_iter().collect();
    jobs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Builds {
        pushes: per_sha.len(),
        max_jobs: per_sha.values().map(BTreeMap::len).max().unwrap_or(0),
        median_jobs: median(&mut dup_counts),
        jobs,
        extra_minutes: extra.round(),
    }
}

/// (b) The same source tree tested by more than one run, and tests selected per green push.
fn duplicate_tests(s: &Snapshot, dpush: &[&Run]) -> Retests {
    let mut per_tree: BTreeMap<&str, Vec<(&str, f64)>> = BTreeMap::new();
    for r in &s.runs {
        let Some(tree) = r.tree.as_deref() else { continue };
        let minutes: f64 =
            r.jobs.iter().filter(|j| is(&j.conclusion, "success")).flat_map(test_steps).map(step_secs).sum::<f64>() / 60.0;
        if minutes > 0.0 {
            per_tree.entry(tree).or_default().push((r.event.as_str(), minutes));
        }
    }
    let mut by_events: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra = 0.0;
    let mut retested = 0;
    for v in per_tree.values().filter(|v| v.len() > 1) {
        retested += 1;
        let mut events: Vec<&str> = v.iter().map(|(e, _)| *e).collect();
        events.sort_unstable();
        events.dedup();
        *by_events.entry(events.join("+")).or_default() += 1;
        let max = v.iter().map(|(_, m)| *m).fold(0.0, f64::max);
        extra += v.iter().map(|(_, m)| m).sum::<f64>() - max;
    }
    let mut selected = Vec::new();
    let mut known = 0;
    for r in dpush.iter().filter(|r| is(&r.conclusion, "success")) {
        let mut ran_n = 0;
        for j in &r.jobs {
            if let Some((n, total)) = j.log.iter().find_map(|l| test_count(text(l))) {
                ran_n += n;
                known = known.max(total);
            }
        }
        if ran_n > 0 {
            selected.push(ran_n);
        }
    }
    Retests { trees: per_tree.len(), retested, by_events, extra_minutes: extra.round(), tests_selected: selected, tests_known: known }
}

/// (selected, selected + skipped) from one test-runner summary line.
fn test_count(line: &str) -> Option<(u64, u64)> {
    let num = |c: &regex::Captures<'_>, i: usize| c.get(i).and_then(|m| m.as_str().parse::<u64>().ok()).unwrap_or(0);
    let [nextest, pytest, jest] = &*TEST_COUNT;
    if let Some(c) = nextest.captures(line).or_else(|| pytest.captures(line)) {
        return Some((num(&c, 1), num(&c, 1) + num(&c, 2)));
    }
    jest.captures(line).map(|c| (num(&c, 2), num(&c, 2) + num(&c, 1)))
}

/// (c) Fan-in gates that pass while the work they gate did not run.
fn vacuous_gates(s: &Snapshot) -> Vec<Gate> {
    let mut gates: BTreeMap<(String, String), Gate> = BTreeMap::new();
    for r in &s.runs {
        let Some(fan) = fan_in(r) else { continue };
        if !is(&r.jobs[fan].conclusion, "success") {
            continue;
        }
        let j = &r.jobs[fan];
        let g = gates.entry((ident(&j.name), r.event.clone())).or_insert_with(|| Gate {
            job: ident(&j.name),
            event: r.event.clone(),
            passes: 0,
            vacuous: 0,
            jobs_skipped: 0,
            jobs_gated: 0,
            evidence: None,
        });
        g.passes += 1;
        if vacuous(r, fan) {
            g.vacuous += 1;
            (g.jobs_skipped, g.jobs_gated) = skipped_others(r, fan);
            if g.evidence.is_none() {
                g.evidence = deferral(j);
            }
        }
    }
    let mut out: Vec<Gate> = gates.into_values().filter(|g| g.vacuous > 0).collect();
    out.sort_by(|a, b| b.vacuous.cmp(&a.vacuous).then(a.job.cmp(&b.job)));
    out
}

/// (d) Successful jobs whose annotations or logs carry errors.
fn false_greens(s: &Snapshot) -> Vec<FalseGreen> {
    let mut by: BTreeMap<String, FalseGreen> = BTreeMap::new();
    for j in s.runs.iter().flat_map(|r| &r.jobs) {
        if !is(&j.conclusion, "success") || (j.annotations.is_empty() && j.log.is_empty()) {
            continue;
        }
        let k = ident(&j.name);
        let e = by.entry(k.clone()).or_insert_with(|| FalseGreen { job: k, sampled: 0, with_errors: 0, example: String::new() });
        e.sampled += 1;
        let mut errors = j
            .annotations
            .iter()
            .filter(|a| a.level == "failure")
            .map(|a| a.message.as_str())
            .chain(j.log.iter().filter_map(|l| l.split_once("##[error]").map(|(_, t)| t)))
            .peekable();
        let first = errors.peek().copied();
        let telling = errors.find(|m| !m.contains("Process completed with exit code")).or(first);
        if let Some(msg) = telling {
            e.with_errors += 1;
            if e.example.is_empty() {
                e.example = msg.trim().to_string();
            }
        }
    }
    let mut out: Vec<FalseGreen> = by.into_values().filter(|e| e.with_errors > 0).collect();
    let bare = |e: &FalseGreen| e.example.contains("Process completed with exit code");
    out.sort_by(|a, b| b.with_errors.cmp(&a.with_errors).then(bare(a).cmp(&bare(b))).then(a.job.cmp(&b.job)));
    out
}

fn verdict(f: &Fix) -> &'static str {
    let all_tests = |files: &[String]| !files.is_empty() && files.iter().all(|x| TESTPATH.is_match(x));
    if f.step.as_deref().is_some_and(|s| SETUP.is_match(s)) {
        "infra"
    } else if f.error.is_none() {
        "unresolved"
    } else if f.commit.is_some() {
        let asserts_only = !f.changed.is_empty() && f.changed.iter().all(|c| ASSERT.is_match(c));
        if all_tests(&f.commit_files) || asserts_only { "stale test" } else { "real" }
    } else if f.green_sha.is_some() {
        if all_tests(&f.range_files) { "stale test" } else { "real" }
    } else {
        "unresolved"
    }
}

/// (g) Red default-branch pushes: real break, stale test, runner death or unresolved.
fn default_branch_reds(s: &Snapshot, dpush: &[&Run]) -> Reds {
    let mut out = Reds { total: 0, real: 0, stale_test: 0, infra: 0, unresolved: 0, stale_minutes: 0.0, runs: Vec::new() };
    let mut reds: Vec<&&Run> = dpush.iter().filter(|r| is(&r.conclusion, "failure")).collect();
    reds.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    for r in reds {
        let fixes: Vec<&Fix> = s.fixes.iter().filter(|f| f.run_id == r.id).collect();
        let verdicts: Vec<&str> = fixes.iter().map(|f| verdict(f)).collect();
        let v = ["real", "stale test", "unresolved"].into_iter().find(|v| verdicts.contains(v)).unwrap_or("infra");
        out.total += 1;
        match v {
            "real" => out.real += 1,
            "stale test" => {
                out.stale_test += 1;
                out.stale_minutes += r.jobs.iter().map(job_secs).sum::<f64>() / 60.0;
            }
            "infra" => out.infra += 1,
            _ => out.unresolved += 1,
        }
        let lead = fixes.iter().find(|f| verdict(f) == v).or(fixes.first());
        out.runs.push(Red {
            run_id: r.id,
            verdict: v,
            job: lead.map(|f| ident(&f.job)).unwrap_or_default(),
            file: lead.and_then(|f| f.file.clone()),
            fix_commit: lead.and_then(|f| f.commit.clone()),
            error: lead.and_then(|f| f.error.clone()),
        });
    }
    out.stale_minutes = out.stale_minutes.round();
    out
}

/// Job identities that feed another job: in at least 80% of 3+ runs where both
/// ran, the other job starts within 30 s of this one finishing.
fn upstream(dpush: &[&Run]) -> HashSet<(String, String)> {
    let mut pairs: HashMap<(String, String, String), (usize, usize)> = HashMap::new();
    for r in dpush {
        let jobs: Vec<&Job> = r.jobs.iter().filter(|j| ran(j)).collect();
        for a in &jobs {
            let Some(end) = ts(a.completed_at.as_deref()) else { continue };
            for b in &jobs {
                if std::ptr::eq(*a, *b) {
                    continue;
                }
                let Some(start) = ts(b.started_at.as_deref()) else { continue };
                let e = pairs.entry((r.path.clone(), ident(&a.name), ident(&b.name))).or_default();
                e.0 += 1;
                let gap = (start - end).num_seconds();
                if (-1..=30).contains(&gap) {
                    e.1 += 1;
                }
            }
        }
    }
    pairs.into_iter().filter(|(_, (both, follow))| *both >= 3 && follow * 5 >= both * 4).map(|((p, a, _), _)| (p, a)).collect()
}

/// (e) Which jobs were the only failing job on a real break, and which never were.
fn zero_catch(dpush: &[&Run], reds: &Reds) -> ZeroCatch {
    let verdict: HashMap<u64, &str> = reds.runs.iter().map(|r| (r.run_id, r.verdict)).collect();
    let feeds = upstream(dpush);
    let mut stats: BTreeMap<String, JobCatch> = BTreeMap::new();
    let mut fed: HashSet<String> = HashSet::new();
    for r in dpush {
        let fan = fan_in(r);
        let work_fail: Vec<usize> =
            (0..r.jobs.len()).filter(|&i| Some(i) != fan && is(&r.jobs[i].conclusion, "failure") && !is_infra(&r.jobs[i])).collect();
        let real = verdict.get(&r.id) == Some(&"real");
        for (i, j) in r.jobs.iter().enumerate() {
            if Some(i) == fan || !matches!(j.conclusion.as_deref(), Some("success" | "failure")) {
                continue;
            }
            let k = ident(&j.name);
            if feeds.contains(&(r.path.clone(), k.clone())) {
                fed.insert(k.clone());
            }
            let e = stats.entry(k.clone()).or_insert_with(|| JobCatch { job: k, runs: 0, reds: 0, real: 0, unique: 0, minutes: 0.0 });
            e.runs += 1;
            e.minutes += job_secs(j) / 60.0;
            if work_fail.contains(&i) {
                e.reds += 1;
                if real {
                    e.real += 1;
                    if work_fail.len() == 1 {
                        e.unique += 1;
                    }
                }
            }
        }
    }
    let (mut zero, mut catchers) = (Vec::new(), Vec::new());
    for mut e in stats.into_values() {
        e.minutes = e.minutes.round();
        if e.unique > 0 {
            catchers.push(e);
        } else if e.runs >= 5 && !fed.contains(&e.job) {
            zero.push(e);
        }
    }
    zero.sort_by(|a, b| b.minutes.total_cmp(&a.minutes));
    catchers.sort_by(|a, b| b.unique.cmp(&a.unique).then(a.job.cmp(&b.job)));
    ZeroCatch { real_reds: reds.real, zero, catchers }
}

fn peak_gb(line: &str) -> Option<f64> {
    if let Some(c) = PEAK.captures(line) {
        let v: f64 = c[1].parse().ok()?;
        return Some(if c[2].to_ascii_uppercase().starts_with('M') { v / 1024.0 } else { v });
    }
    MAX_RSS.captures(line).and_then(|c| c[1].parse::<f64>().ok()).map(|kb| kb / 1024.0 / 1024.0)
}

/// (f) Runner deaths from annotations and peak memory from logs.
fn runner_deaths(s: &Snapshot) -> Deaths {
    let mut kinds: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut peaks: BTreeMap<String, Peak> = BTreeMap::new();
    let (mut total, mut minutes) = (0, 0.0);
    let runner_gb = if s.private { 7 } else { 16 };
    for j in s.runs.iter().flat_map(|r| &r.jobs) {
        let d = deaths(j);
        if !d.is_empty() {
            total += 1;
            minutes += job_secs(j) / 60.0;
        }
        for k in d {
            *kinds.entry((k, ident(&j.name))).or_default() += 1;
        }
        for gb in j.log.iter().filter_map(|l| peak_gb(text(l))) {
            let k = ident(&j.name);
            if peaks.get(&k).is_none_or(|p| gb > p.gb) {
                let hosted = j.labels.iter().any(|l| HOSTED.is_match(l));
                peaks.insert(k.clone(), Peak { job: k, gb: (gb * 100.0).round() / 100.0, minutes: round1(job_secs(j) / 60.0), runner_gb: hosted.then_some(runner_gb) });
            }
        }
    }
    let mut by_kind: Vec<Death> = kinds.into_iter().map(|((kind, job), count)| Death { kind, job, count }).collect();
    by_kind.sort_by(|a, b| b.count.cmp(&a.count).then(a.kind.cmp(&b.kind)).then(a.job.cmp(&b.job)));
    let mut peaks: Vec<Peak> = peaks.into_values().collect();
    peaks.sort_by(|a, b| b.gb.total_cmp(&a.gb));
    Deaths { total, minutes: minutes.round(), by_kind, peaks }
}

fn run_wall(r: &Run) -> Option<f64> {
    let end = r.jobs.iter().filter(|j| ran(j)).filter_map(|j| j.completed_at.as_deref()).max()?;
    Some(secs(Some(r.started_at.as_str()), Some(end)) / 60.0)
}

/// The 10 slowest green runs of each workflow: (wall minutes, index into `s.runs`).
fn slowest_green(s: &Snapshot) -> BTreeMap<&str, Vec<(f64, usize)>> {
    let mut by_wf: BTreeMap<&str, Vec<(f64, usize)>> = BTreeMap::new();
    for (i, r) in s.runs.iter().enumerate().filter(|(_, r)| is(&r.conclusion, "success")) {
        if let Some(wall) = run_wall(r) {
            by_wf.entry(&r.path).or_default().push((wall, i));
        }
    }
    for rs in by_wf.values_mut() {
        rs.sort_by(|a, b| b.0.total_cmp(&a.0));
        rs.truncate(10);
    }
    by_wf
}

/// The runs (indices into `s.runs`) whose workflow `needs` the critical path reads.
pub fn critical_runs(s: &Snapshot) -> Vec<usize> {
    slowest_green(s).into_values().flatten().map(|(_, i)| i).collect()
}

/// From the job that finished last back along `needs`, each hop the needed job
/// that finished last, with the seconds that job sat queued: from its last
/// needed job finishing (the run starting, for a root) to its own start.
fn completion_path(r: &Run) -> Vec<(&Job, f64)> {
    let live: HashMap<u64, &Job> = r.jobs.iter().filter(|j| ran(j)).map(|j| (j.id, j)).collect();
    let Some(mut cur) = live.values().copied().max_by(|a, b| a.completed_at.cmp(&b.completed_at).then(a.id.cmp(&b.id))) else {
        return Vec::new();
    };
    let mut path: Vec<(&Job, f64)> = Vec::new();
    loop {
        let needed: Vec<&Job> = cur.needs.iter().filter_map(|id| live.get(id).copied()).collect();
        let ready = needed.iter().filter_map(|n| ts(n.completed_at.as_deref())).max().or_else(|| ts(Some(r.started_at.as_str())));
        let queued = match (ready, ts(cur.started_at.as_deref())) {
            (Some(ready), Some(start)) => ((start - ready).num_milliseconds() as f64 / 1000.0).max(0.0),
            _ => 0.0,
        };
        path.push((cur, queued));
        let last = needed.into_iter().max_by(|a, b| a.completed_at.cmp(&b.completed_at).then(a.id.cmp(&b.id)));
        match last {
            Some(prev) if path.iter().all(|(j, _)| j.id != prev.id) => cur = prev,
            _ => break,
        }
    }
    path.reverse();
    path
}

/// (h) Over the 10 slowest green runs per workflow, the most common completion
/// path, its queue time apart from its run time, and the last job on it that
/// ran a minute or more: the one that sets the wall time.
fn critical_path(s: &Snapshot) -> Vec<Critical> {
    let mut out = Vec::new();
    for (wf, rs) in slowest_green(s) {
        let mut walls: Vec<f64> = rs.iter().map(|(w, _)| *w).collect();
        let mut chains: BTreeMap<Vec<String>, Vec<Vec<(f64, f64)>>> = BTreeMap::new();
        for (_, i) in &rs {
            let path = completion_path(&s.runs[*i]);
            let names = path.iter().map(|(j, _)| ident(&j.name)).collect();
            chains.entry(names).or_default().push(path.iter().map(|(j, queued)| (job_secs(j) / 60.0, queued / 60.0)).collect());
        }
        let Some((chain, per_run)) = chains.into_iter().filter(|(c, _)| !c.is_empty()).max_by(|a, b| a.1.len().cmp(&b.1.len()).then(b.0.cmp(&a.0))) else {
            continue;
        };
        let ran_median = |i: usize| median(&mut per_run.iter().map(|p| p[i].0).collect::<Vec<f64>>());
        let wall_job = (0..chain.len()).rev().find(|&i| ran_median(i) >= 1.0).unwrap_or(chain.len() - 1);
        let mut queued: Vec<f64> = per_run.iter().map(|p| p.iter().map(|x| x.1).sum()).collect();
        out.push(Critical {
            workflow: wf.to_string(),
            runs: walls.len(),
            median_wall_minutes: round1(median(&mut walls)),
            chain_runs: per_run.len(),
            wall_job: chain[wall_job].clone(),
            wall_job_median_minutes: round1(ran_median(wall_job)),
            queue_median_minutes: round1(median(&mut queued)),
            chain,
        });
    }
    out.sort_by(|a, b| b.median_wall_minutes.total_cmp(&a.median_wall_minutes));
    out
}

fn hit_rate(msg: &str) -> Option<f64> {
    if let Some(c) = HIT_COUNT.captures(msg) {
        let (h, m): (f64, f64) = (c[1].parse().ok()?, c[2].parse().ok()?);
        if h + m > 0.0 {
            return Some(100.0 * h / (h + m));
        }
    }
    HIT_RATE.captures(msg).and_then(|c| c[1].parse().ok())
}

/// (i) Cache hit rates per job, the rates seen on timed-out jobs, and cache fullness.
fn cache_health(s: &Snapshot) -> CacheHealth {
    let mut by: BTreeMap<String, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
    let mut timeout_minutes = 0.0;
    for j in s.runs.iter().flat_map(|r| &r.jobs) {
        let msgs = j.annotations.iter().map(|a| a.message.as_str()).chain(j.log.iter().map(|l| text(l)));
        let Some(rate) = msgs.filter_map(hit_rate).next() else { continue };
        let e = by.entry(ident(&j.name)).or_default();
        e.0.push(rate);
        if deaths(j).contains(&"timeout") {
            e.1.push(rate.round());
            timeout_minutes += job_secs(j) / 60.0;
        }
    }
    let mut jobs: Vec<CacheRate> = by
        .into_iter()
        .map(|(job, (mut rates, timeouts_at))| CacheRate {
            job,
            samples: rates.len(),
            min: rates.iter().copied().fold(f64::INFINITY, f64::min).round(),
            median: median(&mut rates).round(),
            timeouts_at,
        })
        .collect();
    jobs.sort_by(|a, b| b.timeouts_at.len().cmp(&a.timeouts_at.len()).then(a.median.total_cmp(&b.median)));
    CacheHealth { used_bytes: s.cache.used_bytes, limit_bytes: s.cache.limit_bytes, jobs, timeout_minutes: timeout_minutes.round() }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Read;

    /// 39 real Richards-LLC/cassy runs from Dec 1-3, 2026, trimmed to what the
    /// detectors read: every red main push and its fix, recent greens, PR
    /// gates, runner deaths, retested trees and the memory-peak jobs.
    pub(crate) fn cassy() -> Snapshot {
        let gz: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ci_audit/cassy-2026-12-01-to-03.json.gz"));
        let mut text = String::new();
        flate2::read::GzDecoder::new(gz).read_to_string(&mut text).expect("gunzip fixture");
        serde_json::from_str(&text).expect("parse fixture")
    }

    fn jobs<T>(items: &[T], name: impl Fn(&T) -> &str) -> Vec<&str> {
        items.iter().map(name).collect()
    }

    #[test]
    fn duplicate_builds_count_jobs_compiling_one_push() {
        let b = analyze(&cassy()).duplicate_builds;
        assert_eq!((b.pushes, b.max_jobs, b.median_jobs, b.extra_minutes), (15, 6, 5.0, 179.0));
    }

    #[test]
    fn duplicate_tests_find_retested_trees_and_saturated_selection() {
        let t = analyze(&cassy()).duplicate_tests;
        assert_eq!((t.retested, t.extra_minutes), (2, 35.0));
        assert_eq!(t.by_events.get("push+workflow_dispatch"), Some(&2));
        assert_eq!((t.tests_selected.iter().max().copied(), t.tests_known), (Some(14263), 14333));
    }

    #[test]
    fn vacuous_gate_is_the_pr_gate_that_defers_its_work() {
        let g = analyze(&cassy()).vacuous_gates;
        let pr = &g[0];
        assert_eq!((pr.job.as_str(), pr.event.as_str(), pr.passes, pr.vacuous), ("Fast Validation", "pull_request", 4, 4));
        assert_eq!((pr.jobs_skipped, pr.jobs_gated), (17, 19));
        assert!(pr.evidence.is_some(), "the deferral log line is the evidence");
    }

    #[test]
    fn false_greens_include_macos_check_erroring_while_green() {
        let f = analyze(&cassy()).false_greens;
        let mac = f.iter().find(|g| g.job == "macOS Check").expect("macOS Check is a false green");
        assert_eq!((mac.with_errors, mac.sampled), (2, 2));
        assert_eq!(f.len(), 3);
    }

    #[test]
    fn zero_catch_names_jobs_that_never_alone_caught_a_real_break() {
        let z = analyze(&cassy()).zero_catch;
        assert_eq!(z.real_reds, 5);
        let zero = jobs(&z.zero, |j| j.job.as_str());
        for job in ["macOS Check", "Clippy (advisory, compiles only — no test suite)", "Fast Validation — doctests"] {
            assert!(zero.contains(&job), "{job} caught nothing alone: {zero:?}");
        }
        assert_eq!(jobs(&z.catchers, |j| j.job.as_str()), ["Fast Validation — Commander journeys */2", "Fast Validation — suite shard */3"]);
    }

    #[test]
    fn runner_deaths_and_memory_peaks() {
        let d = analyze(&cassy()).runner_deaths;
        assert_eq!((d.total, d.minutes), (10, 195.0));
        let kinds: HashSet<&str> = d.by_kind.iter().map(|k| k.kind).collect();
        assert_eq!(kinds, HashSet::from(["exit 143/137", "lost runner", "timeout"]));
        let peaks: Vec<(f64, Option<u32>)> = d.peaks.iter().map(|p| (p.gb, p.runner_gb)).collect();
        assert_eq!(peaks, [(15.1, None), (13.21, Some(16))]);
    }

    #[test]
    fn default_branch_reds_split_real_stale_and_infra() {
        let r = analyze(&cassy()).default_branch_reds;
        assert_eq!((r.total, r.real, r.stale_test, r.infra, r.unresolved), (13, 5, 5, 2, 1));
        let verdict = |id: u64| r.runs.iter().find(|x| x.run_id == id).map(|x| x.verdict);
        for id in [46732174984, 46733436411, 46734348363, 46737129254, 46959649068] {
            assert_eq!(verdict(id), Some("stale test"), "run {id}");
        }
        for id in [46746615909, 46766735904, 46933146451] {
            assert_eq!(verdict(id), Some("real"), "run {id}");
        }
        for id in [46551313506, 46554776400] {
            assert_eq!(verdict(id), Some("infra"), "run {id}");
        }
    }

    #[test]
    fn critical_path_names_the_shard_that_sets_the_wall() {
        let s = cassy();
        let c = analyze(&s).critical_path;
        let lane = c.iter().find(|x| x.workflow.ends_with("/lane.yml")).expect("lane.yml");
        let full = c.iter().find(|x| x.workflow.ends_with("/full-validation.yml")).expect("full-validation.yml");
        assert_eq!(full.wall_job, "Fast Validation — suite shard */3");
        // Run 46683084748: four impact shards need only the impact build and queued behind other work
        // for the self-hosted runner. Not the 5-minute build, and not a chain of shards: shard 3/4 ends
        // the run, 59 minutes queued for 7 minutes of running.
        let run = s.runs.iter().find(|r| r.id == 46683084748).expect("recorded queued-shard run");
        let path = completion_path(run);
        let ids: Vec<u64> = path.iter().map(|(j, _)| j.id).collect();
        assert_eq!(ids, [142769554220, 142773627016, 142816546678], "classify, impact build, shard 3/4");
        assert_eq!((path[2].1 / 60.0).round(), 59.0);
        assert_eq!((lane.wall_job.as_str(), lane.wall_job_median_minutes, lane.queue_median_minutes), ("Scoped Validation — impact tests */4", 6.8, 117.8));
    }

    #[test]
    fn cache_health_reports_a_full_cache_and_cold_timeouts() {
        let c = analyze(&cassy()).cache;
        assert!(c.used_bytes * 100 >= c.limit_bytes * 98, "cache 98% full");
        let preflight = c.jobs.iter().find(|j| j.job == "Fast Validation — preflight (no test suite)").expect("preflight rates");
        assert_eq!(preflight.timeouts_at, [7.0]);
        assert_eq!(c.timeout_minutes, 36.0);
    }
}
