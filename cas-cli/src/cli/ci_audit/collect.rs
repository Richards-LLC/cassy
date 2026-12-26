//! Read-only collector: GitHub Actions history through `gh api` into a [`Snapshot`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use crate::bounded_process::Command;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, bail};
use chrono::{Duration, NaiveDate};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::detect::{self, Heur};
use super::needs;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Snapshot {
    pub repo: String,
    pub since: String,
    pub until: String,
    pub default_branch: String,
    pub private: bool,
    pub runs: Vec<Run>,
    #[serde(default)]
    pub cache: CacheUsage,
    #[serde(default)]
    pub fixes: Vec<Fix>,
    /// The owner's GitHub plan, such as `free`; absent when not readable.
    #[serde(default)]
    pub plan: Option<String>,
    /// First-parent commits that reached the default branch in the window.
    #[serde(default)]
    pub landed_changes: Option<usize>,
    /// What the default branch requires; `None` in snapshots saved before it was read.
    #[serde(default)]
    pub required: Option<Required>,
    /// The same commits one by one; `None` when they or the pull requests
    /// behind them were not read.
    #[serde(default)]
    pub landings: Option<Vec<Landing>>,
    /// Every result of the required checks on each landed head, each direct
    /// push and the head of each run whose label comes from an optional job. A commit GitHub
    /// could not answer for is absent.
    #[serde(default)]
    pub head_checks: BTreeMap<String, Vec<HeadCheck>>,
    /// Every run GitHub listed as queued, whatever its age; `None` when not read.
    #[serde(default)]
    pub queued: Option<Queued>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Queued {
    pub read_at: String,
    pub runs: Vec<QueuedRun>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct QueuedRun {
    pub id: u64,
    pub path: String,
    pub branch: Option<String>,
    /// When the current attempt was queued; a re-run keeps its first creation time.
    pub queued_at: String,
}

/// One commit on the default branch's own line.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
pub struct Landing {
    pub commit: String,
    /// The pull request's head, or a direct merge's second parent.
    pub head: Option<String>,
    pub pr: Option<u64>,
    /// When the pull request merged, or when GitHub created the first run of
    /// the direct push, seconds after it. The commit date is no substitute: a
    /// merge can wait locally for its checks.
    pub landed_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Required {
    pub checks: Vec<RequiredCheck>,
    /// Sources GitHub refused to show, so `checks` may be incomplete.
    #[serde(default)]
    pub unreadable: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct RequiredCheck {
    pub context: String,
    /// The only GitHub App whose result counts, when the rule names one.
    #[serde(default)]
    pub app: Option<u64>,
}

impl RequiredCheck {
    /// A reusable workflow's caller prefixes the gate: `Full lane / Fast Validation`.
    pub fn names(&self, job: &str) -> bool {
        job.strip_suffix(self.context.as_str()).is_some_and(|caller| caller.is_empty() || caller.ends_with(" / "))
    }

    pub fn accepts(&self, check: &HeadCheck) -> bool {
        self.names(&check.name) && (self.app.is_none() || self.app == check.app)
    }
}

/// One check run, or one commit status (which names no app).
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct HeadCheck {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub app: Option<u64>,
    /// `None` while it has not finished.
    pub conclusion: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub completed_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Run {
    pub id: u64,
    pub name: String,
    pub path: String,
    pub event: String,
    pub branch: Option<String>,
    pub sha: String,
    pub tree: Option<String>,
    pub conclusion: Option<String>,
    pub created_at: String,
    pub started_at: String,
    pub jobs: Vec<Job>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub conclusion: Option<String>,
    /// When the job was queued: GitHub creates it once its `needs` finish.
    #[serde(default)]
    pub created_at: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    /// Ids of the jobs this one lists in `needs`; empty when not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<u64>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub annotations: Vec<Annotation>,
    /// Interesting log lines, each `<UTC second>Z <text>` (stamp may be empty).
    #[serde(default)]
    pub log: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Step {
    pub name: String,
    pub conclusion: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Annotation {
    pub level: String,
    pub message: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Default)]
pub struct CacheUsage {
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

/// The commit that turned one red default-branch job green again.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Fix {
    pub run_id: u64,
    pub job: String,
    /// Name of the first failing step.
    pub step: Option<String>,
    pub error: Option<String>,
    pub file: Option<String>,
    pub green_sha: Option<String>,
    pub commit: Option<String>,
    #[serde(default)]
    pub commit_files: Vec<String>,
    #[serde(default)]
    pub changed: Vec<String>,
    #[serde(default)]
    pub range_files: Vec<String>,
}

struct Gh {
    repo: String,
    calls: AtomicUsize,
    /// Calls left before the audit would cut into [`RESERVE`]; unbounded
    /// until the quota is read.
    allowance: AtomicUsize,
}

/// One `gh api` read, a job log included.
const GH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Core calls an audit leaves on the shared hourly quota for merges and CI reads.
const RESERVE: usize = 1000;

impl Gh {
    fn run(&self, args: &[&str]) -> anyhow::Result<Option<String>> {
        Ok(self.answer(args)?.ok())
    }

    /// GitHub's answer, or the text of its refusal.
    fn answer(&self, args: &[&str]) -> anyhow::Result<Result<String, String>> {
        let mut last = String::new();
        for _ in 0..3 {
            if self.allowance.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_err() {
                bail!(
                    "stopped after {} GitHub API calls: Cassy keeps {RESERVE} of the hourly quota for merges and CI. Shorten --days or rerun after the reset",
                    self.calls()
                );
            }
            let mut command = Command::new(crate::github_repo::gh_binary());
            command.arg("api").args(args);
            let out = crate::gh_budget::output(&mut command, GH_TIMEOUT).context("run `gh api` (install GitHub CLI and `gh auth login`)")?;
            if let Some(refusal) = crate::gh_budget::local_refusal(&out) {
                bail!("{refusal}");
            }
            self.calls.fetch_add(1, Ordering::Relaxed);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            if out.status.success() {
                return Ok(Ok(stdout));
            }
            last = format!("{}{}", String::from_utf8_lossy(&out.stderr), stdout);
            if last.contains("unknown flag") || last.contains("Not Found") || last.contains("HTTP 404") || last.contains("HTTP 410") {
                break;
            }
        }
        Ok(Err(last))
    }

    fn json(&self, path: &str) -> anyhow::Result<Option<Value>> {
        Ok(match self.run(&[path])? {
            Some(text) => serde_json::from_str(&text).ok(),
            None => None,
        })
    }

    fn file(&self, path: &str, sha: &str) -> anyhow::Result<Option<String>> {
        self.run(&["-H", "Accept: application/vnd.github.raw", &format!("repos/{}/contents/{path}?ref={sha}", self.repo)])
    }

    /// Job logs; gh 2.106 refuses raw escape bytes without the flag older gh lacks.
    fn raw(&self, path: &str) -> anyhow::Result<Option<String>> {
        match self.run(&["--allow-escape-sequences", path])? {
            Some(text) => Ok(Some(text)),
            None => self.run(&[path]),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

fn par<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> anyhow::Result<R> + Sync + Send) -> anyhow::Result<Vec<R>> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(12).build()?;
    pool.install(|| items.par_iter().map(f).collect())
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\x1b|\^\[)\[[0-9;]*[A-Za-z]").expect("regex"));
static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4}-\d\d-\d\dT[\d:.]+Z) ?(.*)$").expect("regex"));
static INTEREST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(##\[error\]|error|panicked at|assert|FAIL|Traceback|File "|-->|defer|skipp|reus|nothing to|hit rate|hits|peak|resident|Starting \d+ tests|test result:|tests? (passed|run)|Ran \d+ tests|Tests:|passed|Cache (restored|not found)|exceeded|exit code)"#)
        .expect("regex")
});

/// Keep only lines a detector reads, dropping the echoed script of each `run:` step.
pub fn log_lines(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_run = false;
    for line in raw.lines() {
        let line = ANSI.replace_all(line, "");
        let line = line.trim_start_matches('\u{feff}');
        let (stamp, text) = match STAMP.captures(line) {
            Some(c) => (format!("{}Z", c[1].get(..19).unwrap_or(&c[1])), c[2].to_string()),
            None => (String::new(), line.to_string()),
        };
        if text.starts_with("##[group]Run ") {
            in_run = true;
            continue;
        }
        if text.starts_with("##[endgroup]") {
            in_run = false;
            continue;
        }
        if !in_run && INTEREST.is_match(&text) {
            let text: String = text.trim().chars().take(300).collect();
            out.push(format!("{stamp} {text}"));
            if out.len() >= 4000 {
                break;
            }
        }
    }
    out
}

/// Fetch every run created in `[since, until]` (UTC days), its jobs, the
/// annotations and logs the detectors need, cache usage, and fixes of reds.
pub fn collect(repo: &str, since: NaiveDate, until: NaiveDate) -> anyhow::Result<(Snapshot, usize)> {
    let gh = Gh { repo: repo.to_string(), calls: AtomicUsize::new(0), allowance: AtomicUsize::new(usize::MAX) };
    let meta = gh.json(&format!("repos/{repo}"))?.with_context(|| format!("cannot read repository {repo} (check `gh auth status` and the name)"))?;
    let mut raw_runs = Vec::new();
    let mut day = since;
    while day <= until {
        for page in 1..=10 {
            let d = gh
                .json(&format!("repos/{repo}/actions/runs?created={day}&per_page=100&page={page}&exclude_pull_requests=true"))?
                .context("list workflow runs")?;
            let batch = d["workflow_runs"].as_array().cloned().unwrap_or_default();
            let n = batch.len();
            raw_runs.extend(batch);
            if n < 100 {
                break;
            }
        }
        day += Duration::days(1);
    }
    let budget = remaining_calls(&gh);
    if let Some((left, reset)) = budget {
        let need = raw_runs.len() + raw_runs.len() / 3 + 300 + 2 * judged_heads(&raw_runs, meta["default_branch"].as_str());
        if left < need + RESERVE {
            bail!(
                "needs about {need} GitHub API calls for {} runs; {left} left until {reset}, and Cassy keeps {RESERVE} for merges and CI. Shorten --days or rerun after the reset",
                raw_runs.len()
            );
        }
        gh.allowance.store(left - RESERVE, Ordering::Relaxed);
    }
    let jobs = par(&raw_runs, |r| -> anyhow::Result<Vec<Value>> {
        if r["status"].as_str() != Some("completed") {
            return Ok(Vec::new());
        }
        let id = r["id"].as_u64().unwrap_or(0);
        Ok(gh
            .json(&format!("repos/{}/actions/runs/{id}/jobs?per_page=100&filter=latest", gh.repo))?
            .and_then(|d| d["jobs"].as_array().cloned())
            .unwrap_or_default())
    })?;
    let mut snap = Snapshot {
        repo: repo.to_string(),
        since: since.to_string(),
        until: until.to_string(),
        default_branch: s(&meta, "default_branch").unwrap_or_else(|| "main".into()),
        private: meta["private"].as_bool().unwrap_or(false),
        ..Snapshot::default()
    };
    for (r, jobs) in raw_runs.iter().zip(jobs) {
        snap.runs.push(Run {
            id: r["id"].as_u64().unwrap_or(0),
            name: s(r, "name").unwrap_or_default(),
            path: s(r, "path").unwrap_or_default(),
            event: s(r, "event").unwrap_or_default(),
            branch: s(r, "head_branch"),
            sha: s(r, "head_sha").unwrap_or_default(),
            tree: r.get("head_commit").and_then(|c| s(c, "tree_id")),
            conclusion: s(r, "conclusion"),
            created_at: s(r, "created_at").unwrap_or_default(),
            started_at: s(r, "run_started_at").or_else(|| s(r, "created_at")).unwrap_or_default(),
            jobs: jobs
                .iter()
                .map(|j| Job {
                    id: j["id"].as_u64().unwrap_or(0),
                    name: s(j, "name").unwrap_or_default(),
                    conclusion: s(j, "conclusion"),
                    created_at: s(j, "created_at"),
                    started_at: s(j, "started_at"),
                    completed_at: s(j, "completed_at"),
                    labels: j["labels"].as_array().map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                    steps: j["steps"]
                        .as_array()
                        .map(|st| {
                            st.iter()
                                .map(|x| Step {
                                    name: s(x, "name").unwrap_or_default(),
                                    conclusion: s(x, "conclusion"),
                                    started_at: s(x, "started_at"),
                                    completed_at: s(x, "completed_at"),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    ..Job::default()
                })
                .collect(),
        });
    }
    let owner = if meta["owner"]["type"].as_str() == Some("Organization") { "orgs" } else { "users" };
    let account = gh.json(&format!("{owner}/{}", repo.split('/').next().unwrap_or(repo)))?;
    snap.plan = account.and_then(|a| s(&a["plan"], "name"));
    let landed = landed_changes(&gh, &snap.default_branch, since, until)?;
    snap.landed_changes = landed.as_ref().map(Vec::len);
    if let Some(landed) = landed {
        snap.landings = merged_pulls(&gh, &snap.default_branch, since)?.map(|pulls| landings(&landed, &pulls, &snap));
    }
    snap.queued = queued_runs(&gh)?;
    fetch_required(&gh, &mut snap)?;
    fetch_needs(&gh, &mut snap)?;
    annotate(&gh, &mut snap)?;
    fetch_logs(&gh, &mut snap)?;
    let usage = gh.json(&format!("repos/{repo}/actions/cache/usage"))?.unwrap_or_default();
    let limit = gh.json(&format!("repos/{repo}/actions/cache/storage-limit"))?.unwrap_or_default();
    snap.cache = CacheUsage {
        used_bytes: usage["active_caches_size_in_bytes"].as_u64().unwrap_or(0),
        limit_bytes: limit["max_cache_size_gb"].as_u64().unwrap_or(10) * 1024 * 1024 * 1024,
    };
    snap.fixes = find_fixes(&gh, &snap)?;
    let calls = gh.calls();
    Ok((snap, calls))
}

/// Read apart from the window, which a run stuck for weeks falls out of.
/// Unknown when a page is unreadable.
fn queued_runs(gh: &Gh) -> anyhow::Result<Option<Queued>> {
    let mut queued = Queued { read_at: chrono::Utc::now().to_rfc3339(), runs: Vec::new() };
    for page in 1..=10 {
        let got = gh.json(&format!("repos/{}/actions/runs?status=queued&per_page=100&page={page}", gh.repo))?;
        let Some(batch) = got.as_ref().and_then(|d| d["workflow_runs"].as_array()) else { return Ok(None) };
        queued.runs.extend(batch.iter().map(|r| QueuedRun {
            id: r["id"].as_u64().unwrap_or(0),
            path: s(r, "path").unwrap_or_default(),
            branch: s(r, "head_branch"),
            queued_at: s(r, "run_started_at").or_else(|| s(r, "created_at")).unwrap_or_default(),
        }));
        if batch.len() < 100 {
            break;
        }
    }
    Ok(Some(queued))
}

/// Unknown when a page is unreadable or the window lies over 5,000 commits back.
fn landed_changes(gh: &Gh, branch: &str, since: NaiveDate, until: NaiveDate) -> anyhow::Result<Option<Vec<Value>>> {
    let mut commits = Vec::new();
    for page in 1..=50 {
        let got = gh.json(&format!("repos/{}/commits?sha={branch}&since={since}T00:00:00Z&per_page=100&page={page}", gh.repo))?;
        let Some(batch) = got.as_ref().and_then(Value::as_array) else { return Ok(None) };
        commits.extend(batch.iter().cloned());
        if batch.len() < 100 {
            return Ok(Some(first_parents_until(&commits, until)));
        }
    }
    Ok(None)
}

/// Commits on the branch's own line, from its head back, dated by `until`'s end (UTC).
fn first_parents_until(commits: &[Value], until: NaiveDate) -> Vec<Value> {
    let by_sha: HashMap<&str, &Value> = commits.iter().filter_map(|c| Some((c["sha"].as_str()?, c))).collect();
    std::iter::successors(commits.first(), |c| by_sha.get(c["parents"][0]["sha"].as_str()?).copied())
        .filter(|c| c["commit"]["committer"]["date"].as_str().is_some_and(|date| date.get(..10).unwrap_or(date) <= until.to_string().as_str()))
        .cloned()
        .collect()
}

/// Pull requests merged into the branch and updated since the window opened;
/// unknown when a page is unreadable or over 1,000 were updated.
fn merged_pulls(gh: &Gh, branch: &str, since: NaiveDate) -> anyhow::Result<Option<Vec<Value>>> {
    let (base, since) = (urlencoding::encode(branch), since.to_string());
    let mut pulls = Vec::new();
    for page in 1..=10 {
        let path = format!("repos/{}/pulls?state=closed&base={base}&sort=updated&direction=desc&per_page=100&page={page}", gh.repo);
        let Some(Value::Array(batch)) = gh.json(&path)? else { return Ok(None) };
        let last = batch.len() < 100 || batch.last().and_then(|p| p["updated_at"].as_str()).is_some_and(|at| at < since.as_str());
        pulls.extend(batch.into_iter().filter(|p| p["merged_at"].is_string()));
        if last {
            return Ok(Some(pulls));
        }
    }
    Ok(None)
}

fn landings(commits: &[Value], pulls: &[Value], snap: &Snapshot) -> Vec<Landing> {
    let by_commit: HashMap<&str, &Value> = pulls.iter().filter_map(|p| Some((p["merge_commit_sha"].as_str()?, p))).collect();
    let h = Heur::new(snap);
    let mut pushed: HashMap<&str, &str> = HashMap::new();
    for r in snap.runs.iter().filter(|r| h.is_default_push(r)) {
        let at = pushed.entry(&r.sha).or_insert(&r.created_at);
        *at = (*at).min(&r.created_at);
    }
    let landing = |c: &Value| {
        let commit = s(c, "sha").unwrap_or_default();
        match by_commit.get(commit.as_str()) {
            Some(p) => Landing { head: s(&p["head"], "sha"), pr: p["number"].as_u64(), landed_at: s(p, "merged_at"), commit },
            None => Landing { head: s(&c["parents"][1], "sha"), pr: None, landed_at: pushed.get(commit.as_str()).map(|at| at.to_string()), commit },
        }
    };
    commits.iter().map(landing).collect()
}

fn remaining_calls(gh: &Gh) -> Option<(usize, String)> {
    let v = gh.json("rate_limit").ok()??;
    let core = &v["resources"]["core"];
    let left = core["remaining"].as_u64()? as usize;
    let reset = crate::cli::release_report::eastern_time(chrono::DateTime::from_timestamp(core["reset"].as_i64()?, 0)?);
    Some((left, reset))
}

/// Commits whose runs are not green, and each push to the default branch with
/// the head it merged: each may cost a check-run and a status read.
fn judged_heads(raw_runs: &[Value], default_branch: Option<&str>) -> usize {
    let landed = |r: &Value| r["event"].as_str() == Some("push") && r["head_branch"].as_str() == default_branch;
    let red = |r: &Value| matches!(r["conclusion"].as_str(), Some("failure" | "cancelled"));
    let judged = raw_runs.iter().flat_map(|r| [(r, false, red(r) || landed(r)), (r, true, landed(r))]);
    judged.filter_map(|(r, merged_head, read)| read.then_some((r["head_sha"].as_str()?, merged_head))).collect::<HashSet<_>>().len()
}

/// The checks the default branch's rules and classic protection require, then
/// what each reported on every landed commit and every commit whose run label an
/// optional job set.
fn fetch_required(gh: &Gh, snap: &mut Snapshot) -> anyhow::Result<()> {
    let branch = urlencoding::encode(&snap.default_branch).into_owned();
    let mut required = Required::default();
    for (source, path, parse) in [
        ("branch rules", format!("repos/{}/rules/branches/{branch}?per_page=100", gh.repo), ruleset_checks as fn(&Value) -> Option<Vec<RequiredCheck>>),
        ("classic protection", format!("repos/{}/branches/{branch}/protection/required_status_checks", gh.repo), classic_checks),
    ] {
        let found = match gh.answer(&[&path])? {
            Ok(text) => serde_json::from_str(&text).ok().and_then(|v| parse(&v)),
            Err(refusal) => requires_nothing(&refusal).then(Vec::new),
        };
        match found {
            Some(checks) => {
                for check in checks {
                    if !required.checks.contains(&check) {
                        required.checks.push(check);
                    }
                }
            }
            None => required.unreadable.push(source.to_string()),
        }
    }
    if !required.checks.is_empty() && required.unreadable.is_empty() {
        let mislabelled = snap.runs.iter().filter(|r| !detect::label_jobs(r, &required.checks).is_empty()).map(|r| r.sha.as_str());
        let landed = snap.landings.iter().flatten().flat_map(|l| l.head.as_deref().into_iter().chain(l.pr.is_none().then_some(l.commit.as_str())));
        let heads: BTreeSet<&str> = mislabelled.chain(landed).collect();
        let heads: Vec<&str> = heads.into_iter().collect();
        let got = par(&heads, |sha| head_checks(gh, sha, &required.checks))?;
        snap.head_checks = heads.into_iter().map(str::to_string).zip(got).filter_map(|(sha, checks)| Some((sha, checks?))).collect();
    }
    snap.required = Some(required);
    Ok(())
}

/// GitHub's definitive refusals: the branch has no protection, requires no
/// checks, or sits on a plan without protection. Any other refusal is unknown.
fn requires_nothing(refusal: &str) -> bool {
    let text = refusal.to_ascii_lowercase();
    text.contains("branch not protected")
        || text.contains("required status checks not enabled")
        || (text.contains("upgrade to github") && text.contains("make this repository public"))
}

fn required_check(v: &Value, app: &str) -> Option<RequiredCheck> {
    // Classic protection writes -1 for "any app".
    Some(RequiredCheck { context: s(v, "context")?, app: v[app].as_u64() })
}

fn ruleset_checks(v: &Value) -> Option<Vec<RequiredCheck>> {
    let mut out = Vec::new();
    for rule in v.as_array()?.iter().filter(|rule| rule["type"].as_str() == Some("required_status_checks")) {
        for check in rule["parameters"]["required_status_checks"].as_array()? {
            out.push(required_check(check, "integration_id")?);
        }
    }
    Some(out)
}

fn classic_checks(v: &Value) -> Option<Vec<RequiredCheck>> {
    v["checks"].as_array()?.iter().map(|check| required_check(check, "app_id")).collect()
}

/// Every attempt, not only the latest; `None` when GitHub did not show them all.
fn head_checks(gh: &Gh, sha: &str, required: &[RequiredCheck]) -> anyhow::Result<Option<Vec<HeadCheck>>> {
    let mut out = Vec::new();
    for (path, name) in [("check-runs?filter=all&", "name"), ("statuses?", "context")] {
        let mut page = 1;
        loop {
            let Some(d) = gh.json(&format!("repos/{}/commits/{sha}/{path}per_page=100&page={page}", gh.repo))? else { return Ok(None) };
            let Some(batch) = d.get("check_runs").unwrap_or(&d).as_array() else { return Ok(None) };
            out.extend(batch.iter().filter_map(|c| {
                let name = s(c, name).filter(|name| required.iter().any(|r| r.names(name)))?;
                let conclusion = s(c, "conclusion").or_else(|| s(c, "state").filter(|state| state != "pending"));
                // A status is an event: its one time is its start and, unless pending, its end.
                let created = s(c, "created_at");
                Some(HeadCheck {
                    id: c["id"].as_u64().unwrap_or(0),
                    name,
                    app: c["app"]["id"].as_u64(),
                    started_at: s(c, "started_at").or_else(|| created.clone()),
                    completed_at: s(c, "completed_at").or(created.filter(|_| conclusion.is_some())),
                    conclusion,
                })
            }));
            if batch.len() < 100 {
                break;
            }
            page += 1;
        }
    }
    Ok(Some(out))
}

fn fetch_needs(gh: &Gh, snap: &mut Snapshot) -> anyhow::Result<()> {
    let picked = detect::critical_runs(snap);
    let got = par(&picked, |&ri| -> anyhow::Result<Vec<Vec<u64>>> {
        let r = &snap.runs[ri];
        let path = r.path.split('@').next().unwrap_or(&r.path);
        Ok(needs::resolve(path, &r.jobs, &|p| gh.file(p, &r.sha).ok().flatten()))
    })?;
    for (ri, per_job) in picked.into_iter().zip(got) {
        for (j, n) in snap.runs[ri].jobs.iter_mut().zip(per_job) {
            j.needs = n;
        }
    }
    Ok(())
}

/// Annotations of every failed, cancelled or timed-out job that ran or waited
/// out GitHub's 24-hour queue limit, plus the 12 newest successes over a
/// minute per job identity (false greens, cache rates).
fn annotate(gh: &Gh, snap: &mut Snapshot) -> anyhow::Result<()> {
    let mut want: Vec<(usize, usize)> = Vec::new();
    let mut per_ident: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    for (ri, r) in snap.runs.iter().enumerate() {
        for (ji, j) in r.jobs.iter().enumerate() {
            let dur = detect::job_secs(j);
            match j.conclusion.as_deref() {
                Some("failure" | "timed_out" | "cancelled") if (!j.steps.is_empty() && dur > 0.0) || dur >= 23.0 * 3600.0 => want.push((ri, ji)),
                Some("success") if dur > 60.0 => per_ident.entry(detect::ident(&j.name)).or_default().push((ri, ji)),
                _ => {}
            }
        }
    }
    for mut list in per_ident.into_values() {
        list.sort_by(|a, b| snap.runs[b.0].jobs[b.1].completed_at.cmp(&snap.runs[a.0].jobs[a.1].completed_at));
        want.extend(list.into_iter().take(12));
    }
    let got = par(&want, |&(ri, ji)| -> anyhow::Result<Vec<Annotation>> {
        let id = snap.runs[ri].jobs[ji].id;
        let v = gh.json(&format!("repos/{}/check-runs/{id}/annotations?per_page=100", gh.repo))?;
        Ok(v.and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|a| Annotation {
                level: s(a, "annotation_level").unwrap_or_default(),
                message: s(a, "message").unwrap_or_default().chars().take(400).collect(),
            })
            .collect())
    })?;
    for ((ri, ji), a) in want.into_iter().zip(got) {
        snap.runs[ri].jobs[ji].annotations = a;
    }
    Ok(())
}

fn fetch_logs(gh: &Gh, snap: &mut Snapshot) -> anyhow::Result<()> {
    let h = Heur::new(snap);
    let mut want: Vec<(usize, usize)> = Vec::new();
    let mut seen_gate: HashSet<(String, String)> = HashSet::new();
    let mut heavy: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    for (ri, r) in snap.runs.iter().enumerate() {
        let fan = detect::fan_in(r);
        if h.is_default_push(r) && r.conclusion.as_deref() == Some("failure") {
            for (ji, j) in r.jobs.iter().enumerate() {
                if j.conclusion.as_deref() == Some("failure") && Some(ji) != fan {
                    want.push((ri, ji));
                }
            }
        }
        if let Some(f) = fan
            && detect::gate_candidate(r, f)
            && seen_gate.insert((detect::ident(&r.jobs[f].name), r.event.clone()))
        {
            want.push((ri, f));
        }
        for (ji, j) in r.jobs.iter().enumerate() {
            if j.conclusion.as_deref() == Some("success") {
                heavy.entry(detect::ident(&j.name)).or_default().push((ri, ji));
            }
        }
    }
    // Peak memory: for each job that ever ran 5+ minutes, its slowest success
    // of each day and its newest success (step names may hide the heavy work).
    let runs = &snap.runs;
    let job = |&(ri, ji): &(usize, usize)| &runs[ri].jobs[ji];
    for list in heavy.into_values() {
        if !list.iter().any(|k| detect::job_secs(job(k)) >= 300.0) {
            continue;
        }
        let mut days: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for k in &list {
            let day = job(k).completed_at.as_deref().unwrap_or("").chars().take(10).collect::<String>();
            if days.get(&day).is_none_or(|d| detect::job_secs(job(k)) > detect::job_secs(job(d))) {
                days.insert(day, *k);
            }
        }
        want.extend(days.into_values());
        want.extend(list.iter().copied().max_by(|a, b| job(a).completed_at.cmp(&job(b).completed_at)));
    }
    let mut greens: Vec<usize> =
        (0..snap.runs.len()).filter(|&ri| h.is_default_push(&snap.runs[ri]) && snap.runs[ri].conclusion.as_deref() == Some("success")).collect();
    greens.sort_by(|a, b| snap.runs[*b].created_at.cmp(&snap.runs[*a].created_at));
    for ri in greens.into_iter().take(5) {
        for (ji, j) in snap.runs[ri].jobs.iter().enumerate() {
            if j.conclusion.as_deref() == Some("success") && !detect::test_steps(j).is_empty() {
                want.push((ri, ji));
            }
        }
    }
    want.sort_unstable();
    want.dedup();
    let got = par(&want, |&(ri, ji)| -> anyhow::Result<Vec<String>> {
        let id = snap.runs[ri].jobs[ji].id;
        Ok(gh.raw(&format!("repos/{}/actions/jobs/{id}/logs", gh.repo))?.map(|t| log_lines(&t)).unwrap_or_default())
    })?;
    for ((ri, ji), l) in want.into_iter().zip(got) {
        snap.runs[ri].jobs[ji].log = l;
    }
    Ok(())
}

/// For each failed job of a red default-branch push, the next green run of
/// the same workflow and the commit in between that touched the failing file.
fn find_fixes(gh: &Gh, snap: &Snapshot) -> anyhow::Result<Vec<Fix>> {
    let h = Heur::new(snap);
    let mut dflt: Vec<&Run> = snap.runs.iter().filter(|r| h.is_default_push(r)).collect();
    dflt.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let mut todo = Vec::new();
    for r in &dflt {
        if r.conclusion.as_deref() != Some("failure") {
            continue;
        }
        let fan = detect::fan_in(r);
        for (ji, j) in r.jobs.iter().enumerate() {
            if j.conclusion.as_deref() != Some("failure") || Some(ji) == fan || detect::is_infra(j) {
                continue;
            }
            let id = detect::ident(&j.name);
            let green = dflt.iter().find(|g| {
                g.created_at > r.created_at
                    && g.path == r.path
                    && g.jobs.iter().any(|x| detect::ident(&x.name) == id && x.conclusion.as_deref() == Some("success"))
            });
            todo.push((*r, j, green.map(|g| g.sha.clone())));
        }
    }
    par(&todo, |(r, j, green)| -> anyhow::Result<Fix> {
        let (error, file) = detect::first_error(j);
        let step = j.steps.iter().find(|s| s.conclusion.as_deref() == Some("failure")).map(|s| s.name.clone());
        let mut fix = Fix { run_id: r.id, job: j.name.clone(), step, error, file: file.clone(), green_sha: green.clone(), ..Fix::default() };
        let Some(green) = green else { return Ok(fix) };
        let cmp = gh.json(&format!("repos/{}/compare/{}...{green}", gh.repo, r.sha))?.unwrap_or_default();
        let files: Vec<String> = cmp["files"].as_array().map(|f| f.iter().filter_map(|x| s(x, "filename")).collect()).unwrap_or_default();
        let shas: Vec<String> = cmp["commits"].as_array().map(|c| c.iter().filter_map(|x| s(x, "sha")).collect()).unwrap_or_default();
        fix.range_files = files.clone();
        let hit = file.as_deref().and_then(|p| files.iter().find(|f| *f == p || f.ends_with(&format!("/{p}")) || p.ends_with(&format!("/{f}"))));
        if let Some(hit) = hit {
            let touching = gh.json(&format!("repos/{}/commits?sha={green}&path={hit}&per_page=100", gh.repo))?.unwrap_or_default();
            let oldest = touching.as_array().into_iter().flatten().filter_map(|c| s(c, "sha")).filter(|c| shas.contains(c)).last();
            if let Some(sha) = oldest {
                let c = gh.json(&format!("repos/{}/commits/{sha}", gh.repo))?.unwrap_or_default();
                let cfiles = c["files"].as_array().cloned().unwrap_or_default();
                fix.commit = Some(sha);
                fix.commit_files = cfiles.iter().filter_map(|f| s(f, "filename")).collect();
                fix.changed = cfiles
                    .iter()
                    .filter_map(|f| s(f, "patch"))
                    .flat_map(|p| p.lines().map(str::to_string).collect::<Vec<_>>())
                    .filter(|l| (l.starts_with('+') || l.starts_with('-')) && !l.starts_with("+++") && !l.starts_with("---"))
                    .map(|l| l[1..].trim().chars().take(200).collect::<String>())
                    .filter(|l| !l.is_empty())
                    .take(200)
                    .collect();
            }
        }
        Ok(fix)
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn landed_changes_follow_first_parents_and_stop_at_the_window_end() {
        let commit = |sha: &str, day: u32, parents: &[&str]| {
            let parents: Vec<_> = parents.iter().map(|p| serde_json::json!({"sha": p})).collect();
            serde_json::json!({"sha": sha, "parents": parents, "commit": {"committer": {"date": format!("2026-12-{day}T10:00:00Z")}}})
        };
        let commits =
            [commit("late", 17, &["merge"]), commit("merge", 16, &["direct", "lane2"]), commit("lane2", 16, &["lane1"]), commit("lane1", 16, &["direct"]), commit("direct", 16, &["older"])];
        assert_eq!(first_parents_until(&commits, NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()).len(), 2, "the merge and the direct commit");
    }

    /// Rules and classic protection are both read; a refusal that does not say
    /// "nothing is required" leaves the required checks unknown, never zero.
    #[test]
    fn required_checks_come_from_rules_and_classic_protection_or_are_unknown() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let script = r#"#!/bin/sh
case "$2" in
  */rules/branches/*) cat 'DIR/rules' ;;
  */protection/*) cat 'DIR/classic'; grep -q '"message"' 'DIR/classic' && exit 1; exit 0 ;;
  */jobs*) echo '{"jobs":[{"id":1,"name":"Archive","conclusion":"cancelled"},{"id":2,"name":"Full lane / Gate","conclusion":"success"}]}' ;;
  */commits/abc/check-runs*) echo '{"check_runs":[{"id":2,"name":"Full lane / Gate","app":{"id":9},"conclusion":"success","started_at":"S","completed_at":"E"},{"id":1,"name":"Archive","app":{"id":9},"conclusion":"cancelled"}]}' ;;
  */commits/abc/status*) echo '[{"id":4,"context":"Deploy","state":"success","created_at":"B"},{"id":3,"context":"Deploy","state":"pending","created_at":"A"}]' ;;
  */commits/def/*|*/commits/merge/*) echo '[]' ;;
  */commits?sha=*) cat 'DIR/commits' ;;
  */pulls?*) echo '[{"number":5,"merged_at":"2026-12-08T09:00:00Z","merge_commit_sha":"squash","head":{"sha":"def"}},{"number":4,"merged_at":null,"merge_commit_sha":"merge"}]' ;;
  *actions/runs*status=queued*) echo '{"workflow_runs":[{"id":5,"path":"ci.yml","head_branch":"main","created_at":"2026-08-01T00:00:00Z","run_started_at":"2026-09-13T09:03:52Z"}]}' ;;
  *actions/runs*) echo '{"workflow_runs":[{"id":7,"status":"completed","conclusion":"cancelled","head_sha":"abc"},{"id":8,"status":"completed","conclusion":"success","event":"push","head_branch":"main","head_sha":"merge","created_at":"2026-12-08T10:00:03Z"},{"id":9,"status":"completed","conclusion":"success","event":"push","head_branch":"main","head_sha":"merge","created_at":"2026-12-08T10:00:02Z"}]}' ;;
  repos/*) echo '{"default_branch":"main"}' ;;
  *) echo '{}' ;;
esac
"#;
        crate::test_paths::warm_stub(&path("gh"), &script.replace("DIR", &dir.path().display().to_string()));
        env.set(crate::github_issue_attach::GH_BIN_ENV, path("gh"));
        let commit = |sha: &str, parents: &[&str]| {
            let parents: Vec<_> = parents.iter().map(|p| serde_json::json!({"sha": p})).collect();
            serde_json::json!({"sha": sha, "parents": parents, "commit": {"committer": {"date": "2026-12-08T08:00:00Z"}}})
        };
        let commits = [commit("merge", &["squash", "abc"]), commit("squash", &["direct"]), commit("direct", &["older"])];
        std::fs::write(path("commits"), serde_json::json!(commits).to_string()).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let read = |rules: &str, classic: &str| {
            std::fs::write(path("rules"), rules).unwrap();
            std::fs::write(path("classic"), classic).unwrap();
            collect("o/r", day, day).unwrap().0
        };
        let rules = r#"[{"type":"deletion"},{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"Gate","integration_id":9}]}}]"#;

        let snap = read(rules, r#"{"checks":[{"context":"Deploy","app_id":-1}]}"#);
        let queued = snap.queued.expect("the queue is read apart from the window").runs;
        assert_eq!((queued.len(), queued[0].id, queued[0].queued_at.as_str()), (1, 5, "2026-09-13T09:03:52Z"));
        let required = snap.required.unwrap();
        assert_eq!(required.checks, [
            RequiredCheck { context: "Gate".into(), app: Some(9) },
            RequiredCheck { context: "Deploy".into(), app: None },
        ]);
        assert!(required.unreadable.is_empty());
        let heads: Vec<_> = snap.head_checks["abc"]
            .iter()
            .map(|c| (c.name.as_str(), c.app, c.conclusion.as_deref(), c.started_at.as_deref(), c.completed_at.as_deref()))
            .collect();
        assert_eq!(heads, [
            ("Full lane / Gate", Some(9), Some("success"), Some("S"), Some("E")),
            ("Deploy", None, Some("success"), Some("B"), Some("B")),
            ("Deploy", None, None, Some("A"), None),
        ]);
        let landing = |commit: &str, head: Option<&str>, pr, at: Option<&str>| Landing {
            commit: commit.into(),
            head: head.map(Into::into),
            pr,
            landed_at: at.map(Into::into),
        };
        assert_eq!(snap.landings.unwrap(), [
            landing("merge", Some("abc"), None, Some("2026-12-08T10:00:02Z")),
            landing("squash", Some("def"), Some(5), Some("2026-12-08T09:00:00Z")),
            landing("direct", None, None, None),
        ]);
        assert_eq!(snap.head_checks.keys().collect::<Vec<_>>(), ["abc", "def", "merge"], "nobody could read `direct`");

        for (classic, unreadable) in [
            (r#"{"message":"Branch not protected"}"#, &[][..]),
            (r#"{"message":"Resource not accessible by personal access token"}"#, &["classic protection"][..]),
        ] {
            assert_eq!(read(rules, classic).required.unwrap().unreadable, unreadable, "{classic}");
        }
        assert_eq!(read("{}", r#"{"message":"Not Found"}"#).required.unwrap().unreadable, ["branch rules", "classic protection"]);
    }
}
