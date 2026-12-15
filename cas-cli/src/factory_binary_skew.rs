//! Read-only comparison of live factory MCP processes with the installed CLI.
//! Old daemons already write binary epochs, so an update can diagnose them
//! without waiting for those processes to learn new telemetry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use crate::bounded_process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use cas_store::{AgentStore, EPOCH_KIND_DAEMON_START, HistoryStore, SqliteHistoryStore};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Utc};

use crate::store::open_agent_store;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerVersion {
    pub name: String,
    pub role: AgentRole,
    pub session: Option<String>,
    pub pid: u32,
    pub version: Option<String>,
    /// The live process's build hash (cas-724e); `None` before it was recorded.
    pub build: Option<String>,
    /// The stable MCP front's own version, known only for a confirmed front.
    pub front_version: Option<String>,
    pub older: bool,
}

impl ServerVersion {
    pub(crate) fn front_skew(&self) -> Option<&str> {
        let front = self.front_version.as_deref()?;
        (front != self.version.as_deref()?).then_some(front)
    }

    pub(crate) fn is_installed_build(&self, version: &str, build: Option<&str>) -> bool {
        self.version.as_deref() == Some(version) && self.build.as_deref() == build && self.front_skew().is_none()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub installed: String,
    pub servers: Vec<ServerVersion>,
}

impl Snapshot {
    pub(crate) fn supervisor_servers(&self, session: &str, name: &str) -> Vec<&ServerVersion> {
        self.servers.iter().filter(|server| {
            server.role == AgentRole::Supervisor && server.session.as_deref() == Some(session) && server.name == name
        }).collect()
    }
}

fn version_triplet(value: &str) -> Option<(u32, u32, u32)> {
    let mut parts = value.trim_start_matches('v').splitn(4, ['.', '-', '+']);
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

fn live_local_agent(agent: &Agent, now: DateTime<Utc>, local_machine: &str) -> Option<u32> {
    if !matches!(agent.role, AgentRole::Supervisor | AgentRole::Worker)
        || !agent.is_alive()
        || agent
            .machine_id
            .as_deref()
            .is_some_and(|machine| machine != local_machine)
        || (now - agent.last_heartbeat).num_seconds() > 120
    {
        return None;
    }
    let pid = agent.pid?;
    let fingerprint = agent.pid_starttime.or_else(|| {
        agent
            .metadata
            .get(cas_runtime::server_signals::PID_STARTTIME_KEY)?
            .parse()
            .ok()
    })?;
    cas_runtime::server_signals::pid_matches_fingerprint(pid, fingerprint).then_some(pid)
}

/// Read start time and parent from one process-info call, so a recycled PID
/// cannot inherit a historical epoch from another process.
#[cfg(target_os = "macos")]
fn process_identity(pid: u32) -> Option<(DateTime<Utc>, u32)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // SAFETY: proc_pidinfo initializes the entire buffer on exact-size success.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as libc::c_int,
        )
    };
    if written != size as libc::c_int {
        return None;
    }
    // SAFETY: the exact-size return above means every field was initialized.
    let info = unsafe { info.assume_init() };
    let micros = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)?;
    Some((
        DateTime::<Utc>::from_timestamp_micros(i64::try_from(micros).ok()?)?,
        info.pbi_ppid,
    ))
}

#[cfg(target_os = "linux")]
fn process_identity(pid: u32) -> Option<(DateTime<Utc>, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.rsplit_once(") ")?.1;
    let fields = tail.split_whitespace().collect::<Vec<_>>();
    let parent_pid = fields.get(1)?.parse().ok()?;
    let ticks = fields.get(19)?.parse::<u64>().ok()?;
    // SAFETY: sysconf only reads the system clock-tick rate.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return None;
    }
    let boot = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse::<u64>()
        .ok()?;
    let started = std::time::UNIX_EPOCH
        + Duration::from_secs(boot)
        + Duration::from_secs_f64(ticks as f64 / hz as f64);
    Some((DateTime::<Utc>::from(started), parent_pid))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_identity(_pid: u32) -> Option<(DateTime<Utc>, u32)> {
    None
}

/// When a live process started: for an MCP backend, when its build loaded.
pub(crate) fn process_started_at(pid: u32) -> Option<DateTime<Utc>> {
    process_identity(pid).map(|(started, _)| started)
}

fn epoch_live_parent(pid: u32, started_at: &str) -> Option<u32> {
    let (process_start, parent_pid) = process_identity(pid)?;
    let epoch_start = DateTime::parse_from_rfc3339(started_at).ok()?;
    // The epoch is written during daemon startup, after its process starts.
    // A small tolerance covers timestamp precision and slow initialization.
    let elapsed = (epoch_start.with_timezone(&Utc) - process_start).num_seconds();
    (-1..=30).contains(&elapsed).then_some(parent_pid)
}

/// The supplied installed version lets tests exercise the real stores and
/// worker-status handler without modifying the process-global PATH.
pub(crate) fn snapshot_with_installed(
    cas_root: &Path,
    installed: &str,
    now: DateTime<Utc>,
) -> Result<Snapshot, String> {
    let agent_store = open_agent_store(cas_root).map_err(|e| format!("agent roster: {e}"))?;
    let agents = agent_store
        .list(None)
        .map_err(|e| format!("agent roster: {e}"))?;
    let history = SqliteHistoryStore::open(cas_root).map_err(|e| format!("binary epochs: {e}"))?;
    let since = (now - chrono::Duration::seconds(120)).to_rfc3339();
    let epochs = history
        .list_recent_daemon_epochs(&since, 4096)
        .map_err(|e| format!("binary epochs: {e}"))?;
    let local_machine = Agent::get_or_generate_machine_id();
    type Serving = (u32, Option<String>, Option<String>, Option<String>);
    let mut by_agent_pid = BTreeMap::<u32, Vec<Serving>>::new();
    let mut seen_server_pid = BTreeSet::new();
    for epoch in epochs {
        if epoch.epoch_kind != EPOCH_KIND_DAEMON_START {
            continue;
        }
        let Some(pid) = epoch.pid.and_then(|pid| u32::try_from(pid).ok()) else {
            continue;
        };
        // A dead process's historical version must never be assigned to a
        // recycled PID. The daemon advances this observation every 30 s.
        let observed = epoch.ended_at.as_deref().unwrap_or(&epoch.started_at);
        let fresh = DateTime::parse_from_rfc3339(observed)
            .ok()
            .is_some_and(|at| (now - at.with_timezone(&Utc)).num_seconds().abs() <= 120);
        if !fresh {
            continue;
        }
        let Some(mut parent_pid) = epoch_live_parent(pid, &epoch.started_at) else {
            continue;
        };
        let (version, front_version) = if let Some(state) = Application.serving_state(cas_root, parent_pid) {
            // A prepared candidate may already have a daemon epoch. Only the
            // front's confirmed serving child is user-visible version proof.
            if state.backend_pid != pid { continue; }
            parent_pid = state.harness_pid;
            (Some(state.backend_version), Some(state.front_version))
        } else { (epoch.version, None) };
        if !seen_server_pid.insert(pid) {
            continue;
        }
        // The build is always the serving process's own epoch, front or not.
        by_agent_pid
            .entry(pid)
            .or_default()
            .push((pid, version.clone(), epoch.build.clone(), front_version.clone()));
        by_agent_pid
            .entry(parent_pid)
            .or_default()
            .push((pid, version, epoch.build, front_version));
    }
    let mut seen = BTreeSet::new();
    let mut servers = Vec::new();
    for agent in agents {
        let Some(pid) = live_local_agent(&agent, now, &local_machine) else {
            continue;
        };
        if !seen.insert(pid) {
            continue;
        }
        let matches = by_agent_pid.get(&pid)
            .or_else(|| agent.ppid.and_then(|parent| by_agent_pid.get(&parent)))
            .cloned().unwrap_or_default();
        if matches.is_empty() {
            servers.push(ServerVersion {
                name: agent.name,
                role: agent.role,
                session: agent.factory_session,
                pid,
                version: None,
                build: None,
                front_version: None,
                older: false,
            });
            continue;
        }
        for (server_pid, version, build, front_version) in matches {
            let older = version
                .as_deref()
                .and_then(version_triplet)
                .zip(version_triplet(installed))
                .is_some_and(|(running, installed)| running < installed);
            servers.push(ServerVersion {
                name: agent.name.clone(),
                role: agent.role,
                session: agent.factory_session.clone(),
                pid: server_pid,
                version,
                build,
                front_version,
                older,
            });
        }
    }
    servers.sort_by(|a, b| a.name.cmp(&b.name).then(a.pid.cmp(&b.pid)));
    Ok(Snapshot {
        installed: installed.to_string(),
        servers,
    })
}

pub(crate) fn installed_version() -> Option<String> {
    installed_identity().map(|(version, _)| version)
}

pub(crate) fn installed_identity() -> Option<(String, Option<String>)> {
    #[cfg(test)]
    if let Some(version) = INSTALLED_VERSION_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some((version, INSTALLED_BUILD_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner()).clone()));
    }
    installed_identity_of(installed_program()?.as_os_str())
}

/// The `cas` a supervisor's `cas serve` runs: the first on PATH. A user
/// service such as the hub runs with a minimal PATH that lacks
/// `~/.local/bin`; its absolute launch path is then that install (cas-c596b).
fn installed_program() -> Option<std::path::PathBuf> {
    installed_program_in(std::env::var_os("PATH"), std::env::args_os().next())
}

fn installed_program_in(path: Option<std::ffi::OsString>, launched_as: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &Path| path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    path.iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("cas"))
        .find(|path| executable(path))
        .or_else(|| launched_as.map(std::path::PathBuf::from).filter(|path| path.is_absolute() && executable(path)))
}

/// When the installed `cas` was last replaced: its inode change time, which
/// an install's rename sets and a later read of the file leaves alone.
pub(crate) fn installed_at() -> Option<DateTime<Utc>> {
    use std::os::unix::fs::MetadataExt;
    let meta = installed_program()?.metadata().ok()?;
    DateTime::from_timestamp(meta.ctime(), u32::try_from(meta.ctime_nsec()).ok()?)
}

/// Lib tests may not change process PATH; a fixture names the installed build here.
#[cfg(test)]
pub(crate) static INSTALLED_VERSION_FOR_TEST: Mutex<Option<String>> = Mutex::new(None);
/// With [`INSTALLED_VERSION_FOR_TEST`] set, the installed build hash.
#[cfg(test)]
pub(crate) static INSTALLED_BUILD_FOR_TEST: Mutex<Option<String>> = Mutex::new(None);

/// The version a restart of this long-lived process (hub or factory daemon)
/// would run. A service launches it by an absolute (pinned) path, which an
/// install replaces; a process started as plain `cas` resolves it on PATH.
pub(crate) fn relaunch_version() -> Option<String> {
    match std::env::args_os()
        .next()
        .filter(|program| Path::new(program).is_absolute())
    {
        Some(program) => installed_version_of(&program),
        None => installed_version(),
    }
}

/// The binary a restart of this long-lived process would run: see [`relaunch_version`].
pub(crate) fn relaunch_program() -> Option<std::path::PathBuf> {
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .filter(|program| program.is_absolute())
        .or_else(installed_program)
}

/// The version `program --version` reports, cached per program and PATH
/// (cas-d786).
pub(crate) fn installed_version_of(program: &std::ffi::OsStr) -> Option<String> {
    installed_identity_of(program).map(|(version, _)| version)
}

/// `program --version`'s version and the build hash after it in parentheses.
/// A known answer serves until an install replaces the file; an unknown one,
/// or one for a program that cannot be found on disk, ten seconds.
fn installed_identity_of(program: &std::ffi::OsStr) -> Option<(String, Option<String>)> {
    use std::os::unix::fs::MetadataExt;
    type Identity = Option<(String, Option<String>)>;
    type FileStamp = Option<(u64, u64, i64, i64)>;
    type Cache = BTreeMap<(std::ffi::OsString, String), (Instant, FileStamp, Identity)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let key = (
        program.to_owned(),
        std::env::var("PATH").unwrap_or_default(),
    );
    let stamp = Path::new(program).metadata().ok()
        .map(|meta| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()));
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some((checked_at, seen, identity)) = guard.get(&key)
        && *seen == stamp
        && ((identity.is_some() && stamp.is_some()) || checked_at.elapsed() < Duration::from_secs(10))
    {
        return identity.clone();
    }
    let identity = probe_identity(program);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, (Instant::now(), stamp, identity.clone()));
    }
    identity
}

fn probe_identity(program: &std::ffi::OsStr) -> Option<(String, Option<String>)> {
    crate::bounded_process::run_command(
        Command::new(program).arg("--version"),
        crate::bounded_process::Deadline::after(Duration::from_millis(500)),
        Duration::from_millis(500),
    )
    .ok()
    .filter(|output| output.status.success())
    .and_then(|output| version_identity(&String::from_utf8_lossy(&output.stdout)))
}

fn version_identity(output: &str) -> Option<(String, Option<String>)> {
    let mut words = output.split_whitespace();
    let version = words.find(|word| version_triplet(word).is_some())?;
    let build = words.next()
        .and_then(|word| word.strip_prefix('('))
        .map(|word| word.trim_end_matches(')').to_string())
        .filter(|build| !build.is_empty());
    Some((version.trim_start_matches('v').to_string(), build))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BuildIdentity {
    version: String,
    hash: Option<String>,
}

impl BuildIdentity {
    pub(crate) fn compiled() -> Self {
        Self::from((cas_types::CAS_VERSION.into(), option_env!("CAS_GIT_HASH").map(str::to_owned)))
    }
}

impl From<(String, Option<String>)> for BuildIdentity {
    fn from((version, hash): (String, Option<String>)) -> Self {
        Self { version, hash: hash.filter(|hash| hash != "unknown") }
    }
}

#[cfg(target_os = "linux")]
struct BuildImage {
    file: std::fs::File,
    inode: (u64, u64),
    changed: (i64, i64),
}

#[cfg(target_os = "linux")]
impl BuildImage {
    fn open(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let file = std::fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        Some(Self { file, inode: (meta.dev(), meta.ino()), changed: (meta.ctime(), meta.ctime_nsec()) })
    }

    fn installed() -> Option<Self> {
        Self::open(&installed_program()?)
    }

    fn build(&self) -> Option<BuildIdentity> {
        use std::os::fd::AsRawFd;
        type ImageCache = BTreeMap<((u64, u64), (i64, i64)), (Instant, Option<BuildIdentity>)>;
        static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
        let mut cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new())).lock().ok()?;
        let key = (self.inode, self.changed);
        if let Some((checked, build)) = cache.get(&key)
            && (build.is_some() || checked.elapsed() < Duration::from_secs(10))
        {
            return build.clone();
        }
        let pinned = format!("/proc/{}/fd/{}", std::process::id(), self.file.as_raw_fd());
        let build = probe_identity(std::ffi::OsStr::new(&pinned)).map(BuildIdentity::from);
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), build.clone()));
        build
    }

    fn running(pid: u32, fingerprint: u64, installed: Option<(&Self, &BuildIdentity)>) -> Option<BuildIdentity> {
        let path = format!("/proc/{pid}/exe");
        let image = Self::open(Path::new(&path))?;
        if !cas_runtime::server_signals::pid_matches_fingerprint(pid, fingerprint) {
            return None;
        }
        if let Some((_, build)) = installed.filter(|(installed, _)| image.inode == installed.inode) {
            return Some(build.clone());
        }
        image.build()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SupervisorBuildState {
    Current,
    RestartNeeded,
    Unverified,
    Updating,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct SupervisorBuildBadge {
    state: SupervisorBuildState,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

pub(crate) struct SupervisorRuntime {
    installed: Option<BuildIdentity>,
    daemon: Option<BuildIdentity>,
    front: Option<BuildIdentity>,
    backend: Option<BuildIdentity>,
    launch: Option<BuildIdentity>,
    deferred: bool,
    /// The version an install on this machine is loading right now.
    updating: Option<String>,
}

impl SupervisorRuntime {
    pub(crate) fn badge(&self) -> SupervisorBuildBadge {
        let current = !self.deferred && self.installed.is_some() && self.backend == self.installed && self.front.is_some();
        let state = if current {
            SupervisorBuildState::Current
        } else if self.updating.is_some() {
            SupervisorBuildState::Updating
        } else if self.deferred {
            SupervisorBuildState::RestartNeeded
        } else {
            SupervisorBuildState::Unverified
        };
        let version = match state {
            SupervisorBuildState::RestartNeeded => [&self.launch, &self.front, &self.backend].into_iter()
                .filter_map(Option::as_ref).filter(|build| version_triplet(&build.version).is_some())
                .min_by_key(|build| version_triplet(&build.version)).map(|build| build.version.clone()),
            SupervisorBuildState::Current => self.backend.as_ref().map(|build| build.version.clone()),
            SupervisorBuildState::Updating => self.updating.clone(),
            SupervisorBuildState::Unverified => None,
        };
        SupervisorBuildBadge { state, version }
    }

    pub(crate) fn render(&self) -> String {
        let state = match self.badge().state {
            SupervisorBuildState::Current => "current",
            SupervisorBuildState::RestartNeeded => "stale — restart needed",
            SupervisorBuildState::Unverified => "unverified",
            SupervisorBuildState::Updating => "updating",
        };
        let mut lines = vec![format!("Supervisor build: {state}")];
        for (name, build) in [
            ("Installed", &self.installed), ("Factory daemon", &self.daemon),
            ("MCP front end", &self.front), ("MCP backend", &self.backend), ("Launch prompt", &self.launch),
        ] {
            let build = match build {
                Some(build) => format!("{} ({})", build.version, build.hash.as_deref().unwrap_or("build hash unavailable")),
                None => "unverified".into(),
            };
            lines.push(format!("  {name}: {build}"));
        }
        lines.join("\n")
    }
}

/// cas-bacf: `cas update`'s post-install child holds this from its first step
/// until it returns. The hub reads it to call a supervisor still on the old
/// build "updating" rather than "unverified", for a short grace after the
/// child ends while the reloaded MCPs register.
#[derive(serde::Serialize, serde::Deserialize)]
struct UpdateMarker {
    version: String,
    pid: u32,
    pid_starttime: Option<u64>,
    finished_at: Option<DateTime<Utc>>,
}

const UPDATE_GRACE_SECS: i64 = 180;

fn update_marker_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|home| home.join(".cas").join("update-in-flight.json"))
}

fn write_update_marker(path: &Path, marker: &UpdateMarker) {
    let Ok(bytes) = serde_json::to_vec(marker) else { return };
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub(crate) struct UpdateInFlight {
    path: std::path::PathBuf,
    marker: UpdateMarker,
}

impl UpdateInFlight {
    pub(crate) fn begin(version: &str) -> Option<Self> {
        let path = update_marker_path()?;
        let pid = std::process::id();
        let marker = UpdateMarker {
            version: version.to_owned(),
            pid,
            pid_starttime: cas_runtime::server_signals::read_pid_starttime(pid),
            finished_at: None,
        };
        std::fs::create_dir_all(path.parent()?).ok()?;
        write_update_marker(&path, &marker);
        Some(Self { path, marker })
    }
}

impl Drop for UpdateInFlight {
    fn drop(&mut self) {
        self.marker.finished_at = Some(Utc::now());
        write_update_marker(&self.path, &self.marker);
    }
}

/// The version being installed while an update runs on this machine, or ended
/// within the grace window. A killed update leaves a dead pid and reads as none.
pub(crate) fn update_in_flight(now: DateTime<Utc>) -> Option<String> {
    let marker: UpdateMarker = serde_json::from_slice(&std::fs::read(update_marker_path()?).ok()?).ok()?;
    let active = match marker.finished_at {
        Some(at) => now.signed_duration_since(at).num_seconds() < UPDATE_GRACE_SECS,
        None => marker.pid_starttime.map_or_else(
            || cas_runtime::server_signals::pid_alive(marker.pid),
            |stamp| cas_runtime::server_signals::pid_matches_fingerprint(marker.pid, stamp),
        ),
    };
    active.then_some(marker.version)
}

pub(crate) struct Application;

pub(crate) trait BinarySkewHooks {
    fn serving_state(&self, root: &Path, front_pid: u32) -> Option<ServingState>;

    #[cfg(test)]
    fn loaded_badge(&self, server: &ServerVersion) -> Option<String>;
}

pub(crate) struct ServingState {
    pub backend_pid: u32,
    pub harness_pid: u32,
    pub backend_version: String,
    pub front_version: String,
    pub front_build: Option<String>,
    pub deferred: bool,
    #[cfg(target_os = "linux")]
    pub front_pid: u32,
    #[cfg(target_os = "linux")]
    pub front_starttime: u64,
    #[cfg(target_os = "linux")]
    pub backend_starttime: u64,
}

pub(crate) trait SupervisorMetadata {
    #[cfg(target_os = "linux")]
    fn daemon_process(&self) -> Option<(u32, u64)>;
    fn daemon_build_hash(&self) -> Option<&str>;
    fn supervisor_launch(&self) -> Option<BuildIdentity>;
}

pub(crate) fn supervisor_runtime(
    root: &Path,
    metadata: &impl SupervisorMetadata,
    server: Option<&ServerVersion>,
) -> SupervisorRuntime {
    let front = server.and_then(|server| {
        let pid = crate::agent_id::get_parent_of_pid(server.pid)?;
        Application.serving_state(root, pid).filter(|state| state.backend_pid == server.pid)
    });
    let deferred = front.as_ref().is_some_and(|state| state.deferred);
    #[cfg(target_os = "linux")]
    let (installed, daemon_image, front_image, backend_image) = {
        let image = BuildImage::installed();
        let installed = image.as_ref().and_then(BuildImage::build);
        let running = |pid, stamp| BuildImage::running(pid, stamp, image.as_ref().zip(installed.as_ref()));
        let daemon = metadata.daemon_process().and_then(|(pid, stamp)| running(pid, stamp));
        let front_image = front.as_ref().and_then(|state| running(state.front_pid, state.front_starttime));
        let backend = front.as_ref().and_then(|state| running(state.backend_pid, state.backend_starttime));
        (installed, daemon, front_image, backend)
    };
    #[cfg(not(target_os = "linux"))]
    let (installed, daemon_image, front_image, backend_image) = (installed_identity().map(BuildIdentity::from), None, None, None);
    let daemon = daemon_image.or_else(|| {
        let hash = metadata.daemon_build_hash().filter(|hash| *hash != "unknown")?;
        Some(BuildIdentity::from((
            installed.as_ref().filter(|build| build.hash.as_deref() == Some(hash))
                .map_or_else(|| "unknown version".into(), |build| build.version.clone()), Some(hash.to_owned()),
        )))
    });
    let backend = backend_image.or_else(|| {
        let server = server?;
        Some(BuildIdentity::from((server.version.clone()?, server.build.clone())))
    });
    let front = front_image.or_else(|| front.map(|state| BuildIdentity::from((state.front_version, state.front_build))));
    SupervisorRuntime {
        installed, daemon, front, backend, launch: metadata.supervisor_launch(), deferred,
        updating: update_in_flight(Utc::now()),
    }
}

pub(crate) fn snapshot(cas_root: &Path) -> Result<Snapshot, String> {
    let installed = installed_version().ok_or("installed cas version unavailable")?;
    snapshot_with_installed(cas_root, &installed, Utc::now())
}

pub(crate) fn render(snapshot: &Snapshot, session: Option<&str>) -> String {
    let mut lines = vec![format!(
        "Factory MCP versions (installed {}):",
        snapshot.installed
    )];
    for server in snapshot
        .servers
        .iter()
        .filter(|row| session.is_none_or(|s| row.session.as_deref() == Some(s)))
    {
        let front_skew = server.front_skew();
        let state = if server.older {
            "STALE — recycle this session"
        } else if front_skew.is_some() {
            "SKEW — front and backend differ"
        } else if server.version.is_some() {
            "current"
        } else {
            "unknown"
        };
        let front = front_skew.map_or_else(String::new, |version| format!(" (front {version})"));
        lines.push(format!(
            "  {} ({:?}, pid {}): {}{front} [{state}]",
            server.name,
            server.role,
            server.pid,
            server.version.as_deref().unwrap_or("unknown")
        ));
    }
    lines.join("\n")
}


const FLEET_PICKUP: &str = "Workers pick up the installed build before their next queued task. A Claude supervisor reconnects Cassy itself when its turn ends; any other supervisor needs Reload Cassy in Commander. The updater requests an in-place daemon reload.";

/// cas-2d41: true when this worker's live MCP server is older than `installed`.
pub(crate) fn agent_mcp_older_than(cas_root: &Path, installed: &str, agent_name: &str) -> bool {
    snapshot_with_installed(cas_root, installed, Utc::now()).is_ok_and(|snapshot| {
        snapshot
            .servers
            .iter()
            .any(|server| server.name == agent_name && server.older)
    })
}

/// True when the worker's live MCP server is older than the installed CLI.
pub(crate) fn agent_mcp_is_older(cas_root: &Path, agent_name: &str) -> bool {
    installed_version().is_some_and(|installed| agent_mcp_older_than(cas_root, &installed, agent_name))
}

pub(crate) fn supervisor_banner(cas_root: &Path, session: Option<&str>) -> Option<String> {
    let snapshot = match snapshot(cas_root) {
        Ok(snapshot) => snapshot,
        Err(reason) => return Some(format!("⚠ Factory MCP versions unavailable: {reason}")),
    };
    let rows: Vec<_> = snapshot
        .servers
        .iter()
        .filter(|row| session.is_none_or(|s| row.session.as_deref() == Some(s)))
        .collect();
    if rows.is_empty() {
        return None;
    }
    let versions = render(&snapshot, session);
    Some(if rows.iter().any(|row| row.older) {
        format!(
            "⚠ Factory MCP servers older than installed Cassy.\n{versions}\n{FLEET_PICKUP}"
        )
    } else {
        versions
    })
}

fn stale_notice(snapshot: &Snapshot) -> Option<String> {
    let mut sessions: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for server in snapshot.servers.iter().filter(|server| server.older) {
        sessions
            .entry(server.session.as_deref().unwrap_or("unscoped"))
            .or_default()
            .push(format!(
                "{} (pid {}, {})",
                server.name,
                server.pid,
                server.version.as_deref().unwrap_or("unknown")
            ));
    }
    if sessions.is_empty() {
        return None;
    }
    let lines = sessions
        .into_iter()
        .map(|(session, servers)| format!("- {session}: {}", servers.join(", ")))
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "Cassy {installed} is installed; these factory sessions still run older MCP servers:\n{lines}\n{FLEET_PICKUP}",
        installed = snapshot.installed,
    ))
}

/// Called by the newly installed post-swap child. Idempotency is per release
/// and project: a retry cannot spam the supervisor.
pub(crate) fn notify_after_install(cas_root: &Path, installed: &str) -> Result<usize, String> {
    let snapshot = snapshot_with_installed(cas_root, installed, Utc::now())?;
    let Some(detail) = stale_notice(&snapshot) else {
        return Ok(0);
    };
    let agent_store = open_agent_store(cas_root).map_err(|e| format!("agent roster: {e}"))?;
    let agents = agent_store
        .list(None)
        .map_err(|e| format!("agent roster: {e}"))?;
    let recipient = crate::supervisor_notices::resolve(&agents, None, None);
    crate::supervisor_notices::enqueue(
        cas_root,
        &recipient,
        "factory_binary_skew",
        &detail,
        installed,
    )
    .map_err(|e| format!("supervisor notice: {e}"))?;
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::{HistoryStore, SqliteHistoryStore, SupervisorQueueStore};

    struct DaemonChild(std::process::Child);

    impl Drop for DaemonChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn supervisor_build_verdict_flags_only_deferred_mcp_after_reexec() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::Stdio;

        let old = BuildIdentity::from(("9.99.1".into(), Some("old".into())));
        let current = BuildIdentity::from(("9.99.2".into(), Some("current".into())));
        let installed = BuildImage::open(Path::new("/bin/sleep")).unwrap();
        let mut daemon = DaemonChild(Command::new("sh")
            .args(["-c", "echo ready; read barrier; exec /bin/sleep 120"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
        let mut ready = BufReader::new(daemon.0.stdout.take().unwrap());
        assert!(ready.read_line(&mut String::new()).unwrap() > 0);
        let pid = daemon.0.id();
        let start = cas_runtime::server_signals::read_pid_starttime(pid).unwrap();
        let image_path = format!("/proc/{pid}/exe");
        assert_ne!(BuildImage::open(Path::new(&image_path)).unwrap().inode, installed.inode);
        daemon.0.stdin.take().unwrap().write_all(b"\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while BuildImage::open(Path::new(&image_path)).is_none_or(|image| image.inode != installed.inode) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(cas_runtime::server_signals::read_pid_starttime(pid), Some(start));
        let mut runtime = SupervisorRuntime {
            daemon: BuildImage::running(pid, start, Some((&installed, &current))),
            installed: Some(current.clone()),
            front: Some(old.clone()),
            backend: Some(current.clone()),
            launch: Some(current.clone()),
            deferred: false,
            updating: None,
        };
        assert_eq!(runtime.daemon.as_ref(), Some(&current));
        assert_eq!(runtime.badge().state, SupervisorBuildState::Current);
        runtime.deferred = true;
        assert_eq!(runtime.badge().state, SupervisorBuildState::RestartNeeded);
        assert_eq!(runtime.badge().version.as_deref(), Some(old.version.as_str()));

        runtime.deferred = false;
        runtime.front = Some(current.clone());
        for launch in [Some(old), None] {
            runtime.launch = launch;
            assert_eq!(runtime.badge().state, SupervisorBuildState::Current);
            assert_eq!(runtime.badge().version.as_deref(), Some(current.version.as_str()));
        }

        // cas-bacf: a supervisor still on the old build during an install is
        // updating, never unverified; one already settled stays current.
        runtime.updating = Some(current.version.clone());
        assert_eq!(runtime.badge().state, SupervisorBuildState::Current);
        runtime.backend = Some(BuildIdentity::from(("9.99.1".into(), Some("old".into()))));
        let badge = runtime.badge();
        assert_eq!(badge.state, SupervisorBuildState::Updating);
        assert_eq!(badge.version.as_deref(), Some(current.version.as_str()));
        runtime.updating = None;
        assert_eq!(runtime.badge().state, SupervisorBuildState::Unverified);
    }

    #[test]
    fn update_in_flight_reads_a_live_update_and_its_grace_but_not_a_dead_one() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        assert_eq!(update_in_flight(Utc::now()), None);
        let guard = UpdateInFlight::begin("9.99.2").unwrap();
        assert_eq!(update_in_flight(Utc::now()).as_deref(), Some("9.99.2"));
        drop(guard);
        let ended = Utc::now();
        assert_eq!(update_in_flight(ended).as_deref(), Some("9.99.2"));
        assert_eq!(update_in_flight(ended + chrono::Duration::seconds(UPDATE_GRACE_SECS + 1)), None);
        let killed = UpdateMarker {
            version: "9.99.2".into(),
            pid: std::process::id(),
            pid_starttime: Some(1),
            finished_at: None,
        };
        write_update_marker(&update_marker_path().unwrap(), &killed);
        assert_eq!(update_in_flight(Utc::now()), None);
    }

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, Agent, DaemonChild) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let child = DaemonChild(
            crate::bounded_process::Command::new("sleep")
                .arg("120")
                .spawn()
                .unwrap(),
        );
        let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), option_env!("CAS_GIT_HASH"));
        epoch.pid = Some(child.0.id().into());
        epoch.version = Some("9.99.1".into());
        SqliteHistoryStore::open(&root)
            .unwrap()
            .record_epoch(&epoch)
            .unwrap();
        let mut worker =
            Agent::new_with_role("worker-old".into(), "old-worker".into(), AgentRole::Worker);
        worker.factory_session = Some("factory-release".into());
        worker.pid = Some(std::process::id());
        cas_runtime::server_signals::stamp_pid_fingerprint(&mut worker, std::process::id());
        let store = open_agent_store(&root).unwrap();
        store.register(&worker).unwrap();
        assert_ne!(worker.pid, Some(child.0.id()));
        (dir, root, worker, child)
    }

    /// cas-724e: the installed identity is the version and the build hash
    /// `cas --version` prints after it, so two builds of 4.52.0 differ. The
    /// hub asks every few seconds; only an install runs the program again.
    #[test]
    fn installed_identity_reads_the_build_hash_after_the_version() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("cas");
        let runs = dir.path().join("runs");
        let install = |build: &str| {
            let staged = dir.path().join("staged");
            std::fs::write(&staged, format!(
                "#!/bin/sh\necho run >> '{}'\nprintf 'cas 4.52.0 ({build} 2026-11-24)\\n'\n", runs.display(),
            )).unwrap();
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&staged, &program).unwrap();
        };
        install("f28538f-dirty");
        for _ in 0..3 {
            assert_eq!(installed_identity_of(program.as_os_str()), Some(("4.52.0".into(), Some("f28538f-dirty".into()))));
        }
        assert_eq!(std::fs::read_to_string(&runs).unwrap().lines().count(), 1);
        install("a1b2c3d");
        assert_eq!(installed_identity_of(program.as_os_str()), Some(("4.52.0".into(), Some("a1b2c3d".into()))));
    }

    /// cas-c596b: the hub runs as a user service whose PATH has no `cas`, so
    /// every supervisor read as "Build unverified". Its absolute launch path
    /// is the install; a `cas` on PATH still wins.
    #[test]
    fn installed_program_falls_back_to_the_service_launch_path() {
        use std::os::unix::fs::PermissionsExt;
        let (service_path, on_path, launched) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let launched = launched.path().join("current");
        for program in [&launched, &on_path.path().join("cas")] {
            std::fs::write(program, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = |dirs: &[&Path]| Some(std::env::join_paths(dirs).unwrap());
        assert_eq!(installed_program_in(path(&[service_path.path()]), Some(launched.clone().into())), Some(launched.clone()));
        assert_eq!(installed_program_in(path(&[service_path.path()]), Some("cas".into())), None);
        assert_eq!(
            installed_program_in(path(&[service_path.path(), on_path.path()]), Some(launched.into())),
            Some(on_path.path().join("cas"))
        );
    }

    #[test]
    fn confirmed_front_reports_backend_version_and_rejects_reused_pid_cas_81c4() {
        let (_dir, root, mut worker, child) = fixture();
        let front = std::process::id();
        let harness = crate::agent_id::get_parent_of_pid(front).unwrap();
        worker.pid = Some(harness);
        cas_runtime::server_signals::stamp_pid_fingerprint(&mut worker, harness);
        open_agent_store(&root).unwrap().update(&worker).unwrap();
        let path = root.join("mcp-fronts").join(format!("{front}.json"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut report = serde_json::json!({"front_pid":front, "harness_pid":harness,
            "backend_pid":child.0.id(), "front_version":"9.99.1", "backend_version":"9.99.7",
            "deferred":null,
            "front_starttime":cas_runtime::server_signals::read_pid_starttime(front).unwrap(),
            "backend_starttime":cas_runtime::server_signals::read_pid_starttime(child.0.id()).unwrap()});
        for (front_version, current) in [("9.99.1", false), ("9.99.7", true), ("9.99.9", false)] {
            report["front_version"] = serde_json::json!(front_version);
            std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
            let snapshot = snapshot_with_installed(&root, "9.99.7", Utc::now()).unwrap();
            let server = snapshot.servers.iter().find(|server| server.pid == child.0.id()).unwrap();
            assert_eq!(server.version.as_deref(), Some("9.99.7"));
            assert_eq!(server.front_version.as_deref(), Some(front_version));
            assert_eq!(server.is_installed_build("9.99.7", server.build.as_deref()), current, "{server:?}");
            if !current {
                let badge = Application.loaded_badge(server).unwrap();
                assert!(badge.contains("9.99.7") && badge.contains(front_version), "{badge}");
            }
        }
        report["front_starttime"] = serde_json::json!(u64::MAX);
        std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
        let stale = snapshot_with_installed(&root, "9.99.7", Utc::now()).unwrap();
        assert!(stale.servers.iter().all(|server| server.version.as_deref() != Some("9.99.7")),
            "a recycled front must not lend its committed serving version: {stale:?}");
    }

    #[test]
    fn worker_status_flags_live_old_mcp_against_installed_binary() {
        let (_dir, root, worker, child) = fixture();
        assert!(
            epoch_live_parent(
                child.0.id(),
                &(Utc::now() - chrono::Duration::seconds(60)).to_rfc3339()
            )
            .is_none()
        );
        let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
        assert_eq!(snapshot.servers[0].pid, child.0.id());
        // cas-2d41: the between-task recycle asks this same question.
        assert!(agent_mcp_older_than(&root, "9.99.2", "old-worker"));
        assert!(!agent_mcp_older_than(&root, "9.99.1", "old-worker"));
        let status = render(&snapshot, Some("factory-release"));

        // Eager MCP registration records the server PID itself. Both roster
        // shapes must identify this same live daemon epoch.
        let mut direct = Agent::new_with_role(
            "worker-direct".into(),
            "direct-worker".into(),
            AgentRole::Worker,
        );
        direct.factory_session = Some("factory-release".into());
        direct.pid = Some(child.0.id());
        cas_runtime::server_signals::stamp_pid_fingerprint(&mut direct, child.0.id());
        open_agent_store(&root).unwrap().register(&direct).unwrap();
        let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
        assert!(
            snapshot
                .servers
                .iter()
                .any(|row| row.name == "direct-worker" && row.pid == child.0.id() && row.older),
            "{:?}",
            snapshot.servers
        );

        // The bounded scan must retain the newest live epoch after more than
        // 4096 older history rows have accumulated.
        let history = SqliteHistoryStore::open(&root).unwrap();
        let old_start = Utc::now() - chrono::Duration::days(30);
        for index in 0..4096 {
            let at = (old_start + chrono::Duration::seconds(index)).to_rfc3339();
            let mut old = crate::history::epochs::current_daemon_epoch(&at, option_env!("CAS_GIT_HASH"));
            old.pid = Some(500_000 + index);
            old.ended_at = Some(at.clone());
            old.recorded_at = at;
            history.record_epoch(&old).unwrap();
        }
        let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
        assert_eq!(
            snapshot.servers.iter().filter(|row| row.older).count(),
            2,
            "{:?}",
            snapshot.servers
        );

        // A dead/reused PID cannot borrow a historical version and generate
        // a false alert for another process.
        let mut reused = worker;
        reused.pid_starttime = Some(u64::MAX);
        open_agent_store(&root).unwrap().update(&reused).unwrap();
        let snapshot = snapshot_with_installed(&root, "9.99.2", Utc::now()).unwrap();
        assert!(
            snapshot.servers.iter().all(|row| row.name != "old-worker")
                && snapshot
                    .servers
                    .iter()
                    .any(|row| row.name == "direct-worker" && row.older),
            "{:?}",
            snapshot.servers
        );
    }

    #[test]
    fn post_install_sends_one_supervisor_notice_with_stale_session_names() {
        let (_dir, root, _worker, _child) = fixture();
        let mut supervisor = Agent::new_with_role(
            "supervisor-old".into(),
            "release-supervisor".into(),
            AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("factory-release".into());
        open_agent_store(&root)
            .unwrap()
            .register(&supervisor)
            .unwrap();
        assert_eq!(notify_after_install(&root, "9.99.2").unwrap(), 1);
        assert_eq!(notify_after_install(&root, "9.99.2").unwrap(), 1);
        let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
        let rows = queue.list_pending(&supervisor.id).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "a release retry must not duplicate the notice"
        );
        let payload = &rows[0].payload;
        assert!(payload.contains("old-worker"), "{payload}");
        assert!(payload.contains("factory-release"), "{payload}");
    }

    #[test]
    fn post_install_notice_lists_all_stale_sessions_once() {
        let snapshot = Snapshot {
            installed: "9.99.2".into(),
            servers: vec![
                ServerVersion {
                    name: "worker-a".into(),
                    role: AgentRole::Worker,
                    session: Some("session-a".into()),
                    pid: 11,
                    version: Some("9.99.1".into()),
                    build: None,
                    front_version: None,
                    older: true,
                },
                ServerVersion {
                    name: "supervisor-b".into(),
                    role: AgentRole::Supervisor,
                    session: Some("session-b".into()),
                    pid: 22,
                    version: Some("9.99.1".into()),
                    build: None,
                    front_version: None,
                    older: true,
                },
                ServerVersion {
                    name: "worker-current".into(),
                    role: AgentRole::Worker,
                    session: Some("session-b".into()),
                    pid: 23,
                    version: Some("9.99.2".into()),
                    build: None,
                    front_version: None,
                    older: false,
                },
            ],
        };
        let notice = stale_notice(&snapshot).unwrap();
        assert!(notice.contains("session-a: worker-a"), "{notice}");
        assert!(notice.contains("session-b: supervisor-b"), "{notice}");
        assert!(!notice.contains("worker-current"), "{notice}");

    }
}
