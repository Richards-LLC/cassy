//! Permanent timing marks for session launch, binary update and reload
//! (cas-01d5), kept on this machine and read by `cas timings`.
//!
//! One JSON line per mark in `~/.cas/timings.jsonl`: when it happened, the
//! kind of run, the run's id and the mark's name. A run id is a session name
//! or an update id; no prompt text, path or secret is ever written. Any
//! process may add a mark, so a phase that crosses processes (the hub spawns
//! a daemon, the daemon starts a harness, the harness lists tools) is just the
//! gap between two marks. The file is bounded: when it passes `MAX_BYTES` the
//! oldest marks are dropped.
//!
//! Each kind has one ordered chain. Its first mark is the run's origin and
//! every later mark names the phase it ends, so a phase is the time since the
//! latest earlier mark. Marks outside the chain (`Kind::milestones`) are reported as
//! seconds since the origin.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

const FILE: &str = "timings.jsonl";
const MAX_BYTES: u64 = 96 * 1024;
const KEEP_MARKS: usize = 600;
const WINDOW_RUNS: usize = 20;
const OUTLIER_FACTOR: f64 = 2.0;
const OUTLIER_MIN_RUNS: usize = 3;
const LISTED_WAIT: Duration = Duration::from_secs(600);

/// Names the update parent hands its post-swap child, so both write one run.
pub const UPDATE_RUN_ENV: &str = "CAS_TIMINGS_UPDATE_RUN";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Launch,
    /// The operator's wait for one Commander launch (cas-64fb9): a second
    /// reading of a launch run's marks, from the click to the dialog closing.
    Dialog,
    Update,
    Reload,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Launch, Kind::Dialog, Kind::Update, Kind::Reload];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Launch => "launch",
            Kind::Dialog => "dialog",
            Kind::Update => "update",
            Kind::Reload => "reload",
        }
    }

    /// The kind its marks are written under: a dialog is read from launch runs.
    fn stored(self) -> &'static str {
        match self {
            Kind::Dialog => Kind::Launch.as_str(),
            other => other.as_str(),
        }
    }

    /// The ordered marks of a run: the origin, then each phase by the mark that
    /// ends it. `harness_boot` starts the supervisor's CLI, `daemon_up` is the
    /// session listed in the hub's metadata, `download_install` is one updater
    /// call, `first_exec` is the new binary's first run (macOS first-run check
    /// included) and `daemon_reload` is the running sessions' daemons re-executing.
    pub fn chain(self) -> &'static [&'static str] {
        match self {
            Kind::Launch => &[
                "accepted", "resolve_target", "probe_profiles", "probe_environment", "spawn",
                "harness_boot", "daemon_up", "mcp_ready", "session_hooks", "first_prompt",
            ],
            Kind::Dialog => &["click", "accepted", "spawn", "listed", "dialog_closed"],
            Kind::Update => &[
                "started", "release_check", "download_install", "macos_identity", "first_exec",
                "hub_reload", "daemon_reload", "project_refresh",
            ],
            Kind::Reload => &["requested", "daemon_reexec", "mcp_reload"],
        }
    }

    /// Marks off the chain, reported as seconds since the origin. `listed` is
    /// the first sessions listing that holds the launched session, as the hub
    /// sent it; the dialog's own close is timed by `Kind::Dialog`.
    pub fn milestones(self) -> &'static [&'static str] {
        match self {
            Kind::Launch => &["listed"],
            Kind::Dialog | Kind::Update | Kind::Reload => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    /// Milliseconds since the Unix epoch.
    pub t: i64,
    pub k: String,
    pub r: String,
    pub m: String,
    /// Version of the binary that wrote the mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<String>,
}

impl Mark {
    pub fn now(kind: Kind, run: &str, name: &str) -> Self {
        Self::at(kind, run, name, chrono::Utc::now().timestamp_millis())
    }

    pub fn at(kind: Kind, run: &str, name: &str, t: i64) -> Self {
        Self {
            t,
            k: kind.as_str().into(),
            r: run.into(),
            m: name.into(),
            v: Some(cas_types::CAS_VERSION.into()),
        }
    }
}

fn global_path() -> Option<PathBuf> {
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    dirs::home_dir().map(|home| home.join(".cas").join(FILE))
}

/// Append one mark, dropping the oldest when the file passes its bound.
pub fn append(path: &Path, mark: &Mark) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new().create(true).append(true).open(path.with_extension("lock"))?;
    lock.lock_exclusive()?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", serde_json::to_string(mark).map_err(io::Error::other)?)?;
    if file.metadata()?.len() > MAX_BYTES {
        let marks = read(path);
        let keep = marks.len().saturating_sub(KEEP_MARKS);
        let text: String = marks[keep..]
            .iter()
            .filter_map(|mark| serde_json::to_string(mark).ok())
            .map(|line| line + "\n")
            .collect();
        let staged = path.with_extension("tmp");
        fs::write(&staged, text)?;
        fs::rename(&staged, path)?;
    }
    Ok(())
}

/// This machine's marks, oldest first.
pub fn recorded() -> Vec<Mark> {
    global_path().map(|path| read(&path)).unwrap_or_default()
}

/// Every readable mark, oldest first. A damaged line is skipped.
pub fn read(path: &Path) -> Vec<Mark> {
    let mut text = String::new();
    let _ = fs::File::open(path).and_then(|file| file.take(4 * MAX_BYTES).read_to_string(&mut text));
    let mut marks: Vec<Mark> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    marks.sort_by_key(|mark| mark.t);
    marks
}

/// Record a mark on this machine. Best effort: timing never breaks the work it times.
pub fn mark(kind: Kind, run: &str, name: &str) {
    mark_as(kind, run, name, cas_types::CAS_VERSION);
}

/// A mark stamped with the version of the build the run is about, not the writer's.
pub fn mark_as(kind: Kind, run: &str, name: &str, version: &str) {
    if let Some(path) = global_path() {
        let _ = append(&path, &Mark { v: Some(version.to_owned()), ..Mark::now(kind, run, name) });
    }
}

/// Record a launch mark once per session. `harness_boot` opens the run; the
/// marks after it only join a run that is open and lack that mark, so a
/// session this build never saw start, or one that long since finished
/// starting, adds nothing.
pub fn launch_mark(session: &str, name: &str) {
    if let Some(path) = global_path() {
        launch_mark_at(&path, session, name);
    }
}

fn launch_mark_at(path: &Path, session: &str, name: &str) {
    let marks = read(path);
    let mine = |mark: &&Mark| mark.k == Kind::Launch.as_str() && mark.r == session;
    let open = marks.iter().filter(mine).any(|mark| mark.m == "harness_boot");
    let done = marks.iter().filter(mine).any(|mark| mark.m == name);
    if !done && (open || name == "harness_boot") {
        let _ = append(path, &Mark::now(Kind::Launch, session, name));
    }
}

/// A launch mark from a process that runs as a factory supervisor (the MCP
/// server, a hook); any other process adds nothing.
pub fn supervisor_launch_mark(name: &str) {
    if std::env::var("CAS_AGENT_ROLE").as_deref() == Ok("supervisor")
        && let Ok(session) = std::env::var("CAS_FACTORY_SESSION")
    {
        launch_mark(&session, name);
    }
}

/// Marks a supervisor launch phase when dropped, so every way out of a hook counts.
pub struct SupervisorMarkOnDrop(pub &'static str);

impl Drop for SupervisorMarkOnDrop {
    fn drop(&mut self) {
        supervisor_launch_mark(self.0);
    }
}

/// Marks gathered before their run has a name, written once it has one.
pub struct Trace {
    kind: Kind,
    path: Option<PathBuf>,
    run: Option<String>,
    held: Vec<Mark>,
}

impl Trace {
    pub fn new(kind: Kind) -> Self {
        Self { kind, path: global_path(), run: None, held: Vec::new() }
    }

    #[cfg(test)]
    fn at_path(kind: Kind, path: PathBuf) -> Self {
        Self { kind, path: Some(path), run: None, held: Vec::new() }
    }

    pub fn mark(&mut self, name: &str) {
        match (&self.run, &self.path) {
            (Some(run), Some(path)) => {
                let _ = append(path, &Mark::now(self.kind, run, name));
            }
            (None, _) => self.held.push(Mark::now(self.kind, "", name)),
            _ => {}
        }
    }

    /// Name the run and write every mark held so far.
    pub fn bind(&mut self, run: &str) {
        self.run = Some(run.to_owned());
        for held in std::mem::take(&mut self.held) {
            if let Some(path) = &self.path {
                let _ = append(path, &Mark { r: run.to_owned(), ..held });
            }
        }
    }
}

static AWAITING_LISTED: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

/// The hub accepted a launch: note when the first listing holds this session.
pub fn expect_listed(session: &str) {
    if let Ok(mut waiting) = AWAITING_LISTED.lock() {
        waiting.retain(|(_, at)| at.elapsed() < LISTED_WAIT);
        waiting.push((session.to_owned(), Instant::now()));
    }
}

/// A listing went out: the first one that holds a launched session is its `listed` mark.
pub fn note_listed<'a>(listed: impl Iterator<Item = &'a str>) {
    let Ok(mut waiting) = AWAITING_LISTED.lock() else { return };
    if waiting.is_empty() {
        return;
    }
    for name in listed {
        if let Some(index) = waiting.iter().position(|(session, _)| session == name) {
            let (session, _) = waiting.remove(index);
            mark(Kind::Launch, &session, "listed");
        }
    }
}

/// The longest wait a browser may report: the hub's own bound on a launch listing.
const MAX_REPORTED_MS: u32 = 600_000;

/// What one Commander browser measured for a launch on its own clock, in
/// milliseconds from the click (cas-64fb9).
#[derive(Debug, Clone, Copy)]
pub struct DialogTimes {
    /// Until the hub's answer to the launch arrived.
    pub click_to_accepted_ms: u32,
    /// Until the dialog closed.
    pub click_to_close_ms: u32,
}

impl DialogTimes {
    pub fn in_bounds(&self) -> bool {
        self.click_to_accepted_ms.max(self.click_to_close_ms) <= MAX_REPORTED_MS
    }
}

/// Place a browser's click and dialog close on this machine's clock for a
/// launch this hub started; whether the report was taken. The browser's two
/// durations are exact and the dialog closed `click_to_close_ms` after the
/// click; only where the click sits on this clock is inferred. The answer
/// reached the browser after it left the hub (`spawn`) and the dialog closed
/// after the hub sent the listing (`listed`), so the click is no earlier than
/// either allows, and no later than the hub accepting it. A session this hub
/// never launched, or one already reported, takes nothing.
pub fn dialog_report(session: &str, times: DialogTimes) -> bool {
    global_path().is_some_and(|path| dialog_report_at(&path, session, times))
}

fn dialog_report_at(path: &Path, session: &str, times: DialogTimes) -> bool {
    let marks = read(path);
    let at = |name: &str| {
        marks.iter().find(|mark| mark.k == Kind::Launch.as_str() && mark.r == session && mark.m == name).map(|mark| mark.t)
    };
    let (Some(accepted), Some(spawn), None) = (at("accepted"), at("spawn"), at("click")) else { return false };
    let (answered, closing) = (i64::from(times.click_to_accepted_ms), i64::from(times.click_to_close_ms));
    let after_answer = spawn - answered;
    let click = at("listed").map_or(after_answer, |listed| after_answer.max(listed - closing)).min(accepted);
    let closed = click + closing;
    [("click", click), ("dialog_closed", closed)]
        .into_iter()
        .all(|(name, t)| append(path, &Mark::at(Kind::Launch, session, name, t)).is_ok())
}

static UPDATE: Mutex<Option<Trace>> = Mutex::new(None);

/// The old process starts an update. Nothing is written until the binary
/// really swaps, so a check that finds nothing leaves no run.
pub fn update_begin() {
    let mut trace = Trace::new(Kind::Update);
    trace.mark("started");
    if let Ok(mut update) = UPDATE.lock() {
        *update = Some(trace);
    }
}

pub fn update_mark(name: &str) {
    if let Ok(mut update) = UPDATE.lock()
        && let Some(trace) = update.as_mut()
    {
        trace.mark(name);
    }
}

/// The binary swapped: name the run and write what was gathered.
pub fn update_commit() {
    if let Ok(mut update) = UPDATE.lock()
        && let Some(trace) = update.as_mut()
    {
        trace.bind(&format!("update-{}", chrono::Utc::now().timestamp_millis()));
    }
}

/// The run the old process committed, handed to the child it spawns.
pub fn update_run() -> Option<String> {
    UPDATE.lock().ok()?.as_ref()?.run.clone()
}

/// The post-swap child joins the run its parent committed.
pub fn update_adopt() {
    let Some(run) = std::env::var(UPDATE_RUN_ENV).ok().filter(|run| !run.is_empty()) else { return };
    let mut trace = Trace::new(Kind::Update);
    trace.bind(&run);
    if let Ok(mut update) = UPDATE.lock() {
        *update = Some(trace);
    }
}

/// While held, the operator is answering a prompt. The wait is no phase: when
/// it ends, the marks gathered so far slide past it.
pub struct UpdateWait(Instant);

impl UpdateWait {
    pub fn begin() -> Self {
        Self(Instant::now())
    }
}

impl Drop for UpdateWait {
    fn drop(&mut self) {
        if let Ok(mut update) = UPDATE.lock()
            && let Some(trace) = update.as_mut()
        {
            let waited = i64::try_from(self.0.elapsed().as_millis()).unwrap_or(0);
            for held in &mut trace.held {
                held.t += waited;
            }
        }
    }
}

/// Reload Cassy brought a supervisor's MCP server up on the new build. The
/// request time is the daemon's own record of when the command arrived.
pub fn reload_observed(session: &str, requested_ms: i64) {
    reload_served(&format!("{session}-{requested_ms}"), requested_ms, cas_types::CAS_VERSION);
}

fn reload_served(run: &str, requested_ms: i64, version: &str) {
    if let Some(path) = global_path() {
        for (name, t) in [("requested", requested_ms), ("mcp_reload", chrono::Utc::now().timestamp_millis())] {
            let _ = append(&path, &Mark { v: Some(version.to_owned()), ..Mark::at(Kind::Reload, run, name, t) });
        }
    }
}

static AUTO_RELOAD: Mutex<Option<i64>> = Mutex::new(None);

/// The MCP front saw its binary replaced and starts bringing up the new backend.
pub fn auto_reload_noticed() {
    if let Ok(mut noticed) = AUTO_RELOAD.lock() {
        *noticed = Some(chrono::Utc::now().timestamp_millis());
    }
}

/// The new backend of that front is serving, on `version`.
pub fn auto_reload_served(version: &str) {
    let noticed = AUTO_RELOAD.lock().ok().and_then(|mut noticed| noticed.take());
    if let Some(requested_ms) = noticed {
        reload_served(&format!("front-{}-{requested_ms}", std::process::id()), requested_ms, version);
    }
}

/// One run's phases and milestones, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct RunTimes {
    pub run: String,
    pub phases: Vec<(String, f64)>,
    pub milestones: Vec<(String, f64)>,
    /// Origin to the chain's last mark; set only when the run reached it.
    pub total: Option<f64>,
}

/// Every run of `kind`, oldest first. A run keeps the first time of each mark.
pub fn runs(kind: Kind, marks: &[Mark]) -> Vec<RunTimes> {
    let mut by_run: BTreeMap<&str, BTreeMap<&str, i64>> = BTreeMap::new();
    for mark in marks.iter().filter(|mark| mark.k == kind.stored()) {
        let first = by_run.entry(&mark.r).or_default().entry(&mark.m).or_insert(mark.t);
        *first = (*first).min(mark.t);
    }
    let mut runs: Vec<(i64, RunTimes)> = by_run
        .into_iter()
        .filter_map(|(run, times)| run_times(kind, run, &times))
        .collect();
    runs.sort_by_key(|(origin, _)| *origin);
    runs.into_iter().map(|(_, run)| run).collect()
}

fn run_times(kind: Kind, run: &str, times: &BTreeMap<&str, i64>) -> Option<(i64, RunTimes)> {
    let chain = kind.chain();
    // Only a Commander launch has a dialog to time; the browser's click starts it.
    if kind == Kind::Dialog && !times.contains_key("click") {
        return None;
    }
    let present: Vec<(&str, i64)> = chain.iter().filter_map(|name| Some((*name, *times.get(name)?))).collect();
    let (&(_, origin), rest) = present.split_first()?;
    let mut latest = origin;
    let mut phases = Vec::new();
    for &(name, at) in rest {
        phases.push((name.to_owned(), (at - latest).max(0) as f64 / 1000.0));
        latest = latest.max(at);
    }
    let milestones = kind
        .milestones()
        .iter()
        .filter_map(|name| Some((name.to_string(), (*times.get(name)? - origin).max(0) as f64 / 1000.0)))
        .collect();
    let complete = present.last().map(|(name, _)| *name) == chain.last().copied();
    let total = (complete && !phases.is_empty()).then(|| (latest - origin) as f64 / 1000.0);
    Some((origin, RunTimes { run: run.to_owned(), phases, milestones, total }))
}

/// One phase across the recent runs of a machine.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseStat {
    pub name: String,
    pub median: f64,
    pub last: f64,
    /// The latest run took more than twice the median.
    pub outlier: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub runs: usize,
    pub phases: Vec<PhaseStat>,
    pub milestones: Vec<PhaseStat>,
    pub total: Option<PhaseStat>,
    /// The phase with the largest median.
    pub slowest: Option<String>,
}

pub fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    match sorted.len() {
        0 => 0.0,
        n if n % 2 == 1 => sorted[n / 2],
        n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0,
    }
}

fn stat(name: &str, values: &[f64]) -> Option<PhaseStat> {
    let last = *values.last()?;
    let median = median(values);
    let outlier = values.len() >= OUTLIER_MIN_RUNS
        && last > OUTLIER_FACTOR * median;
    Some(PhaseStat { name: name.to_owned(), median, last, outlier })
}

/// Medians, outliers and the slowest phase over the newest `WINDOW_RUNS` runs
/// (oldest first in, so the last value of a phase is its latest).
pub fn summarize(kind: Kind, runs: &[RunTimes]) -> Summary {
    let runs = &runs[runs.len().saturating_sub(WINDOW_RUNS)..];
    let column = |names: &[&str], pick: fn(&RunTimes) -> &Vec<(String, f64)>| -> Vec<PhaseStat> {
        names
            .iter()
            .filter_map(|name| {
                let values: Vec<f64> = runs
                    .iter()
                    .filter_map(|run| pick(run).iter().find(|(phase, _)| phase == name).map(|(_, secs)| *secs))
                    .collect();
                stat(name, &values)
            })
            .collect()
    };
    let phases = column(&kind.chain()[1..], |run| &run.phases);
    let totals: Vec<f64> = runs.iter().filter_map(|run| run.total).collect();
    let slowest = phases
        .iter()
        .fold(None::<&PhaseStat>, |best, phase| match best {
            Some(best) if best.median >= phase.median => Some(best),
            _ => Some(phase),
        })
        .map(|phase| phase.name.clone());
    Summary {
        runs: runs.len(),
        milestones: column(kind.milestones(), |run| &run.milestones),
        total: stat("total", &totals),
        phases,
        slowest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(run: &str, steps: &[(&str, i64)]) -> Vec<Mark> {
        steps.iter().map(|(name, t)| Mark::at(Kind::Launch, run, name, *t)).collect()
    }

    #[test]
    fn a_launch_recorded_across_processes_reads_back_as_phases_and_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);

        let mut hub = Trace::at_path(Kind::Launch, path.clone());
        hub.mark("accepted");
        hub.mark("resolve_target");
        hub.bind("swift-fox");
        hub.mark("spawn");
        launch_mark_at(&path, "swift-fox", "mcp_ready");
        let early = read(&path);
        assert_eq!(early.iter().filter(|mark| mark.m == "mcp_ready").count(), 0, "a run with no daemon is not open");
        launch_mark_at(&path, "swift-fox", "harness_boot");
        launch_mark_at(&path, "swift-fox", "harness_boot");
        launch_mark_at(&path, "swift-fox", "mcp_ready");
        let written = read(&path);
        assert_eq!(written.iter().filter(|mark| mark.m == "harness_boot").count(), 1, "a mark is recorded once");
        assert!(written.iter().all(|mark| mark.r == "swift-fox" && mark.k == "launch"));

        let found = runs(Kind::Launch, &marks("r", &[
            ("accepted", 10_000), ("resolve_target", 12_000), ("spawn", 20_000), ("harness_boot", 21_500),
            ("listed", 24_000), ("daemon_up", 21_000), ("mcp_ready", 22_000),
        ]));
        let run = &found[0];
        let phase = |name: &str| run.phases.iter().find(|(phase, _)| phase == name).map(|(_, secs)| *secs);
        assert_eq!(phase("resolve_target"), Some(2.0));
        assert_eq!(phase("spawn"), Some(8.0), "phases skip marks that were not recorded");
        assert_eq!(phase("harness_boot"), Some(1.5));
        assert_eq!(phase("daemon_up"), Some(0.0), "an earlier arrival adds nothing after a later one");
        assert_eq!(phase("mcp_ready"), Some(0.5));
        assert_eq!(run.milestones, vec![("listed".to_owned(), 14.0)]);
        assert_eq!(run.total, None, "a run that never reached first_prompt has no total");

        for index in 0..2_000 {
            append(&path, &Mark::at(Kind::Reload, &format!("run-{index}"), "requested", index)).unwrap();
        }
        assert!(fs::metadata(&path).unwrap().len() <= MAX_BYTES + 200);
        assert!(read(&path).iter().any(|mark| mark.r == "run-1999"), "the newest marks survive");
    }

    #[test]
    fn a_browser_report_places_the_click_and_the_close_around_a_launch_the_hub_started_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let report = |accepted, closed| DialogTimes { click_to_accepted_ms: accepted, click_to_close_ms: closed };
        let launched = |session: &str, steps: [i64; 3]| {
            for (name, t) in ["accepted", "spawn", "listed"].into_iter().zip(steps) {
                append(&path, &Mark::at(Kind::Launch, session, name, t)).unwrap();
            }
        };
        assert!(!dialog_report_at(&path, "swift-fox", report(900, 9_000)), "a session this hub never launched takes nothing");
        launched("swift-fox", [10_000, 13_000, 20_000]);
        launched("quiet-owl", [100_000, 103_000, 104_000]);
        launched("old-build", [200_000, 203_000, 204_000]);
        // The answer took 2 s to reach the browser, and its listing came 0.1 s before the dialog closed.
        launched("late-fox", [310_000, 313_000, 315_100]);

        assert!(dialog_report_at(&path, "swift-fox", report(4_000, 12_000)));
        assert!(!dialog_report_at(&path, "swift-fox", report(1, 2)), "a launch is reported once");
        assert!(dialog_report_at(&path, "quiet-owl", report(50, 8_000)));
        assert!(dialog_report_at(&path, "late-fox", report(6_000, 6_200)));
        assert!(!report(1, MAX_REPORTED_MS + 1).in_bounds() && report(MAX_REPORTED_MS, 0).in_bounds());

        let dialogs = runs(Kind::Dialog, &read(&path));
        fn phases(run: &RunTimes) -> Vec<(&str, f64)> {
            run.phases.iter().map(|(name, secs)| (name.as_str(), *secs)).collect()
        }
        assert_eq!(dialogs.iter().map(|run| run.run.as_str()).collect::<Vec<_>>(), ["swift-fox", "quiet-owl", "late-fox"], "a launch nobody reported has no dialog");
        // The answer left at spawn (13 s) after 4 s of waiting, so the click was at 9 s; the close came 12 s after it.
        assert_eq!(phases(&dialogs[0]), [("accepted", 1.0), ("spawn", 3.0), ("listed", 7.0), ("dialog_closed", 1.0)]);
        assert_eq!(dialogs[0].total, Some(12.0));
        // A browser that measured less than the hub spent cannot click after the hub accepted.
        assert_eq!(phases(&dialogs[1])[0], ("accepted", 0.0));
        // The browser waited 6.2 s whatever the answer's delay, and the dialog cannot close before the listing it waited for.
        assert_eq!(phases(&dialogs[2]), [("accepted", 1.1), ("spawn", 3.0), ("listed", 2.1), ("dialog_closed", 0.0)]);
        assert_eq!(dialogs[2].total, Some(6.2));
    }

    #[test]
    fn medians_outliers_and_the_slowest_phase_come_from_the_recent_runs() {
        let launch = |at: i64, resolve: i64, spawn: i64| {
            marks(&format!("s{at}"), &[
                ("accepted", at), ("resolve_target", at + resolve), ("probe_profiles", at + resolve + 1_000),
                ("probe_environment", at + resolve + 2_000), ("spawn", at + resolve + 2_000 + spawn),
                ("harness_boot", at + resolve + 3_000 + spawn), ("daemon_up", at + resolve + 4_000 + spawn),
                ("mcp_ready", at + resolve + 5_000 + spawn), ("session_hooks", at + resolve + 6_000 + spawn),
                ("first_prompt", at + resolve + 7_000 + spawn),
            ])
        };
        let all: Vec<Mark> = [launch(0, 3_000, 2_000), launch(100_000, 5_000, 2_000), launch(200_000, 4_000, 2_000),
            launch(300_000, 4_000, 9_000)].concat();
        let summary = summarize(Kind::Launch, &runs(Kind::Launch, &all));

        let stat = |name: &str| summary.phases.iter().find(|phase| phase.name == name).unwrap();
        assert_eq!(summary.runs, 4);
        assert_eq!((stat("resolve_target").median, stat("resolve_target").outlier), (4.0, false));
        assert_eq!((stat("spawn").median, stat("spawn").last, stat("spawn").outlier), (2.0, 9.0, true));
        assert!(!stat("probe_profiles").outlier, "a steady phase is not flagged");
        assert_eq!(summary.slowest.as_deref(), Some("resolve_target"));
        assert_eq!(summary.total.as_ref().map(|total| (total.median, total.last)), Some((13.5, 20.0)));

        let few = summarize(Kind::Launch, &runs(Kind::Launch, &all[..20]));
        assert!(few.phases.iter().all(|phase| !phase.outlier), "two runs have no median to exceed");
        assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), 2.5);
        assert!(super::stat("x", &[0.01, 0.01, 0.04]).unwrap().outlier, "four times the median is flagged however small");
    }
}
