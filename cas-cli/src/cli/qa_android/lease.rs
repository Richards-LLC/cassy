//! Exclusive emulator leases on console ports 5554, 5556, … 5584.

use crate::bounded_process::{Command, Deadline, run_command_cancellable};
use crate::mcp::tools::service::server_ops::{
    ANDROID_EMULATOR_PREFIX, android_tmp_root, stop_android_emulator,
};
use crate::ui::factory::server_registry::{self, RegisteredServer, ServerSpec, ServerState};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set by SIGINT, SIGTERM or SIGHUP while a boot is in progress.
static CANCELLED: AtomicBool = AtomicBool::new(false);

extern "C" fn cancel(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Release);
}

/// A cancelled boot must reap its emulator, so the default "die now" is replaced.
fn reap_on_cancel() {
    let handler = cancel as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe { libc::signal(signal, handler) };
    }
}

pub struct Sdk {
    root: PathBuf,
    pub adb: PathBuf,
    emulator: PathBuf,
}

impl Sdk {
    pub fn find() -> Result<Self> {
        let home = dirs::home_dir().unwrap_or_default();
        ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter()
            .filter_map(|name| std::env::var_os(name).map(PathBuf::from))
            .chain(["Android/Sdk", "android-sdk", "Library/Android/sdk"].map(|dir| home.join(dir)))
            .map(|root| Self { adb: root.join("platform-tools/adb"), emulator: root.join("emulator/emulator"), root })
            .find(|sdk| sdk.adb.is_file() && sdk.emulator.is_file())
            .context("No Android SDK with platform-tools and emulator; set ANDROID_HOME")
    }

    pub fn avds(&self) -> Result<Vec<String>> {
        let out = run(Command::new(&self.emulator).arg("-list-avds"), Duration::from_secs(20))?;
        Ok(String::from_utf8_lossy(&out).lines()
            .filter(|line| valid_name(line))
            .map(str::to_owned).collect())
    }

    /// The newest installed aapt2.
    pub fn aapt2(&self) -> Result<PathBuf> {
        let mut tools: Vec<PathBuf> = std::fs::read_dir(self.root.join("build-tools")).into_iter().flatten().flatten()
            .map(|version| version.path().join("aapt2")).filter(|path| path.is_file()).collect();
        tools.sort();
        tools.pop().context("no aapt2 under the SDK's build-tools")
    }

    /// Emulator console command; the console answers `OK` or `KO: <why>`.
    fn console(&self, serial: &str, args: &[&str]) -> Result<()> {
        let out = run(Command::new(&self.adb).args(["-s", serial, "emu"]).args(args), Duration::from_secs(120))?;
        let out = String::from_utf8_lossy(&out);
        ensure!(!out.contains("KO:"), "{}", out.trim());
        Ok(())
    }

    fn booted(&self, serial: &str) -> bool {
        run(Command::new(&self.adb).args(["-s", serial, "shell", "getprop", "sys.boot_completed"]), Duration::from_secs(5))
            .is_ok_and(|out| out.trim_ascii() == b"1")
    }
}

/// Run with a deadline and return stdout; a non-zero exit carries both streams.
pub fn run(command: &mut Command, limit: Duration) -> Result<Vec<u8>> {
    let output = run_command_cancellable(command, Deadline::after(limit), limit, Stdio::null(), Some(&CANCELLED))
        .map_err(|error| anyhow::anyhow!("{command:?}: {error:?}"))?;
    ensure!(output.status.success(), "{command:?} failed: {}{}",
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Ok(output.stdout)
}

/// AVD and snapshot names reach a shell and a console, so keep to a plain charset.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

pub struct Request {
    pub avd: String,
    pub snapshot: Option<String>,
    pub writable: bool,
    pub owner: Owner,
    pub timeout: Duration,
}

/// Who may drive a lease, and the task whose end releases it.
pub struct Owner {
    task: Option<String>,
    worker: Option<String>,
    session: Option<String>,
    agent: Option<String>,
}

impl Owner {
    pub fn caller(task: Option<String>) -> Self {
        Self { task, worker: env("CAS_AGENT_NAME"), session: env("CAS_FACTORY_SESSION"), agent: env("CAS_SESSION_ID") }
    }

    fn of(record: &RegisteredServer) -> Self {
        Self {
            task: record.owner_task.clone(),
            worker: record.owner_worker.clone(),
            session: record.factory_session.clone(),
            agent: record.owner_agent_id.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Lease {
    pub serial: String,
    port: u16,
    pid: u32,
    avd: String,
    writable: bool,
    task: Option<String>,
    worker: Option<String>,
}

impl Lease {
    fn of(record: &RegisteredServer) -> Option<Self> {
        let emulator = Emulator::parse(&record.command)?;
        Some(Self {
            serial: format!("emulator-{}", emulator.port),
            port: emulator.port,
            pid: record.pid,
            avd: emulator.avd,
            writable: emulator.writable,
            task: record.owner_task.clone(),
            worker: record.owner_worker.clone(),
        })
    }

    pub fn line(&self) -> String {
        format!("{} {} pid {} task {} worker {}", self.avd,
            if self.writable { "writable" } else { "read-only" }, self.pid,
            self.task.as_deref().unwrap_or("-"), self.worker.as_deref().unwrap_or("-"))
    }
}

/// What an emulator command line claims, whoever started it.
struct Emulator {
    port: u16,
    avd: String,
    writable: bool,
}

impl Emulator {
    fn parse(command: &str) -> Option<Self> {
        // A record quotes its paths, which may hold spaces; a process table does not.
        let words = shell_words::split(command)
            .unwrap_or_else(|_| command.split_whitespace().map(str::to_owned).collect());
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        if !words.iter().any(|word| word.ends_with("/emulator") || *word == "emulator" || word.contains("qemu-system-")) {
            return None;
        }
        let after = |flag: &str| words.iter().position(|word| *word == flag).and_then(|at| words.get(at + 1));
        Some(Self {
            avd: after("-avd").map(|avd| avd.to_string())
                .or_else(|| words.iter().find_map(|word| word.strip_prefix('@')).map(str::to_owned))?,
            // Without -port the emulator picks its own; the bind probe covers that one.
            port: after("-port").and_then(|port| port.parse().ok()).unwrap_or(0),
            writable: !words.contains(&"-read-only"),
        })
    }
}

/// The last index shown for the emulator on `port`.
pub fn screen_state(root: &Path, port: &str) -> PathBuf {
    root.join("android").join(format!("screen-{port}.json"))
}

fn records(root: &Path) -> Result<Vec<RegisteredServer>> {
    // An emulator that crashed left its overlays, and maybe helpers in its cgroup.
    for record in server_registry::list(root)? {
        if record.name.starts_with(ANDROID_EMULATOR_PREFIX) && record.state != ServerState::Stopped
            && server_registry::liveness(&record) == server_registry::ServerLiveness::Gone
        {
            stop_android_emulator(root, &record).with_context(|| format!("clean up crashed {}", record.name))?;
        }
    }
    Ok(server_registry::refresh(root)?.into_iter()
        .filter(|record| record.state == ServerState::Running && record.name.starts_with(ANDROID_EMULATOR_PREFIX))
        .collect())
}

pub fn list(root: &Path) -> Result<Vec<Lease>> {
    Ok(records(root)?.iter().filter_map(Lease::of).collect())
}

/// The live lease behind `serial`, refused to a worker that does not own it.
pub fn held(root: &Path, serial: &str) -> Result<RegisteredServer> {
    let port = serial.strip_prefix("emulator-").unwrap_or(serial);
    let name = format!("{ANDROID_EMULATOR_PREFIX}{port}");
    let record = records(root)?.into_iter().find(|record| record.name == name)
        .with_context(|| format!("no live lease for {serial}; run cas qa android list"))?;
    if crate::harness_policy::is_worker_from_env() && record.owner_agent_id != env("CAS_SESSION_ID") {
        bail!("{serial} is leased by {}; lease your own emulator", record.owner_worker.as_deref().unwrap_or("another session"));
    }
    Ok(record)
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

pub fn acquire(root: &Path, sdk: &Sdk, request: &Request) -> Result<Lease> {
    ensure!(valid_name(&request.avd), "invalid AVD name {:?}", request.avd);
    let avds = sdk.avds()?;
    ensure!(avds.contains(&request.avd), "no AVD named {}; available: {}", request.avd, avds.join(", "));
    if let Some(name) = &request.snapshot {
        ensure!(valid_name(name), "invalid snapshot name {name:?}");
    }
    reap_on_cancel();
    let record = launch(root, sdk, request, None, &lock_host()?)?;
    finish_boot(root, sdk, &record, request)
}

/// From here every failure must reap the emulator that is already running.
fn finish_boot(root: &Path, sdk: &Sdk, record: &RegisteredServer, request: &Request) -> Result<Lease> {
    wait_for_boot(sdk, record, request)
        .and_then(|()| Lease::of(record).context("lease record has no emulator command"))
        .or_else(|error| {
            stop_android_emulator(root, record).with_context(|| format!("{error:#}; its emulator could not be reaped"))?;
            Err(error)
        })
}

/// Held while a port is chosen and its emulator starts. A new emulator is in
/// the process table before the lock drops, so the choice is exclusive across projects.
fn lock_host() -> Result<std::fs::File> {
    // SAFETY: getuid has no preconditions.
    let lock_path = std::env::temp_dir().join(format!("cas-android-emulators-{}.lock", unsafe { libc::getuid() }));
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}

/// Register an emulator on `port`, or on the first free one.
fn launch(root: &Path, sdk: &Sdk, request: &Request, port: Option<u16>, _lock: &std::fs::File) -> Result<RegisteredServer> {
    let running = || -> Vec<Emulator> {
        server_registry::process_snapshot().iter()
            .filter(|process| process.is_live())
            .filter_map(|process| Emulator::parse(&process.command))
            .collect()
    };
    if let Some(port) = port {
        // The emulator just stopped here takes a moment to unmap its guest and close its
        // sockets. Only a listener blocks the port: its old connections may linger.
        let listening = |port: u16| TcpStream::connect(("127.0.0.1", port)).is_ok();
        let deadline = Deadline::after(Duration::from_secs(20));
        while running().iter().any(|other| other.port == port) || listening(port) || listening(port + 1) {
            ensure!(!deadline.remaining().is_zero(), "port {port} is still in use by another emulator");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let running = running();
    if let Some(other) = running.iter().find(|other| other.avd == request.avd && (request.writable || other.writable)) {
        bail!("AVD {} is already running {} on port {}; a writable emulator must be alone on its AVD",
            request.avd, if other.writable { "writable" } else { "read-only" }, other.port);
    }
    let bindable = |port: u16| TcpListener::bind(("127.0.0.1", port)).is_ok();
    let port = match port {
        Some(port) => port,
        None => (5554..=5584).step_by(2)
            .find(|port| !running.iter().any(|other| other.port == *port) && bindable(*port) && bindable(port + 1))
            .context("all 16 emulator ports are in use; release a lease first")?,
    };

    let tmp_root = android_tmp_root(root);
    std::fs::create_dir_all(&tmp_root)?;
    // Deleted again if the emulator does not start.
    let tmp_dir = tempfile::Builder::new().prefix(&format!("{port}-")).tempdir_in(&tmp_root)?;
    let tmp = tmp_dir.path().to_path_buf();
    let _ = std::fs::remove_file(screen_state(root, &port.to_string()));
    let path = |path: &Path| shell_words::quote(&path.to_string_lossy()).into_owned();
    // Emulators share one netsimd through XDG_RUNTIME_DIR and crash when it goes,
    // so releasing the lease that started it would take the others down.
    // The registered process is a shell that outlives the emulator and then kills
    // their process group, so a helper such as netsimd cannot survive a crash or `emu kill`.
    let mut command = format!(
        "( ANDROID_HOME={} ANDROID_TMP={} XDG_RUNTIME_DIR={} {} -avd {} -port {port} -no-window -no-audio -no-boot-anim -no-snapshot-save -gpu swiftshader_indirect",
        path(&sdk.root), path(&tmp), path(&tmp), path(&sdk.emulator), request.avd);
    if !request.writable {
        command.push_str(" -read-only");
    }
    match &request.snapshot {
        Some(name) => command.push_str(&format!(" -snapshot {name}")),
        None => command.push_str(" -no-snapshot-load"),
    }
    command.push_str(" ; kill -KILL 0 )");
    let record = server_registry::start(root, &ServerSpec {
        name: format!("{ANDROID_EMULATOR_PREFIX}{port}"),
        command,
        cwd: tmp,
        expected_port: Some(port),
        owner_task: request.owner.task.clone(),
        owner_worker: request.owner.worker.clone(),
        factory_session: request.owner.session.clone(),
        owner_agent_id: request.owner.agent.clone(),
        shared: false,
    }).context("start the emulator")?;
    let _ = tmp_dir.keep();
    Ok(record)
}

fn wait_for_boot(sdk: &Sdk, record: &RegisteredServer, request: &Request) -> Result<()> {
    let serial = format!("emulator-{}", record.expected_port.unwrap_or_default());
    let deadline = Deadline::after(request.timeout);
    let log = || record.log_path.as_ref().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
    let fail = |why: &str| {
        let log = log();
        let tail: Vec<&str> = log.lines().rev().take(5).collect();
        anyhow::anyhow!("{serial} {why}\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
    };
    loop {
        let booted = sdk.booted(&serial);
        if CANCELLED.load(Ordering::Acquire) {
            bail!("cancelled; {serial} was stopped");
        }
        if server_registry::liveness(record) != server_registry::ServerLiveness::Live {
            return Err(fail("exited while booting"));
        }
        if booted {
            break;
        }
        if deadline.remaining().is_zero() {
            return Err(fail("did not boot in time"));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // A missing snapshot is only a log line: the emulator cold boots instead.
    if request.snapshot.is_some() && log().contains("Failed to load snapshot") {
        return Err(fail("could not restore the snapshot"));
    }
    Ok(())
}

pub fn release(root: &Path, sdk: &Sdk, record: &RegisteredServer) -> Result<()> {
    // A writable AVD's disks are the user's: let the emulator flush them first.
    if let Some(lease) = Lease::of(record).filter(|lease| lease.writable)
        && sdk.console(&lease.serial, &["kill"]).is_ok()
    {
        let deadline = Deadline::after(Duration::from_secs(15));
        while !server_registry::scope_survivors(record).is_empty() && !deadline.remaining().is_zero() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(stop_android_emulator(root, record)?)
}

pub fn snapshot_save(root: &Path, sdk: &Sdk, serial: &str, name: &str) -> Result<()> {
    ensure!(valid_name(name), "invalid snapshot name {name:?}");
    let lease = Lease::of(&held(root, serial)?).context("lease record has no emulator command")?;
    // The emulator refuses to save from a -read-only instance.
    ensure!(lease.writable, "{serial} is read-only; save from cas qa android lease --avd {} --writable", lease.avd);
    sdk.console(&lease.serial, &["avd", "snapshot", "save", name])
}

/// A writable emulator restores in place. A read-only one refuses that, so it
/// restarts from the snapshot on the same port under the same owner.
pub fn snapshot_load(root: &Path, sdk: &Sdk, serial: &str, name: &str) -> Result<()> {
    snapshot_load_with_lock(root, sdk, serial, name, || {
        reap_on_cancel();
        lock_host()
    })
}

fn snapshot_load_with_lock(
    root: &Path, sdk: &Sdk, serial: &str, name: &str,
    lock: impl FnOnce() -> Result<std::fs::File>,
) -> Result<()> {
    ensure!(valid_name(name), "invalid snapshot name {name:?}");
    let record = held(root, serial)?;
    let lease = Lease::of(&record).context("lease record has no emulator command")?;
    if lease.writable {
        return sdk.console(&lease.serial, &["avd", "snapshot", "load", name]);
    }
    // One lock spans stop and restart, so nobody else can take the port between them.
    let lock = lock()?;
    // Another restore may have replaced the emulator while this one waited.
    let record = held(root, serial)?;
    let current = Lease::of(&record).context("lease record has no emulator command")?;
    ensure!(current.avd == lease.avd && current.writable == lease.writable,
        "{serial} changed AVD or writable mode while waiting to load the snapshot");
    let request = Request {
        avd: lease.avd,
        snapshot: Some(name.to_owned()),
        writable: false,
        owner: Owner::of(&record),
        timeout: Duration::from_secs(180),
    };
    stop_android_emulator(root, &record)?;
    let restarted = launch(root, sdk, &request, Some(lease.port), &lock);
    drop(lock);
    restarted.and_then(|record| finish_boot(root, sdk, &record, &request))
        .map(drop).with_context(|| format!("{serial} was released"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn snapshot_load_preserves_a_replacement_lease_with_a_different_avd_or_mode() -> Result<()> {
        for (avd, mode) in [("different", "-read-only"), ("original", "")] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
            let serial = format!("emulator-{port}");
            let sdk = Sdk { root: root.into(), adb: root.join("adb"), emulator: root.join("emulator") };
            let start = |avd, mode| server_registry::start(root, &ServerSpec {
                name: format!("{ANDROID_EMULATOR_PREFIX}{port}"),
                command: format!("( exec sleep 60; : emulator -port {port} -avd {avd} {mode} )"),
                cwd: root.into(),
                expected_port: Some(port),
                owner_task: None,
                owner_worker: None,
                factory_session: None,
                owner_agent_id: env("CAS_SESSION_ID"),
                shared: false,
            });
            let original = start("original", "-read-only")?;
            let mut replacement = None;
            let result = snapshot_load_with_lock(root, &sdk, &serial, "warm", || {
                // Replace the lease after the first read and before the under-lock read.
                let lock = lock_host()?;
                stop_android_emulator(root, &original)?;
                replacement = Some(start(avd, mode)?);
                Ok(lock)
            });
            let Some(replacement) = replacement else {
                stop_android_emulator(root, &original)?;
                panic!("snapshot load never observed the replacement: {result:?}");
            };
            let liveness = server_registry::liveness(&replacement);
            let records = server_registry::list(root);
            stop_android_emulator(root, &replacement)?;

            assert_eq!(liveness, server_registry::ServerLiveness::Live, "{avd} {mode}: {result:?}");
            assert_eq!(records?.len(), 2, "snapshot load launched an emulator");
            assert!(result.is_err(), "snapshot load accepted the replacement");
        }
        Ok(())
    }
}
