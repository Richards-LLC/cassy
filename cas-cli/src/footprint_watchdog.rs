//! The machine's footprint watchdog. One factory daemon per machine holds its
//! lock and, each minute, samples what Cassy's own processes cost: processes
//! started, CPU seconds, files written under `.cas` trees, GitHub core requests
//! left, and orphans (processes whose Cassy parent has exited). A metric over
//! its [`crate::footprint_budget`] for [`OVER_BUDGET_FOR`] raises one operator
//! notice and a `cas doctor` warning; recovery clears both.
//!
//! Spawns and writes are counted where Cassy makes them ([`note_spawn`],
//! [`note_write`]). A process that has counted for a minute publishes its
//! totals at most once a minute; short-lived processes never do and show up as
//! their parent's new children instead.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::footprint_budget::{
    CPU_SECS_PER_MIN, GH_CORE_REMAINING_FLOOR, ORPHANS, OVER_BUDGET_FOR, SPAWNS_PER_MIN,
    WRITES_PER_MIN,
};
use crate::gh_budget::CoreBudget;

const SAMPLE_EVERY: Duration = Duration::from_secs(60);
const PUBLISH_EVERY_SECS: u64 = 60;
/// A metric that recovers and goes over again alerts at most this often.
const ALERT_COOLDOWN_SECS: u64 = 3600;
/// A sample older than this means no daemon on the machine is sampling.
const STALE_AFTER_SECS: u64 = 300;
const DESCENDANTS_KEPT: usize = 4096;
const ANCESTRY_DEPTH: usize = 64;

static SPAWNS: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
static PUBLISHED_AT: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn footprint_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".cas").join("footprint"))
}

#[cfg(test)]
thread_local! {
    /// This thread's spawns and writes, which parallel tests cannot disturb.
    static THREAD_COUNTS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

pub(crate) fn note_spawn() {
    SPAWNS.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    THREAD_COUNTS.with(|counts| counts.set((counts.get().0 + 1, counts.get().1)));
    publish();
}

pub(crate) fn note_write() {
    WRITES.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    THREAD_COUNTS.with(|counts| counts.set((counts.get().0, counts.get().1 + 1)));
    publish();
}

fn publish() {
    if cfg!(test) {
        return;
    }
    let now = now_secs();
    let last = PUBLISHED_AT.load(Ordering::Relaxed);
    if last == 0 {
        let _ = PUBLISHED_AT.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
        return;
    }
    if now < last + PUBLISH_EVERY_SECS
        || PUBLISHED_AT
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let Some(dir) = footprint_dir().map(|dir| dir.join("proc")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let totals = format!(
        "{} {}",
        SPAWNS.load(Ordering::Relaxed),
        WRITES.load(Ordering::Relaxed)
    );
    let _ = std::fs::write(dir.join(std::process::id().to_string()), totals);
}

#[derive(Debug)]
struct Process {
    ppid: u32,
    cpu_secs: f64,
    command: String,
}

fn executable(command: &str) -> &str {
    let program = command.split_whitespace().next().unwrap_or_default();
    program.rsplit('/').next().unwrap_or(program)
}

fn is_cassy(process: &Process) -> bool {
    executable(&process.command) == "cas"
}

fn label(pid: u32, process: &Process) -> String {
    let command: String = process.command.chars().take(80).collect();
    format!("`{command}` (pid {pid})")
}

/// `ps` CPU time: Linux `[dd-]hh:mm:ss`, macOS `mm:ss.cc`.
fn parse_cpu_time(value: &str) -> Option<f64> {
    let (days, clock) = match value.split_once('-') {
        Some((days, clock)) => (days.parse::<f64>().ok()?, clock),
        None => (0.0, value),
    };
    let mut seconds = 0.0;
    for part in clock.split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + seconds)
}

fn parse_ps(listing: &str) -> HashMap<u32, Process> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let ppid = fields.next()?.parse().ok()?;
            let cpu_secs = parse_cpu_time(fields.next()?)?;
            let command = fields.collect::<Vec<_>>().join(" ");
            Some((
                pid,
                Process {
                    ppid,
                    cpu_secs,
                    command,
                },
            ))
        })
        .collect()
}

fn process_table() -> Option<HashMap<u32, Process>> {
    use crate::bounded_process::{Deadline, run_command};
    let mut command = std::process::Command::new("ps");
    command.args(["-A", "-o", "pid=,ppid=,time=,args="]);
    let timeout = Duration::from_secs(10);
    let output = run_command(&mut command, Deadline::after(timeout), timeout).ok()?;
    output
        .status
        .success()
        .then(|| parse_ps(&String::from_utf8_lossy(&output.stdout)))
}

/// Published totals of live processes; a dead process's file is removed.
fn read_published(dir: &Path, table: &HashMap<u32, Process>) -> HashMap<u32, (u64, u64)> {
    let mut totals = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return totals;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if !table.contains_key(&pid) {
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let mut fields = text
            .split_whitespace()
            .map(|field| field.parse::<u64>().ok());
        if let (Some(Some(spawns)), Some(Some(writes))) = (fields.next(), fields.next()) {
            totals.insert(pid, (spawns, writes));
        }
    }
    totals
}

/// One metric over its budget in one sample.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Reading {
    pub metric: &'static str,
    pub process: String,
    pub rate: String,
    pub budget: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Episode {
    pub since: u64,
    pub process: String,
    pub rate: String,
    pub budget: String,
    pub alerted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Descendant {
    executable: String,
    cassy_parent: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct State {
    sampled_at: u64,
    #[serde(default)]
    episodes: BTreeMap<String, Episode>,
    #[serde(default)]
    last_alert: BTreeMap<String, u64>,
    #[serde(default)]
    descendants: BTreeMap<u32, Descendant>,
}

impl State {
    /// Track this sample's over-budget metrics; returns the alerts now due.
    /// A metric absent from `over` has recovered and its episode ends.
    pub(crate) fn observe(&mut self, now: u64, over: Vec<Reading>) -> Vec<(String, Episode)> {
        self.sampled_at = now;
        let over: BTreeMap<String, Reading> = over
            .into_iter()
            .map(|reading| (reading.metric.to_string(), reading))
            .collect();
        self.episodes.retain(|metric, _| over.contains_key(metric));
        let mut due = Vec::new();
        for (metric, reading) in over {
            let episode = self
                .episodes
                .entry(metric.clone())
                .or_insert_with(|| Episode {
                    since: now,
                    process: String::new(),
                    rate: String::new(),
                    budget: String::new(),
                    alerted: false,
                });
            episode.process = reading.process;
            episode.rate = reading.rate;
            episode.budget = reading.budget;
            if episode.alerted || now.saturating_sub(episode.since) < OVER_BUDGET_FOR.as_secs() {
                continue;
            }
            episode.alerted = true;
            let cooled = self
                .last_alert
                .get(&metric)
                .is_none_or(|at| now.saturating_sub(*at) >= ALERT_COOLDOWN_SECS);
            if cooled {
                self.last_alert.insert(metric.clone(), now);
                due.push((metric, episode.clone()));
            }
        }
        due
    }

    fn alerting(&self) -> impl Iterator<Item = (&String, &Episode)> {
        self.episodes.iter().filter(|(_, episode)| episode.alerted)
    }

    /// Remember Cassy's descendants and return those whose Cassy parent has
    /// exited while they live on.
    fn orphans(&mut self, table: &HashMap<u32, Process>) -> Vec<(u32, String, u32)> {
        self.descendants.retain(|pid, descendant| {
            table
                .get(pid)
                .is_some_and(|process| executable(&process.command) == descendant.executable)
        });
        for (pid, process) in table {
            if is_cassy(process) || self.descendants.contains_key(pid) {
                continue;
            }
            if self.descendants.len() >= DESCENDANTS_KEPT {
                break;
            }
            let mut parent = process.ppid;
            for _ in 0..ANCESTRY_DEPTH {
                let Some(ancestor) = table.get(&parent) else {
                    break;
                };
                if is_cassy(ancestor) {
                    let name = executable(&process.command).to_string();
                    self.descendants.insert(
                        *pid,
                        Descendant {
                            executable: name,
                            cassy_parent: parent,
                        },
                    );
                    break;
                }
                parent = ancestor.ppid;
            }
        }
        self.descendants
            .iter()
            .filter(|(_, descendant)| {
                table
                    .get(&descendant.cassy_parent)
                    .is_none_or(|parent| !is_cassy(parent))
            })
            .map(|(pid, descendant)| (*pid, descendant.executable.clone(), descendant.cassy_parent))
            .collect()
    }
}

#[derive(Debug, Default)]
struct Counts {
    cpu_secs: f64,
    spawns: u64,
    writes: u64,
    children: HashSet<u32>,
}

/// The sampling half of the watchdog, apart from its lock and thread.
pub(crate) struct Sampler {
    dir: PathBuf,
    state: State,
    previous: HashMap<u32, Counts>,
    previous_at: Option<u64>,
}

fn worst(slot: &mut Option<(f64, String)>, rate: f64, process: String) {
    if slot.as_ref().is_none_or(|(worst, _)| rate > *worst) {
        *slot = Some((rate, process));
    }
}

impl Sampler {
    pub(crate) fn new(dir: PathBuf) -> Self {
        let state = std::fs::read(dir.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            dir,
            state,
            previous: HashMap::new(),
            previous_at: None,
        }
    }

    /// One sample: a single `ps`, the published totals, at most one GitHub
    /// read through `core_budget`, and one state write.
    pub(crate) fn sample(
        &mut self,
        now: u64,
        core_budget: impl FnOnce() -> Option<CoreBudget>,
    ) -> Vec<(String, Episode)> {
        let Some(table) = process_table() else {
            return Vec::new();
        };
        let published = read_published(&self.dir.join("proc"), &table);
        let me = std::process::id();
        let minutes = self
            .previous_at
            .map(|at| now.saturating_sub(at) as f64 / 60.0)
            .filter(|minutes| *minutes > 0.0);
        let mut children: HashMap<u32, HashSet<u32>> = HashMap::new();
        for (pid, process) in &table {
            children.entry(process.ppid).or_default().insert(*pid);
        }
        let (mut spawns, mut cpu, mut writes) = (None, None, None);
        let mut current = HashMap::new();
        for (pid, process) in table.iter().filter(|(_, process)| is_cassy(process)) {
            let (spawned, written) = if *pid == me {
                (
                    SPAWNS.load(Ordering::Relaxed),
                    WRITES.load(Ordering::Relaxed),
                )
            } else {
                published.get(pid).copied().unwrap_or_default()
            };
            let counts = Counts {
                cpu_secs: process.cpu_secs,
                spawns: spawned,
                writes: written,
                children: children.remove(pid).unwrap_or_default(),
            };
            if let (Some(minutes), Some(before)) = (minutes, self.previous.get(pid)) {
                let new_children = counts.children.difference(&before.children).count() as u64;
                let started = counts
                    .spawns
                    .saturating_sub(before.spawns)
                    .max(new_children);
                worst(&mut spawns, started as f64 / minutes, label(*pid, process));
                worst(
                    &mut cpu,
                    (counts.cpu_secs - before.cpu_secs).max(0.0) / minutes,
                    label(*pid, process),
                );
                let wrote = counts.writes.saturating_sub(before.writes);
                worst(&mut writes, wrote as f64 / minutes, label(*pid, process));
            }
            current.insert(*pid, counts);
        }
        self.previous = current;
        self.previous_at = Some(now);

        let mut over = Vec::new();
        let mut check =
            |metric: &'static str, worst: Option<(f64, String)>, budget: f64, unit: &str| {
                if let Some((rate, process)) = worst.filter(|(rate, _)| *rate > budget) {
                    over.push(Reading {
                        metric,
                        process,
                        rate: format!("{rate:.0} {unit}/min"),
                        budget: format!("{budget:.0} {unit}/min"),
                    });
                }
            };
        check("process spawns", spawns, SPAWNS_PER_MIN as f64, "processes");
        check("CPU", cpu, CPU_SECS_PER_MIN, "CPU seconds");
        check("writes under .cas", writes, WRITES_PER_MIN as f64, "files");
        let orphans = self.state.orphans(&table);
        if orphans.len() as u64 > ORPHANS {
            let (pid, executable, parent) = &orphans[0];
            over.push(Reading {
                metric: "orphans",
                process: format!("`{executable}` (pid {pid}, Cassy parent pid {parent} exited)"),
                rate: format!("{} orphaned processes", orphans.len()),
                budget: format!("{ORPHANS} orphaned processes"),
            });
        }
        if let Some(core) = core_budget().filter(|core| core.remaining < GH_CORE_REMAINING_FLOOR) {
            over.push(Reading {
                metric: "GitHub core API",
                process: "the shared GitHub token".into(),
                rate: format!(
                    "{} of {} requests left, rate limited until {}",
                    core.remaining,
                    core.limit,
                    crate::gh_budget::eastern_time(core.reset)
                ),
                budget: format!("at least {GH_CORE_REMAINING_FLOOR} left"),
            });
        }
        let due = self.state.observe(now, over);
        self.save();
        due
    }

    fn save(&self) {
        let Ok(bytes) = serde_json::to_vec(&self.state) else {
            return;
        };
        let _ = std::fs::create_dir_all(&self.dir);
        let staging = self.dir.join(format!("state.json.{}", std::process::id()));
        if std::fs::write(&staging, bytes).is_ok() {
            note_write();
            let _ = std::fs::rename(&staging, self.dir.join("state.json"));
        }
    }
}

fn alert_text(metric: &str, episode: &Episode) -> String {
    format!(
        "Footprint watchdog: {} has been over its {metric} budget since {}: {} (budget {}).",
        episode.process,
        crate::gh_budget::eastern_time(episode.since),
        episode.rate,
        episode.budget
    )
}

/// Start the machine's watchdog thread. Every daemon starts one; only the
/// holder of the machine lock samples, and another daemon takes over within a
/// minute of the holder exiting.
pub(crate) fn spawn(
    cas_dir: PathBuf,
    session: String,
    shutdown: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    if cfg!(test) {
        return None;
    }
    let dir = footprint_dir()?;
    std::thread::Builder::new()
        .name("cas-footprint".into())
        .spawn(move || {
            let mut held: Option<(std::fs::File, Sampler)> = None;
            let mut next = Instant::now();
            while !shutdown.load(Ordering::Relaxed) {
                if Instant::now() >= next {
                    next = Instant::now() + SAMPLE_EVERY;
                    if held.is_none() {
                        held = claim(&dir);
                    }
                    if let Some((_, sampler)) = held.as_mut() {
                        for (metric, episode) in
                            sampler.sample(now_secs(), crate::gh_budget::read_core_budget)
                        {
                            notify(&cas_dir, &session, &metric, &episode);
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
        .map_err(|error| tracing::warn!(%error, "could not start the footprint watchdog"))
        .ok()
}

fn claim(dir: &Path) -> Option<(std::fs::File, Sampler)> {
    std::fs::create_dir_all(dir).ok()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("watchdog.lock"))
        .ok()?;
    fs2::FileExt::try_lock_exclusive(&lock).ok()?;
    Some((lock, Sampler::new(dir.to_path_buf())))
}

fn notify(cas_dir: &Path, session: &str, metric: &str, episode: &Episode) {
    let detail = alert_text(metric, episode);
    tracing::warn!(target: "cas::footprint", "{detail}");
    let recipient = crate::supervisor_notices::Recipient::operator(session);
    let occurrence = format!("{metric}:{}", episode.since);
    if let Err(error) = crate::supervisor_notices::enqueue_once(
        cas_dir,
        &recipient,
        "footprint_over_budget",
        &detail,
        &occurrence,
        None,
    ) {
        tracing::warn!(%error, "could not queue the footprint alert");
    }
}

/// `cas doctor`'s line: metrics over budget long enough to have alerted.
pub(crate) fn doctor_summary() -> (bool, String) {
    let state: Option<State> = footprint_dir()
        .and_then(|dir| std::fs::read(dir.join("state.json")).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    match state {
        None => (
            false,
            "no footprint sample on this machine yet; a factory daemon samples each minute".into(),
        ),
        Some(state) => doctor_text(&state, now_secs()),
    }
}

fn doctor_text(state: &State, now: u64) -> (bool, String) {
    let as_of = crate::gh_budget::eastern_time(state.sampled_at);
    let stale = now.saturating_sub(state.sampled_at) > STALE_AFTER_SECS;
    let mut lines: Vec<String> = state
        .alerting()
        .map(|(metric, episode)| alert_text(metric, episode))
        .collect();
    if lines.is_empty() {
        let tail = if stale {
            "; no factory daemon is sampling now"
        } else {
            ""
        };
        return (
            false,
            format!("every metric within budget as of {as_of}{tail}"),
        );
    }
    lines.insert(0, format!("over budget as of {as_of}:"));
    (true, lines.join("\n  "))
}

#[cfg(test)]
#[path = "footprint_watchdog_tests.rs"]
mod tests;
