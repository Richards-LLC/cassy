//! A worker's candidate request, built by the factory daemon.
//!
//! Workers never compile a candidate, and every hand-built one cost a
//! supervisor turn. `factory action=candidate_request` writes one file per task
//! here; a thread in the factory daemon builds them, one at a time, with the
//! same `cas qa candidate build` the supervisor runs, and tells the worker the
//! result directly. A newer request for a task overwrites its queued file, which
//! is the whole of supersession. The file queue needs no store worker, and the
//! job lanes are not used because their budgets are in seconds.

use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

const QUEUE_DIR: &str = "candidate-queue";
/// The daemon's own source checkout: the project's main checkout may be stale,
/// and a stale checkout runs a stale builder.
pub const BUILDER_CHECKOUT: &str = "candidate-builder";
const RUNNER_LOCK: &str = "runner.lock";
pub const RUNNER_HEARTBEAT: &str = "runner.heartbeat";
/// Written by a daemon whose own context cannot run the build sandbox.
const RUNNER_UNAVAILABLE: &str = "runner.unavailable";
const READY_PREFIX: &str = "Candidate ready for ";
const FAILED_PREFIX: &str = "Candidate build FAILED for ";
const BUILD_ENVIRONMENT: [&str; 35] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CC",
    "CXX",
    "AR",
    "LD",
    "ZIG",
    "PKG_CONFIG_PATH",
    "LIBCLANG_PATH",
    "LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "OPENSSL_DIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const HEARTBEAT_FRESH: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(250);
const RETIRE_ROUNDS: usize = 20;
const RETIRE_ROUND_PAUSE: Duration = Duration::from_millis(50);
/// Set on one build's command and inherited by everything it starts.
const BUILD_TAG: &str = "CAS_CANDIDATE_BUILD";
const SANDBOX_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const FAILURE_TAIL_BYTES: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateRequest {
    pub task: String,
    pub revision: String,
    pub worker: String,
    pub factory_session: Option<String>,
    pub requested_at: DateTime<Utc>,
    #[serde(default)]
    pub admission_notice_sent: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Enqueued {
    Queued { superseded: Option<String> },
    AlreadyBuilding,
}

pub fn queue_dir(cas_root: &Path) -> PathBuf {
    cas_root.join(QUEUE_DIR)
}

pub fn queued_path(cas_root: &Path, task: &str) -> PathBuf {
    queue_dir(cas_root).join(format!("{task}.json"))
}

pub fn building_path(cas_root: &Path, task: &str) -> PathBuf {
    queue_dir(cas_root).join(format!("{task}.building"))
}

pub fn read_request(path: &Path) -> Result<CandidateRequest> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

/// Atomic, so the runner never reads a partial request.
fn write_request(path: &Path, request: &CandidateRequest) -> Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, serde_json::to_vec(request)?)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

pub fn enqueue(cas_root: &Path, request: &CandidateRequest) -> Result<Enqueued> {
    let _queue = hold_queue_lock(cas_root)?;
    let building = read_request(&building_path(cas_root, &request.task)).ok();
    let path = queued_path(cas_root, &request.task);
    let previous = read_request(&path).ok();
    if previous.is_none() && building.is_some_and(|building| building.revision == request.revision)
    {
        return Ok(Enqueued::AlreadyBuilding);
    }
    write_request(&path, request)?;
    Ok(Enqueued::Queued {
        superseded: previous
            .map(|previous| previous.revision)
            .filter(|revision| revision != &request.revision),
    })
}

/// The notice kind of one of the runner's fixed result texts, for a durable
/// queue row that predates its daemon stamp.
pub fn notice_kind(text: &str) -> Option<&'static str> {
    let text = text.trim_start();
    if text.starts_with(READY_PREFIX) {
        Some("candidate_ready")
    } else if text.starts_with(FAILED_PREFIX) {
        Some("candidate_build_failed")
    } else if text.starts_with("Candidate for ") && text.contains(" is queued and waiting for build admission") {
        Some("candidate_queued")
    } else {
        None
    }
}

/// True when a daemon's runner has shown life recently. Without this a request
/// to a daemon that predates the queue would wait forever in silence.
pub fn runner_is_live(cas_root: &Path) -> bool {
    std::fs::metadata(queue_dir(cas_root).join(RUNNER_HEARTBEAT))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age < HEARTBEAT_FRESH)
}

/// Pending work belongs to the exact worker registration's factory session.
/// A stale request without a live runner cannot mute an idle alert forever.
pub fn worker_build_pending(cas_root: &Path, worker: &str, session: Option<&str>) -> bool {
    if !runner_is_live(cas_root) { return false; }
    std::fs::read_dir(queue_dir(cas_root)).ok().into_iter().flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json" || ext == "building"))
        .filter_map(|entry| read_request(&entry.path()).ok())
        .any(|request| request.worker == worker && request.factory_session.as_deref() == session)
}

fn mark_runner_live(cas_root: &Path) -> Result<()> {
    std::fs::create_dir_all(queue_dir(cas_root))?;
    std::fs::write(
        queue_dir(cas_root).join(RUNNER_HEARTBEAT),
        Utc::now().to_rfc3339(),
    )?;
    Ok(())
}

/// The one-build-at-a-time lock, per machine rather than per project.
pub(crate) fn machine_lock_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home directory for the candidate build lock")?
        .join(".cas/candidate-build.lock"))
}

pub fn open_lock(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Rust opens with O_CLOEXEC, so a build's children never hold this lock.
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

/// Request writers and the runner serialize short read/modify/rename operations.
/// Never hold this across admission or a build: workers can supersede either.
fn hold_queue_lock(cas_root: &Path) -> Result<std::fs::File> {
    let lock = open_lock(&queue_dir(cas_root).join("requests.lock"))?;
    lock.lock_exclusive()?;
    Ok(lock)
}

fn mark_admission_notice(cas_root: &Path, observed: &CandidateRequest) -> Result<bool> {
    let _queue = hold_queue_lock(cas_root)?;
    let path = queued_path(cas_root, &observed.task);
    let mut current = read_request(&path)?;
    if current.revision != observed.revision
        || current.requested_at != observed.requested_at
        || current.worker != observed.worker
        || current.factory_session != observed.factory_session
        || current.admission_notice_sent
    {
        return Ok(false);
    }
    current.admission_notice_sent = true;
    write_request(&path, &current)?;
    Ok(true)
}

/// Held by `cas qa candidate build` itself, so a supervisor's direct build and
/// a queued one still run one at a time. Waits rather than refuses.
pub fn hold_machine_build_lock() -> Result<std::fs::File> {
    let lock = open_lock(&machine_lock_path()?)?;
    if lock.try_lock_exclusive().is_err() {
        eprintln!("Waiting for another candidate build on this machine to finish");
        lock.lock_exclusive()?;
    }
    Ok(lock)
}

pub fn machine_lock_is_free() -> Result<bool> {
    let lock = open_lock(&machine_lock_path()?)?;
    Ok(lock.try_lock_exclusive().is_ok())
}

fn git(program: &Path, repo: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new(program);
    command
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .with_context(|| format!("run git {}", args.join(" ")))?;
    let deadline = Instant::now() + FETCH_TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            stop_child(&mut child)?;
            bail!("git {} timed out", args.join(" "));
        }
        std::thread::sleep(CHILD_POLL_INTERVAL);
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A hung remote must not stop the queue; the last fetched tip still builds.
fn fetch_bounded(program: &Path, repo: &Path, branch: &str) -> Result<()> {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let mut command = Command::new(program);
    command
        .arg("-C")
        .arg(repo)
        .args(["fetch", "--quiet", "origin", refspec.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let deadline = Instant::now() + FETCH_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            bail!("git fetch origin {branch} exited {status}");
        }
        if Instant::now() >= deadline {
            stop_child(&mut child)?;
            bail!("git fetch origin {branch} timed out");
        }
        std::thread::sleep(CHILD_POLL_INTERVAL);
    }
}

/// The leader is still owned and unreaped when its group is signalled. For a
/// sandboxed build, killing its PID-namespace init also kills detached sessions
/// (ChildScope starts npm/Cargo in new sessions, outside this process group).
fn stop_child(child: &mut std::process::Child) -> Result<()> {
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    child.kill()?;
    child.wait()?;
    Ok(())
}

/// Seatbelt has no PID namespace, so a build's descendants outlive it unless
/// they are found. Descendants first, while the leader still parents them; then
/// the leader; then whatever it started in between.
fn stop_build(child: &mut std::process::Child, tag: &str) -> Result<()> {
    retire_build(Some(child.id()), tag);
    stop_child(child)?;
    retire_build(None, tag);
    Ok(())
}

/// Kills what a build left running until none is left, a few rounds at most,
/// since a survivor may fork again before it dies.
fn retire_build(leader: Option<u32>, tag: &str) {
    #[cfg(unix)]
    {
        for _ in 0..RETIRE_ROUNDS {
            let survivors = build_processes(leader, tag);
            if survivors.is_empty() {
                return;
            }
            for pid in survivors {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            std::thread::sleep(RETIRE_ROUND_PAUSE);
        }
    }
    #[cfg(not(unix))]
    let _ = (leader, tag);
}

/// The running processes of one build, from one read of the process table: those
/// carrying its tag, the leader's descendants, and theirs. A descendant whose
/// parent exited leaves the tree but keeps the environment it inherited, so the
/// tag finds it. A process that scrubs its environment, or a system binary whose
/// environment macOS withholds from `ps`, is found only while its parent lives.
#[cfg(unix)]
fn build_processes(leader: Option<u32>, tag: &str) -> Vec<libc::pid_t> {
    // An empty id would match every process on the host.
    if tag.len() <= BUILD_TAG.len() + 1 {
        return Vec::new();
    }
    let flags = if cfg!(target_os = "macos") { "-axwwE" } else { "axwwe" };
    let Ok(table) = Command::new("ps")
        .args([flags, "-o", "pid=,ppid=,stat=,command="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let table = String::from_utf8_lossy(&table.stdout);
    let mut rows = Vec::new();
    for line in table.lines() {
        let mut fields = line.split_whitespace();
        let (Some(Ok(pid)), Some(Ok(ppid)), Some(stat)) = (
            fields.next().map(str::parse::<libc::pid_t>),
            fields.next().map(str::parse::<libc::pid_t>),
            fields.next(),
        ) else {
            continue;
        };
        if !stat.starts_with('Z') {
            rows.push((pid, ppid, line.contains(tag)));
        }
    }
    let leader = leader.map(|pid| pid as libc::pid_t);
    let mut found: Vec<libc::pid_t> = leader.into_iter().collect();
    found.extend(rows.iter().filter(|row| row.2).map(|row| row.0));
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        next += 1;
        for (pid, _, _) in rows.iter().filter(|row| row.1 == parent) {
            if !found.contains(pid) {
                found.push(*pid);
            }
        }
    }
    let ours = std::process::id() as libc::pid_t;
    found.retain(|pid| *pid > 1 && *pid != ours && Some(*pid) != leader);
    found
}

/// Uses the worker's credential-store policy on every host. Linux adds a private
/// PID namespace, so every build descendant, including a new session, dies with
/// the sandbox; macOS relies on `stop_build` to find them.
pub fn sandboxed_builder_command(program: &Path) -> Result<Command> {
    let os = std::env::consts::OS;
    sandboxed_command(os, sandbox_tool(os), program)
}

/// The sandbox binary of a host: bubblewrap on Linux, the system's Seatbelt on
/// macOS, named absolutely so nothing earlier on PATH can stand in for it.
fn sandbox_tool(os: &str) -> &'static str {
    if os == "macos" { "/usr/bin/sandbox-exec" } else { "bwrap" }
}

/// bwrap execs the program itself, so `/proc/self/exe` would name bwrap there.
/// The sandbox's private /proc also hides the daemon's own PID, so a path is the
/// only way in. After `cas update` replaced the daemon's binary, that path holds
/// the update, which builds a candidate just the same.
fn sandbox_visible_program(program: &Path) -> Result<PathBuf> {
    if !program.starts_with("/proc") {
        return Ok(program.to_path_buf());
    }
    let target = std::fs::read_link(program)
        .with_context(|| format!("resolve the builder at {}", program.display()))?;
    let target = Application.strip_deleted_suffix(target);
    if !target.is_file() {
        bail!(
            "the daemon's binary is gone from {}; restart the factory daemon",
            target.display()
        );
    }
    Ok(target)
}

/// Every operator credential store a build must not see, each with its resolved
/// path beside it, because both sandboxes match a store by the path it resolves to.
fn credential_stores() -> Vec<PathBuf> {
    let mut stores =
        cas_pty::store_isolation::operator_credential_stores(|name| std::env::var_os(name));
    for store in stores.clone() {
        if let Ok(resolved) = store.canonicalize() {
            if !stores.contains(&resolved) {
                stores.push(resolved);
            }
        }
    }
    stores
}

fn sandboxed_command(os: &str, tool: &str, program: &Path) -> Result<Command> {
    match os {
        "linux" => bubblewrap_command(tool, program),
        "macos" => Ok(seatbelt_command(tool, program)),
        other => bail!(
            "queued candidate builds need Linux bubblewrap or macOS Seatbelt isolation, which {other} does not have"
        ),
    }
}

fn bubblewrap_command(bwrap: &str, program: &Path) -> Result<Command> {
    let program = sandbox_visible_program(program)?;
    let mut command = Command::new(bwrap);
    command.args([
        "--dev-bind",
        "/",
        "/",
        "--unshare-user",
        "--unshare-pid",
        "--proc",
        "/proc",
        "--die-with-parent",
    ]);
    for store in credential_stores() {
        match std::fs::metadata(&store) {
            Ok(metadata) if metadata.is_dir() => {
                command
                    .arg("--tmpfs")
                    .arg(&store)
                    .arg("--remount-ro")
                    .arg(&store);
            }
            Ok(_) => {
                command.args(["--ro-bind", "/dev/null"]).arg(&store);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect a candidate credential-store mask"),
        }
    }
    command.arg("--").arg(&program);
    Ok(command)
}

/// The macOS counterpart of the bubblewrap mask: everything else, network
/// included, stays as the daemon sees it. A store is denied for reading and
/// writing, and its path travels as a `-D` parameter, never as profile text.
fn seatbelt_command(sandbox_exec: &str, program: &Path) -> Command {
    let mut command = Command::new(sandbox_exec);
    let mut profile = String::from("(version 1)\n(allow default)\n");
    for (index, store) in credential_stores().iter().enumerate() {
        let mut definition = std::ffi::OsString::from(format!("STORE{index}="));
        definition.push(store);
        command.arg("-D").arg(definition);
        profile.push_str(&format!(
            "(deny file-read* file-write* (subpath (param \"STORE{index}\")))\n"
        ));
    }
    command.arg("-p").arg(profile).arg(program);
    command
}

/// Compilation needs tools, caches and locale, never daemon identity, API
/// tokens, SSH agents or arbitrary inherited provider variables.
fn allow_build_environment(command: &mut Command) {
    command.env_clear();
    for name in BUILD_ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

/// Why this process cannot run a queued build, tried with the build's own argv
/// and environment. Only the daemon's answer counts: a worker's `cas serve` is
/// usually confined in ways the daemon is not.
pub fn sandbox_problem(os: &str, tool: &str, program: &Path) -> Option<String> {
    let mut probe = match sandboxed_command(os, tool, program) {
        Ok(probe) => probe,
        Err(error) => return Some(format!("{error:#}")),
    };
    allow_build_environment(&mut probe);
    probe.arg("--version");
    let output = run_sandbox_probe(probe, |started| started.elapsed());
    let name = if os == "macos" {
        "Seatbelt (`sandbox-exec`)"
    } else {
        "bubblewrap (`bwrap`)"
    };
    match output {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(format!(
            "the factory daemon cannot start its build sandbox: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Some(format!("{name} is not installed on this host"))
        }
        Err(error) => Some(format!("could not run {name}: {error}")),
    }
}

/// A regular file keeps stderr from filling a pipe or waiting on a descendant.
fn run_sandbox_probe(
    mut probe: Command,
    elapsed: fn(Instant) -> Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::{Read, Seek};
    let mut stderr = tempfile::tempfile()?;
    probe
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr.try_clone()?);
    #[cfg(unix)]
    probe.process_group(0);
    let mut child = probe.spawn()?;
    let started = Instant::now();
    let status = loop {
        if elapsed(started) >= SANDBOX_PROBE_TIMEOUT {
            stop_child(&mut child).map_err(std::io::Error::other)?;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "sandbox probe timed out after 5 seconds",
            ));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(CHILD_POLL_INTERVAL);
    };
    stderr.rewind()?;
    let mut error = Vec::new();
    stderr
        .take(FAILURE_TAIL_BYTES as u64)
        .read_to_end(&mut error)?;
    Ok(std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: error,
    })
}

fn initialize_runner(
    cas_root: &Path,
    probe: impl FnOnce() -> Option<String>,
) -> Result<Option<(RunnerHeartbeat, std::fs::File)>> {
    std::fs::create_dir_all(queue_dir(cas_root))?;
    let lock = open_lock(&queue_dir(cas_root).join(RUNNER_LOCK))?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(None);
    }
    // Only the owner may publish either liveness or sandbox availability.
    let heartbeat = RunnerHeartbeat::start(cas_root, HEARTBEAT_INTERVAL)?;
    let problem = probe();
    record_sandbox_state(cas_root, problem.as_deref())?;
    Ok(Some((heartbeat, lock)))
}

fn record_sandbox_state(cas_root: &Path, problem: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(queue_dir(cas_root))?;
    let marker = queue_dir(cas_root).join(RUNNER_UNAVAILABLE);
    match problem {
        Some(problem) => std::fs::write(marker, problem)?,
        None => match std::fs::remove_file(marker) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        },
    }
    Ok(())
}

/// What the running daemon recorded about its own sandbox, if it cannot build.
pub fn sandbox_refusal(cas_root: &Path) -> Option<String> {
    std::fs::read_to_string(queue_dir(cas_root).join(RUNNER_UNAVAILABLE)).ok()
}

/// Preparation can block in fetch or worktree setup. Its heartbeat must not
/// depend on reaching the compiler's polling loop.
struct RunnerHeartbeat {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RunnerHeartbeat {
    fn start(cas_root: &Path, interval: Duration) -> Result<Self> {
        mark_runner_live(cas_root)?;
        let root = cas_root.to_path_buf();
        let (stop, receiver) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("cas-candidate-heartbeat".into())
            .spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    receiver.recv_timeout(interval.max(Duration::from_millis(1)))
                {
                    let _ = mark_runner_live(&root);
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for RunnerHeartbeat {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Bring the daemon's own checkout to the default branch tip, and return it.
fn refresh_builder_checkout(cas_root: &Path, program: &Path) -> Result<PathBuf> {
    let project = cas_root
        .parent()
        .context("the Cassy root has no project directory")?;
    let branch = git(
        program,
        project,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .ok()
    .and_then(|name| name.strip_prefix("origin/").map(str::to_owned))
    .unwrap_or_else(|| "main".to_owned());
    if let Err(error) = fetch_bounded(program, project, &branch) {
        tracing::warn!(%error, "candidate builder uses the last fetched source tip");
    }
    let remote = format!("refs/remotes/origin/{branch}^{{commit}}");
    let local = format!("refs/heads/{branch}^{{commit}}");
    let tip = [remote.as_str(), local.as_str(), "HEAD^{commit}"]
        .iter()
        .find_map(|name| {
            git(
                program,
                project,
                &["rev-parse", "--verify", "--quiet", name],
            )
            .ok()
        })
        .context("no source tip to build the candidate builder from")?;
    let checkout = cas_root.join(BUILDER_CHECKOUT);
    if checkout.join(".git").exists() {
        git(
            program,
            &checkout,
            &["checkout", "--quiet", "--detach", "--force", &tip],
        )?;
        git(program, &checkout, &["clean", "-fdq"])?;
    } else {
        // --force reclaims a registration whose directory was deleted.
        let path = checkout.display().to_string();
        git(
            program,
            project,
            &[
                "worktree", "add", "--quiet", "--detach", "--force", &path, &tip,
            ],
        )?;
    }
    Ok(checkout)
}

/// What took the machine's builder slot; dropped when the build ends.
pub(crate) type BuilderAdmission = Result<std::fs::File, String>;

pub struct Runner {
    pub cas_root: PathBuf,
    pub program: PathBuf,
    pub shutdown: Arc<AtomicBool>,
    pub admit: fn(&Path) -> BuilderAdmission,
    build_elapsed: fn(Instant) -> Duration,
    heartbeat_interval: Duration,
    git_program: PathBuf,
    build_command: fn(&Path) -> Result<Command>,
}

/// The fields of `cas qa candidate build --json`.
#[derive(Debug, Deserialize)]
struct BuiltCandidate {
    candidate_dir: PathBuf,
    receipt_file: PathBuf,
    revision: String,
    version: String,
    sha256: String,
}

impl Runner {
    fn notify(&self, request: &CandidateRequest, summary: &str, message: &str) {
        // The runner lives in the factory daemon, so its rows carry daemon
        // provenance; an unstamped row is recorded as an unknown wake.
        let sent = crate::store::open_prompt_queue_store(&self.cas_root).and_then(|queue| {
            Ok(queue.enqueue_urgent_with_outcome(
                "director",
                &request.worker,
                message,
                request.factory_session.as_deref(),
                Some(summary),
                None,
                false,
                Some(&cas_store::QueueOrigin::Daemon),
            )?)
        });
        match sent {
            Ok(_) => cas_runtime::factory_session::wake_daemon_after_enqueue(
                &self.cas_root,
            ),
            Err(error) => tracing::warn!(%error, %message, "could not deliver a candidate result"),
        }
    }

    pub fn queued(&self) -> Vec<CandidateRequest> {
        let Ok(entries) = std::fs::read_dir(queue_dir(&self.cas_root)) else {
            return Vec::new();
        };
        let mut requests: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .filter_map(|path| read_request(&path).ok())
            .collect();
        requests.sort_by_key(|request| request.requested_at);
        requests
    }

    /// A claim left by a daemon that died goes back in line, unless a newer
    /// request already replaced it. A build that survived its daemon published
    /// its candidate, so the retry only reports that receipt.
    fn requeue_orphans(&self) -> Result<()> {
        let _queue = hold_queue_lock(&self.cas_root)?;
        let Ok(entries) = std::fs::read_dir(queue_dir(&self.cas_root)) else {
            return Ok(());
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path
                .extension()
                .is_none_or(|extension| extension != "building")
            {
                continue;
            }
            let queued = path.with_extension("json");
            if queued.exists() {
                std::fs::remove_file(&path)?;
            } else {
                std::fs::rename(&path, &queued)?;
            }
        }
        Ok(())
    }

    /// Test entry point; the daemon retains this lock for its entire runner.
    #[cfg(any(test, feature = "test-support"))]
    pub fn run_next(&self) -> Result<bool> {
        let dir = queue_dir(&self.cas_root);
        if !dir.is_dir() {
            return Ok(false);
        }
        let runner_lock = open_lock(&dir.join(RUNNER_LOCK))?;
        if runner_lock.try_lock_exclusive().is_err() {
            return Ok(false);
        }
        self.run_next_owned()
    }

    /// Build the oldest request while the caller holds the runner lock.
    #[cfg(any(test, feature = "test-support"))]
    fn run_next_owned(&self) -> Result<bool> {
        self.run_next_unless_idle(&mut None)
    }

    /// Only this runner builds, so a queue directory unchanged since a pass
    /// found it empty holds no request and no orphaned claim: skip the pass.
    fn run_next_unless_idle(&self, idle: &mut Option<crate::fs_stamp::Stamp>) -> Result<bool> {
        let stamp = crate::fs_stamp::settled(&queue_dir(&self.cas_root));
        if stamp.is_some() && *idle == stamp {
            return Ok(false);
        }
        *idle = None;
        self.requeue_orphans()?;
        let Some(request) = self.queued().into_iter().next() else {
            *idle = stamp;
            return Ok(false);
        };
        if !machine_lock_is_free()? {
            return Ok(false);
        }
        let slot = match (self.admit)(&self.cas_root) {
            Ok(slot) => slot,
            Err(reason) => {
                if mark_admission_notice(&self.cas_root, &request)? {
                    self.notify(
                        &request,
                        "Candidate queued, waiting for build admission",
                        &format!(
                            "Candidate for {} at {} is queued and waiting for build admission: {reason}. \
                             It starts on its own; you need do nothing.",
                            request.task, request.revision
                        ),
                    );
                }
                return Ok(false);
            }
        };
        let claim = building_path(&self.cas_root, &request.task);
        // Re-read through the rename: a newer request may have just replaced it.
        let request = {
            let _queue = hold_queue_lock(&self.cas_root)?;
            std::fs::rename(queued_path(&self.cas_root, &request.task), &claim)?;
            read_request(&claim)?
        };
        let started = Instant::now();
        let outcome = self.build(&request);
        drop(slot);
        match outcome {
            BuildOutcome::Interrupted => return Ok(true),
            BuildOutcome::Built(built, log) => self.notify(
                &request,
                "Candidate ready",
                &format!(
                    "{READY_PREFIX}{}.\nPath: {}\nVersion: {}\nRevision: {}\nSHA-256: {}\nReceipt: {}\nLog: {}\n\
                     Built in {}s; {}s from your request.",
                    request.task,
                    built.candidate_dir.join("cas").display(),
                    built.version,
                    built.revision,
                    built.sha256,
                    built.receipt_file.display(),
                    log.display(),
                    started.elapsed().as_secs(),
                    (Utc::now() - request.requested_at).num_seconds(),
                ),
            ),
            BuildOutcome::Failed(error, log) => self.notify(
                &request,
                "Candidate build failed",
                &format!(
                    "{FAILED_PREFIX}{} at {}.\n{error}\nLog: {}",
                    request.task,
                    request.revision,
                    log.map_or_else(|| "none".to_owned(), |log| log.display().to_string()),
                ),
            ),
        }
        std::fs::remove_file(&claim)?;
        Ok(true)
    }

    fn build(&self, request: &CandidateRequest) -> BuildOutcome {
        let log = match Application.candidate_task_dir(&self.cas_root, &request.task).and_then(
            |dir| {
                std::fs::create_dir_all(&dir)?;
                Ok(dir.join(format!("candidate-build-{}.log", &request.revision[..12])))
            },
        ) {
            Ok(log) => log,
            Err(error) => return BuildOutcome::Failed(format!("{error:#}"), None),
        };
        match self.run_builder(request, &log) {
            Ok(outcome) => outcome,
            Err(error) => BuildOutcome::Failed(format!("{error:#}"), Some(log)),
        }
    }

    fn run_builder(&self, request: &CandidateRequest, log: &Path) -> Result<BuildOutcome> {
        let started = Instant::now();
        let _heartbeat = RunnerHeartbeat::start(&self.cas_root, self.heartbeat_interval)?;
        let checkout = refresh_builder_checkout(&self.cas_root, &self.git_program)?;
        let stdout_path = log.with_extension("json");
        let mut command = (self.build_command)(&self.program)?;
        command
            .args(["qa", "candidate", "build", "--task", request.task.as_str()])
            .args(["--rev", request.revision.as_str(), "--json"])
            .current_dir(&checkout)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path)?)
            .stderr(std::fs::File::create(log)?);
        allow_build_environment(&mut command);
        let build_id = uuid::Uuid::new_v4().to_string();
        let tag = format!("{BUILD_TAG}={build_id}");
        command.env(BUILD_TAG, &build_id);
        command.env("CAS_ROOT", &self.cas_root);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().context("start the candidate build")?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if self.shutdown.load(Ordering::Relaxed) {
                stop_build(&mut child, &tag)?;
                return Ok(BuildOutcome::Interrupted);
            }
            if (self.build_elapsed)(started) >= BUILD_TIMEOUT {
                stop_build(&mut child, &tag)?;
                return Ok(BuildOutcome::Failed(
                    format!(
                        "`cas qa candidate build` timed out after {}s:\n{}",
                        BUILD_TIMEOUT.as_secs(),
                        log_tail(log)
                    ),
                    Some(log.to_path_buf()),
                ));
            }
            std::thread::sleep(CHILD_POLL_INTERVAL);
        };
        retire_build(None, &tag);
        if !status.success() {
            return Ok(BuildOutcome::Failed(
                format!(
                    "`cas qa candidate build` exited {status}:\n{}",
                    log_tail(log)
                ),
                Some(log.to_path_buf()),
            ));
        }
        let stdout = std::fs::read_to_string(&stdout_path)?;
        let _ = std::fs::remove_file(&stdout_path);
        let built: BuiltCandidate = serde_json::from_str(
            stdout
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default(),
        )
        .with_context(|| format!("read the candidate receipt from {stdout:?}"))?;
        if built.revision != request.revision {
            bail!(
                "candidate receipt names {}, not {}",
                built.revision,
                request.revision
            );
        }
        Ok(BuildOutcome::Built(built, log.to_path_buf()))
    }
}

/// Seams for the `cas` application's tests, which drive a runner over a
/// stand-in builder. The daemon's runner comes only from [`spawn_runner`].
#[cfg(any(test, feature = "test-support"))]
impl Runner {
    pub fn for_test(
        cas_root: PathBuf,
        program: PathBuf,
        admit: fn(&Path) -> Result<std::fs::File, String>,
        build_command: fn(&Path) -> Result<Command>,
    ) -> Self {
        Self {
            cas_root,
            program,
            shutdown: Arc::new(AtomicBool::new(false)),
            admit,
            build_elapsed: |started| started.elapsed(),
            heartbeat_interval: HEARTBEAT_INTERVAL,
            git_program: PathBuf::from("git"),
            build_command,
        }
    }

    pub fn set_build_command(&mut self, build_command: fn(&Path) -> Result<Command>) {
        self.build_command = build_command;
    }

    pub fn set_build_elapsed(&mut self, build_elapsed: fn(Instant) -> Duration) {
        self.build_elapsed = build_elapsed;
    }

    pub fn set_git_program(&mut self, git_program: PathBuf) {
        self.git_program = git_program;
    }

    pub fn set_heartbeat_interval(&mut self, heartbeat_interval: Duration) {
        self.heartbeat_interval = heartbeat_interval;
    }
}

/// Seams for the `cas` application's tests: the runner's liveness and
/// sandbox markers, which only the runner that owns the lock publishes.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::path::Path;

    use anyhow::Result;

    /// Publish a runner heartbeat as the lock owner would.
    pub fn mark_runner_live(cas_root: &Path) -> Result<()> {
        super::mark_runner_live(cas_root)
    }

    /// Publish the sandbox probe's `problem`, or its absence.
    pub fn record_sandbox_state(cas_root: &Path, problem: Option<&str>) -> Result<()> {
        super::record_sandbox_state(cas_root, problem)
    }
}

/// Whether this host can run the build sandbox; prints why it skips when not.
#[cfg(any(test, feature = "test-support"))]
pub fn sandbox_available() -> bool {
    let probe = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "true"])
            .output()
    } else {
        Command::new("bwrap")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--unshare-user",
                "--unshare-pid",
                "--proc",
                "/proc",
                "--",
                "true",
            ])
            .output()
    };
    match probe {
        Ok(output) if output.status.success() => true,
        outcome => {
            let reason = match outcome {
                Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                Err(error) => error.to_string(),
            };
            eprintln!(
                "SKIP candidate sandbox/detached-session coverage: sandbox unavailable ({reason}); run on the supervisor host"
            );
            false
        }
    }
}

enum BuildOutcome {
    Built(BuiltCandidate, PathBuf),
    Failed(String, Option<PathBuf>),
    Interrupted,
}

fn log_tail(log: &Path) -> String {
    let text = String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned();
    let mut start = text.len().saturating_sub(FAILURE_TAIL_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].trim().to_owned()
}

/// Starts the queue's thread in a factory daemon. The handle is not joined: an
/// interrupted build's claim is requeued by the next daemon.
pub fn spawn_runner(
    cas_root: PathBuf,
    shutdown: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let program = match Application.provisioner_executable() {
        Ok(program) => program,
        Err(error) => {
            tracing::warn!(%error, "candidate builds disabled: this daemon cannot name its binary");
            return None;
        }
    };
    let runner = Runner {
        cas_root,
        program,
        shutdown,
        admit: crate::factory_worker_check::admit_daemon_build,
        build_elapsed: |started| started.elapsed(),
        heartbeat_interval: HEARTBEAT_INTERVAL,
        git_program: PathBuf::from("git"),
        build_command: sandboxed_builder_command,
    };
    std::thread::Builder::new()
        .name("cas-candidate-queue".to_string())
        .spawn(move || {
            // Other daemons wait without probing or changing the owner's marker.
            let _owner = loop {
                if runner.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                match initialize_runner(&runner.cas_root, || {
                    let os = std::env::consts::OS;
                    let problem = sandbox_problem(os, sandbox_tool(os), &runner.program);
                    if let Some(problem) = &problem {
                        tracing::warn!(%problem, "queued candidate builds are refused on this daemon");
                    }
                    problem
                }) {
                    Ok(Some(owner)) => break owner,
                    Ok(None) => std::thread::sleep(POLL_INTERVAL),
                    Err(error) => {
                        tracing::warn!(%error, "could not initialize the candidate runner");
                        return;
                    }
                }
            };
            let mut idle = None;
            while !runner.shutdown.load(Ordering::Relaxed) {
                if let Err(error) = runner.run_next_unless_idle(&mut idle) {
                    tracing::warn!(%error, "candidate queue pass failed");
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        })
        .ok()
}

use crate::host::Application;

pub trait CandidateQueueHooks {
    fn strip_deleted_suffix(&self, path: PathBuf) -> PathBuf;
    fn candidate_task_dir(&self, root: &Path, task: &str) -> anyhow::Result<PathBuf>;
    fn provisioner_executable(&self) -> anyhow::Result<PathBuf>;
}

#[cfg(test)]
#[path = "factory_candidate_queue_tests.rs"]
mod tests;
