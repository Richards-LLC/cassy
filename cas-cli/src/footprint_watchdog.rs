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
    name: String,
    label: String,
}

fn is_cassy(process: &Process) -> bool {
    process.name == "cas"
}

fn label(pid: u32, process: &Process) -> String {
    let command: String = process.label.chars().take(80).collect();
    format!("`{command}` (pid {pid})")
}

#[cfg(target_os = "linux")]
fn parse_proc_stat(raw: &str, ticks_per_second: f64) -> Option<Process> {
    let end = raw.rfind(')')?;
    let name = raw.get(raw.find('(')? + 1..end)?.to_string();
    let fields: Vec<_> = raw.get(end + 1..)?.split_whitespace().collect();
    let user = fields.get(11)?.parse::<u64>().ok()?;
    let system = fields.get(12)?.parse::<u64>().ok()?;
    Some(Process {
        ppid: fields.get(1)?.parse().ok()?,
        cpu_secs: (user as f64 + system as f64) / ticks_per_second,
        label: name.clone(),
        name,
    })
}

#[cfg(target_os = "linux")]
fn is_cassy_path(bytes: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
    path.file_name().is_some_and(|name| name == "cas")
        || path.ends_with(".cas/bin/current")
        || path.ends_with(".local/lib/cassy/hub/current")
}

#[cfg(target_os = "linux")]
fn read_linux_identity(process: &mut Process, proc_dir: &Path) {
    use std::os::unix::ffi::OsStrExt;

    if !matches!(process.name.as_str(), "cas" | "current") {
        return;
    }
    let args = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
    if process.name == "current" {
        let argv0 = args.split(|&byte| byte == 0).next().unwrap_or_default();
        if !is_cassy_path(argv0)
            && !std::fs::read_link(proc_dir.join("exe")).is_ok_and(|exe| {
                let bytes = exe.as_os_str().as_bytes();
                is_cassy_path(bytes.strip_suffix(b" (deleted)").unwrap_or(bytes))
            })
        {
            return;
        }
        process.name = "cas".into();
        process.label = process.name.clone();
    }
    let args = String::from_utf8_lossy(&args).replace('\0', " ");
    if !args.trim().is_empty() {
        process.label = args.trim_end().to_string();
    }
}

#[cfg(target_os = "linux")]
fn process_table() -> Option<HashMap<u32, Process>> {
    // SAFETY: sysconf reads a constant system property and retains no pointers.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 {
        return None;
    }
    let entries = std::fs::read_dir("/proc").ok()?;
    Some(
        entries
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                let mut process =
                    parse_proc_stat(&crate::mcp::daemon::read_pid_stat(pid)?, ticks as f64)?;
                read_linux_identity(&mut process, &entry.path());
                Some((pid, process))
            })
            .collect(),
    )
}

#[cfg(target_os = "macos")]
fn process_table() -> Option<HashMap<u32, Process>> {
    let pids = crate::factory_target_cache::macos_process_ids().ok()?;
    Some(
        pids.into_iter()
            .filter_map(|pid| {
                let pid = u32::try_from(pid).ok().filter(|pid| *pid > 0)?;
                let info = crate::mcp::daemon::read_pid_taskallinfo(pid)?;
                let name = info.pbsd.pbi_name;
                let name = if name[0] == 0 {
                    &info.pbsd.pbi_comm[..]
                } else {
                    &name[..]
                };
                let name: Vec<u8> = name
                    .iter()
                    .take_while(|byte| **byte != 0)
                    .map(|byte| *byte as u8)
                    .collect();
                let name = String::from_utf8_lossy(&name).into_owned();
                let mut label = name.clone();
                if name == "cas"
                    && let Some(args) = crate::agent_id::process_commandline(pid)
                {
                    let args = String::from_utf8_lossy(&args).replace('\0', " ");
                    if !args.trim().is_empty() {
                        label = args.trim_end().to_string();
                    }
                }
                Some((
                    pid,
                    Process {
                        ppid: info.pbsd.pbi_ppid,
                        cpu_secs: (info.ptinfo.pti_total_user as f64
                            + info.ptinfo.pti_total_system as f64)
                            / 1_000_000_000.0,
                        name,
                        label,
                    },
                ))
            })
            .collect(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_table() -> Option<HashMap<u32, Process>> {
    None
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
    github_core_known: bool,
    #[serde(default)]
    episodes: BTreeMap<String, Episode>,
    #[serde(default)]
    last_alert: BTreeMap<String, u64>,
    #[serde(default)]
    descendants: BTreeMap<u32, Descendant>,
}

impl State {
    /// Track this sample's over-budget metrics; returns the alerts now due.
    pub(crate) fn observe(&mut self, now: u64, over: Vec<Reading>) -> Vec<(String, Episode)> {
        self.sampled_at = now;
        let over: BTreeMap<String, Reading> = over
            .into_iter()
            .map(|reading| (reading.metric.to_string(), reading))
            .collect();
        self.episodes.retain(|metric, _| {
            over.contains_key(metric) || (metric == "GitHub core API" && !self.github_core_known)
        });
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
                .is_some_and(|process| process.name == descendant.executable)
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
                    self.descendants.insert(
                        *pid,
                        Descendant {
                            executable: process.name.clone(),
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

    pub(crate) fn sample(&mut self, now: u64) -> Vec<(String, Episode)> {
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
        let core = crate::gh_budget::remembered_core_budget();
        self.state.github_core_known = core.is_some();
        if let Some(core) = core.filter(|core| core.remaining < GH_CORE_REMAINING_FLOOR) {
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
                        for (metric, episode) in sampler.sample(now_secs()) {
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
    let github = if state.github_core_known {
        ""
    } else {
        "; GitHub core API unknown (no recent remembered budget)"
    };
    if lines.is_empty() {
        let tail = if stale {
            "; no factory daemon is sampling now"
        } else {
            ""
        };
        return (
            false,
            format!("every sampled metric within budget as of {as_of}{github}{tail}"),
        );
    }
    lines.insert(0, format!("over budget as of {as_of}{github}:"));
    (true, lines.join("\n  "))
}

#[cfg(test)]
#[path = "footprint_watchdog_tests.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
#[test]
fn linux_current_matches_only_cassy_launchers() {
    let cases: &[(&[u8], Option<&str>, bool)] = &[
        (
            b"/home/operator/.local/lib/cassy/hub/current\0hub\0serve\0",
            None,
            true,
        ),
        (b"/home/operator/.cas/bin/current\0hub\0serve\0", None, true),
        (b"cas\0hub\0serve\0", None, true),
        (
            b"current\0hub\0serve\0",
            Some("/home/operator/.local/bin/cas (deleted)"),
            true,
        ),
        (
            b"/opt/current\0--config\0/home/operator/.local/bin/cas\0",
            Some("/opt/current"),
            false,
        ),
    ];
    for &(args, exe, expected) in cases {
        let proc_dir = tempfile::tempdir().unwrap();
        std::fs::write(proc_dir.path().join("cmdline"), args).unwrap();
        if let Some(exe) = exe {
            std::os::unix::fs::symlink(exe, proc_dir.path().join("exe")).unwrap();
        }
        let mut process = parse_proc_stat(
            "200 (current) S 100 0 0 0 0 0 0 0 0 0 100 50",
            100.0,
        )
        .unwrap();
        read_linux_identity(&mut process, proc_dir.path());
        assert_eq!(is_cassy(&process), expected, "{process:?}, exe={exe:?}");
    }
}
