//! A Codex factory worker can be sent its assignment before its Cassy MCP
//! server has answered `tools/list`, so the wake arrives while the tool
//! catalog holds no `task` or `coordination` (GH #2128). The server records
//! the moment it first lists its tools; the daemon holds the worker's wake
//! until that record names a live server. A launch whose client lists nothing
//! within `LISTING_DEADLINE` is released, so it cannot hold its wakes forever
//! (GH #2564).
//!
//! Only a launch the daemon started is held: it writes an awaiting record
//! before the harness starts. A worker with no record (one whose server listed
//! its tools before an upgraded daemon adopted it) never lists again, so
//! holding it would hold its wakes forever (GH #2185).
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use serde::{Deserialize, Serialize};

const DIR: &str = "factory-tools-ready";
const MAX_FRONTS: usize = 32;

pub const LISTING_DEADLINE: Duration = Duration::from_secs(300);

/// Request ids the stable front uses for its own catalog probe, which runs before
/// it answers the client's `initialize`. The client holds no tools at that point.
pub const FRONT_PROBE_PREFIX: &str = "cassy-front-";

/// Set by the front on each backend it starts: the pid that outlives backend swaps.
pub const FRONT_PID_ENV: &str = "CAS_FRONT_PID";

fn marker(cas_root: &Path, session: &str, worker: &str) -> Option<PathBuf> {
    let safe = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    (safe(session) && safe(worker) && !worker.starts_with('.')).then(|| cas_root.join(DIR).join(session).join(worker))
}

#[derive(Deserialize, Serialize)]
struct Front {
    pid: u32,
    starttime: Option<u64>,
}

impl Front {
    fn new(pid: u32) -> Self {
        Self { pid, starttime: cas_runtime::server_signals::read_pid_starttime(pid) }
    }

    fn is_live(&self, pid_alive: &impl Fn(u32) -> bool) -> bool {
        pid_alive(self.pid) && self.starttime.is_none_or(|starttime|
            cas_runtime::server_signals::pid_matches_fingerprint(self.pid, starttime))
    }

    fn is_gone(&self) -> bool {
        use cas_runtime::server_signals::{pid_alive, read_pid_starttime};
        !pid_alive(self.pid)
            || self.starttime.is_some_and(|expected| {
                read_pid_starttime(self.pid).is_some_and(|actual| actual != expected)
            })
    }
}

#[derive(Deserialize, Serialize)]
struct Launch {
    session_id: String,
    fronts: Vec<Front>,
}

impl Launch {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let file = match File::open(companion(path, "launch")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let launch: Self = serde_json::from_reader(file.take(8192))?;
        if launch.fronts.len() > MAX_FRONTS {
            return Err(io::Error::other("worker readiness front limit exceeded"));
        }
        Ok(Some(launch))
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        write_atomically(&companion(path, "launch"), &bytes)
    }
}

fn companion(path: &Path, suffix: &str) -> PathBuf {
    let worker = path.file_name().expect("worker marker has a name").to_string_lossy();
    path.with_file_name(format!(".{worker}.{suffix}"))
}

fn lock_marker(path: &Path) -> io::Result<File> {
    std::fs::create_dir_all(path.parent().expect("marker has a parent"))?;
    let lock = OpenOptions::new().create(true).truncate(false).write(true)
        .open(companion(path, "lock"))?;
    FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().expect("marker has a parent"))?;
    staged.write_all(bytes)?;
    staged.persist(path).map(|_| ()).map_err(|error| error.error)
}

fn record_listing(cas_root: &Path, session: &str, worker: &str, launch_id: Option<&str>, server_pid: u32) -> io::Result<()> {
    // A standby server answers tools/list before any store exists and must not create one.
    let Some(path) = marker(cas_root, session, worker).filter(|_| cas_root.is_dir()) else { return Ok(()) };
    let _lock = lock_marker(&path)?;
    let pid_alive = cas_runtime::server_signals::pid_alive;
    if !pid_alive(server_pid) {
        return Ok(());
    }
    let Some(mut launch) = Launch::read(&path)? else {
        return write_atomically(&path, server_pid.to_string().as_bytes());
    };
    if launch_id != Some(launch.session_id.as_str()) {
        return Ok(());
    }
    launch.fronts.retain(|front| front.is_live(&pid_alive));
    if !launch.fronts.iter().any(|front| front.pid == server_pid) {
        if launch.fronts.len() == MAX_FRONTS {
            return Err(io::Error::other("worker readiness front limit reached"));
        }
        launch.fronts.push(Front::new(server_pid));
    }
    write_atomically(&path, launch.fronts[0].pid.to_string().as_bytes())?;
    launch.write(&path)
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_tools_listed(cas_root: &Path, session: &str, worker: &str, server_pid: u32) -> io::Result<()> {
    record_listing(cas_root, session, worker, None, server_pid)
}

/// A `tools/list` was answered. Only the external client's listing counts: the
/// front's private probe precedes the client's own tools (GH #2128).
pub fn note_tools_listed(cas_root: &Path, request_id: &str) {
    if !request_id.starts_with(FRONT_PROBE_PREFIX) {
        record_from_environment(cas_root);
        crate::timings::supervisor_launch_mark("mcp_ready");
    }
}

/// The factory worker identity this process runs as, if it is one.
pub(crate) fn record_from_environment(cas_root: &Path) {
    let (Ok(session), Ok(worker)) = (std::env::var("CAS_FACTORY_SESSION"), std::env::var("CAS_AGENT_NAME")) else { return };
    if std::env::var("CAS_AGENT_ROLE").as_deref() != Ok("worker") {
        return;
    }
    record_from_environment_as(cas_root, &session, &worker, std::process::id());
}

/// Record the listing for a backend running as `own_pid`. The liveness pid is the
/// front's when the front started this backend, so a swap to a new backend keeps
/// the record live; a server with no front names itself.
fn record_from_environment_as(cas_root: &Path, session: &str, worker: &str, own_pid: u32) {
    let pid = std::env::var(FRONT_PID_ENV).ok().and_then(|pid| pid.parse().ok()).unwrap_or(own_pid);
    let launch_id = std::env::var("CAS_SESSION_ID").ok();
    if let Err(error) = record_listing(cas_root, session, worker, launch_id.as_deref(), pid) {
        tracing::warn!(%error, "could not record that this worker's tools are listed");
    }
}

pub fn await_launch_listing(cas_root: &Path, session: &str, worker: &str, launch_id: &str) -> io::Result<()> {
    let path = marker(cas_root, session, worker).filter(|_| cas_root.is_dir())
        .ok_or_else(|| io::Error::other("invalid worker readiness path"))?;
    let _lock = lock_marker(&path)?;
    Launch { session_id: launch_id.to_owned(), fronts: Vec::new() }.write(&path)?;
    write_atomically(&path, AWAITING.as_bytes())
}

/// A new or recycled worker starts awaiting its listing, so a record from its
/// predecessor's still-live server cannot release its first wake early.
pub fn await_listing(cas_root: &Path, session: &str, worker: &str) {
    let Some(path) = marker(cas_root, session, worker).filter(|_| cas_root.is_dir()) else { return };
    let written = lock_marker(&path).and_then(|_lock| {
        write_atomically(&path, AWAITING.as_bytes())?;
        match std::fs::remove_file(companion(&path, "launch")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    });
    if let Err(error) = written {
        tracing::warn!(%error, worker, "could not record that this worker awaits its tools listing");
    }
}

const AWAITING: &str = "awaiting";

fn listing_overdue(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    let age = file.metadata().and_then(|meta| meta.modified()).ok().and_then(|at| at.elapsed().ok());
    let mut value = String::new();
    file.take(32).read_to_string(&mut value).is_ok_and(|_| value == AWAITING)
        && age.is_some_and(|age| age >= LISTING_DEADLINE)
}

/// Whether the worker's current MCP server has listed its tools. An awaiting
/// record, or one left by a server that has since exited, does not count; no
/// record at all is a worker this daemon did not launch, whose tools are listed.
pub fn tools_listed(cas_root: &Path, session: &str, worker: &str, pid_alive: impl Fn(u32) -> bool) -> bool {
    let Some(path) = marker(cas_root, session, worker) else { return true };
    if listing_overdue(&path) {
        return true;
    }
    match Launch::read(&path) {
        Ok(Some(launch)) => return launch.fronts.iter().any(|front| front.is_live(&pid_alive)),
        Ok(None) => {},
        Err(_) => return false,
    }
    let mut value = String::new();
    let read = File::open(path).and_then(|file| file.take(32).read_to_string(&mut value));
    read.is_err() || value.trim().parse::<u32>().is_ok_and(pid_alive)
}

/// A launch that actually listed tools and now has no surviving listed front.
/// The last front's incarnation identifies this outage across daemon restarts.
pub fn disconnected_front(
    cas_root: &Path,
    session: &str,
    worker: &str,
    launch_id: &str,
) -> Option<(u32, Option<u64>)> {
    let launch = Launch::read(&marker(cas_root, session, worker)?).ok().flatten()?;
    if launch.session_id != launch_id {
        return None;
    }
    let last = launch.fronts.last()?;
    launch.fronts.iter().all(Front::is_gone)
        .then_some((last.pid, last.starttime))
}

/// A backend that is not the front's own process lists tools: `backend_pid` is that
/// backend's pid, which a hot update may retire before the client lists again.
#[cfg(any(test, feature = "test-support"))]
pub fn note_listed_by_backend_for_test(cas_root: &Path, request_id: &str, backend_pid: u32) {
    if !request_id.starts_with(FRONT_PROBE_PREFIX)
        && let (Ok(session), Ok(worker)) = (std::env::var("CAS_FACTORY_SESSION"), std::env::var("CAS_AGENT_NAME"))
    {
        record_from_environment_as(cas_root, &session, &worker, backend_pid);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn path_for_test(cas_root: &Path, session: &str, worker: &str) -> PathBuf {
    marker(cas_root, session, worker).expect("fixture names are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn age_marker(root: &Path) {
        let path = path_for_test(root, "session", "worker");
        let at = std::time::SystemTime::now() - LISTING_DEADLINE - Duration::from_secs(1);
        OpenOptions::new().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// GH #2564: a client that never lists tools stops holding its worker's wakes
    /// after the deadline; one that listed and then lost every front stays held.
    #[test]
    fn a_launch_that_never_lists_is_released_after_the_deadline_gh_2564() {
        let root = tempfile::tempdir().unwrap();
        let ready = |alive: bool| tools_listed(root.path(), "session", "worker", move |_| alive);

        await_listing(root.path(), "session", "worker");
        assert!(!ready(false), "a fresh awaiting launch is held");
        age_marker(root.path());
        assert!(ready(false), "an awaiting launch past the deadline is released");

        await_launch_listing(root.path(), "session", "worker", "launch").unwrap();
        assert!(!ready(false), "a fresh stamped launch is held");
        age_marker(root.path());
        assert!(ready(false), "a stamped launch past the deadline is released");

        await_launch_listing(root.path(), "session", "worker", "launch").unwrap();
        record_listing(root.path(), "session", "worker", Some("launch"), std::process::id()).unwrap();
        assert!(ready(true));
        age_marker(root.path());
        assert!(!ready(false), "a listed launch whose fronts are all gone is not released by age");
    }
}
