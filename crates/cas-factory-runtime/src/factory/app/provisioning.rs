//! Killable worker provisioning. Every store, Git and filesystem operation
//! runs in a separate process group, including base resolution before checkout.

use super::{WorkerSpawnContext, WorkerSpawnResult, WorktreePrep};
use crate::factory::session::build_hash;
use anyhow::Context;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use cas_sessions::provisioner::*;

const BUILD_MISMATCH_FILE: &str = "build_mismatch.json";
const BUILD_ID_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProvisionBuildMismatch {
    pub daemon_build: String,
    pub provisioner_build: String,
    pub detail: String,
}

impl std::fmt::Display for ProvisionBuildMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ProvisionBuildMismatch {}

fn valid_build_hash_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.chars().any(char::is_whitespace))
    .then(|| trimmed.to_owned())
}

struct KillGroupOnDrop(Option<u32>);

impl Drop for KillGroupOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_group(pid);
        }
    }
}

pub(crate) async fn probe_build_hash_within(
    executable: &Path,
    deadline: Duration,
) -> anyhow::Result<String> {
    let mut sync_cmd = Command::new(executable);
    sync_cmd
        .arg("--internal-factory-build-id")
        .stdin(Stdio::null());
    #[cfg(unix)]
    sync_cmd.process_group(0);
    let mut command = crate::bounded_process::AsyncCommand::from(sync_cmd);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().with_context(|| {
        format!(
            "failed to inspect the factory executable at {}",
            executable.display()
        )
    })?;
    let output = tokio::time::timeout(deadline, async {
        let mut guard = KillGroupOnDrop(child.id());
        let output = child.wait_with_output().await;
        guard.0 = None;
        output
    })
    .await
    .with_context(|| {
        format!(
            "inspecting factory build ID of {} timed out after {}s",
            executable.display(),
            deadline.as_secs()
        )
    })?
    .with_context(|| {
        format!(
            "failed to inspect the factory executable at {}",
            executable.display()
        )
    })?;
    anyhow::ensure!(
        output.status.success(),
        "installed CAS executable at {} did not return its factory build ID (status {})",
        executable.display(),
        output.status
    );
    let stdout = String::from_utf8(output.stdout)
        .context("installed CAS executable returned a non-UTF-8 factory build ID")?;
    valid_build_hash_token(&stdout).ok_or_else(|| {
        anyhow::anyhow!("installed CAS executable returned an invalid factory build ID")
    })
}

fn recorded_build_mismatch(path: &Path) -> Option<ProvisionBuildMismatch> {
    let file = std::fs::File::open(path).ok()?;
    let mismatch: ProvisionBuildMismatch = serde_json::from_reader(file).ok()?;
    (mismatch.daemon_build == build_hash()
        && valid_build_hash_token(&mismatch.provisioner_build).is_some()
        && mismatch.provisioner_build != build_hash())
    .then_some(mismatch)
}

fn parse_older_provisioner_build_mismatch_stderr(
    path: &Path,
    expected_daemon: &str,
) -> Option<ProvisionBuildMismatch> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    let _ = file.take(8192).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let body = line
            .strip_prefix("factory provisioner failed: ")
            .unwrap_or(line);
        let Some(rest) = body.strip_prefix("provision_build_mismatch: daemon build ") else {
            continue;
        };
        let Some((daemon, rest)) = rest.split_once(" differs from provisioner build ") else {
            continue;
        };
        let provisioner = rest.split(';').next().unwrap_or("").trim();
        if daemon == expected_daemon
            && let Some(provisioner_build) = valid_build_hash_token(provisioner)
            && provisioner_build != expected_daemon
        {
            return Some(ProvisionBuildMismatch {
                daemon_build: expected_daemon.to_owned(),
                provisioner_build,
                detail: body.to_owned(),
            });
        }
    }
    None
}

fn detect_older_provisioner_build_mismatch(
    executable: &Path,
    job_dir: &Path,
    cancellation: &ProvisioningCancellation,
    started: Instant,
    timeout: Duration,
) -> Option<ProvisionBuildMismatch> {
    if cancellation.cancelled.load(Ordering::SeqCst) {
        return None;
    }
    let remaining = timeout.checked_sub(started.elapsed())?;
    if remaining.is_zero() {
        return None;
    }
    let out_path = job_dir.join("build-id.out");
    let probe_result = std::fs::File::create(&out_path).ok().and_then(|stdout| {
        let mut command = Command::new(executable);
        command
            .arg("--internal-factory-build-id")
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null());
        Some(run_command(
            command,
            cancellation,
            Instant::now(),
            remaining.min(BUILD_ID_PROBE_TIMEOUT),
        ))
    });
    if let Some(Ok(())) = probe_result {
        let raw = std::fs::read_to_string(&out_path).ok()?;
        if let Some(probed) = valid_build_hash_token(&raw) {
            if probed == build_hash() {
                return None;
            }
            return Some(ProvisionBuildMismatch {
                daemon_build: build_hash().into(),
                provisioner_build: probed.clone(),
                detail: format!(
                    "provision_build_mismatch: daemon build {} differs from provisioner build {probed}; run cas factory reexec after update",
                    build_hash()
                ),
            });
        }
    }
    if cancellation.cancelled.load(Ordering::SeqCst) {
        return None;
    }
    parse_older_provisioner_build_mismatch_stderr(&job_dir.join("stderr.log"), build_hash())
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ProvisionedWorker {
    pub result: WorkerSpawnResult,
    pub warnings: Vec<String>,
    pub base_provenance: Option<String>,
    pub receipt: String,
    #[serde(skip)]
    retirement: Option<RetirementGuard>,
}

impl ProvisionedWorker {
    pub fn retire(&self) {
        if let Some(guard) = &self.retirement {
            guard.cancellation.cancel();
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ProvisionerInput {
    build_hash: String,
    // Decode this only after checking the build, including after a macOS update.
    context: serde_json::Value,
}

/// cas-cef2: places a hard link to `source` at `pin` (a copy when a link is
/// impossible), staged beside it and renamed into place, so a concurrent
/// probe never runs a partial file. `cas update` swaps the installed binary
/// by rename, which leaves a linked inode untouched.
pub fn pin_executable(source: &Path, pin: &Path) -> std::io::Result<()> {
    let staged = staged_pin(pin)?;
    if std::fs::hard_link(source, &staged).is_err() {
        std::fs::copy(source, &staged)?;
    }
    std::fs::rename(&staged, pin)
}

/// cas-cef2 (Linux): pins by symlink to `/proc/<daemon pid>/exe`, which the
/// kernel resolves to the daemon's own image even after an update replaced
/// its path. Nothing is copied; the pin dangles once the daemon exits.
#[cfg(unix)]
pub fn pin_running_image(image: &Path, pin: &Path) -> std::io::Result<()> {
    let staged = staged_pin(pin)?;
    std::os::unix::fs::symlink(image, &staged)?;
    std::fs::rename(&staged, pin)
}

fn staged_pin(pin: &Path) -> std::io::Result<PathBuf> {
    let dir = pin
        .parent()
        .ok_or_else(|| std::io::Error::other("provisioner pin has no parent directory"))?;
    std::fs::create_dir_all(dir)?;
    let staged = dir.join(format!(".pin-{}.staged", std::process::id()));
    match std::fs::remove_file(&staged) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(staged),
    }
}

/// cas-cef2: pins the executable this daemon started from for `session_name`
/// and provisions every worker from it. Called once at daemon start, before
/// the session metadata names the daemon build.
pub fn pin_daemon_provisioner(session_name: &str) -> anyhow::Result<PathBuf> {
    let pin = crate::factory::session::provisioner_pin_path(session_name);
    #[cfg(target_os = "linux")]
    {
        let image = PathBuf::from(format!("/proc/{}/exe", std::process::id()));
        if image.exists() {
            pin_running_image(&image, &pin).with_context(|| {
                format!("failed to pin the factory provisioner at {}", pin.display())
            })?;
            let _ = PINNED_PROVISIONER.set(pin.clone());
            return Ok(pin);
        }
    }
    let source = strip_deleted_suffix(std::env::current_exe()?);
    pin_executable(&source, &pin)
        .with_context(|| format!("failed to pin the factory provisioner at {}", pin.display()))?;
    let _ = PINNED_PROVISIONER.set(pin.clone());
    Ok(pin)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CleanupPlan {
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    common_dir: PathBuf,
    previous_admin_dirs: Vec<PathBuf>,
}

impl CleanupPlan {
    fn capture(wt: &WorktreePrep) -> anyhow::Result<Option<Self>> {
        // Never retire a reused checkout or a branch owned before this spawn.
        if wt.worktree_path.exists()
            || crate::worktree::GitOperations::new(wt.repo_root.clone())
                .branch_exists(&wt.branch_name)?
        {
            return Ok(None);
        }
        let output = Command::new("git")
            .arg("-C")
            .arg(&wt.repo_root)
            .args(["rev-parse", "--git-common-dir"])
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "cannot resolve provisioning Git directory"
        );
        let common_dir = wt
            .repo_root
            .join(String::from_utf8(output.stdout)?.trim())
            .canonicalize()?;
        let previous_admin_dirs = std::fs::read_dir(common_dir.join("worktrees"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        Ok(Some(Self {
            repo: wt.repo_root.clone(),
            path: wt.worktree_path.clone(),
            branch: wt.branch_name.clone(),
            common_dir,
            previous_admin_dirs,
        }))
    }

    fn cleanup(self) -> String {
        // Only locks belonging to this fresh worker ref/admin directory may be removed.
        // Never touch shared index.lock, packed-refs.lock, or other workers' refs.
        if self.branch.starts_with("factory/")
            && Path::new(&self.branch)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            let _ = std::fs::remove_file(
                self.common_dir
                    .join("refs/heads")
                    .join(format!("{}.lock", self.branch)),
            );
        }
        let mut owned_admin = Vec::new();
        for entry in std::fs::read_dir(self.common_dir.join("worktrees"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            let admin = entry.path();
            if self.previous_admin_dirs.contains(&admin) {
                continue;
            }
            let binding = std::fs::read_to_string(admin.join("gitdir")).ok();
            if binding
                .as_ref()
                .is_some_and(|s| Path::new(s.trim()) == self.path.join(".git"))
                || (binding.is_none() && admin.file_name() == self.path.file_name())
            {
                let _ = std::fs::remove_file(admin.join("index.lock"));
                let _ = std::fs::remove_file(admin.join("HEAD.lock"));
                owned_admin.push(admin);
            }
        }
        let run = |args: &[&std::ffi::OsStr]| -> anyhow::Result<()> {
            let mut command = Command::new("git");
            command
                .arg("-C")
                .arg(&self.repo)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            run_command(
                command,
                &ProvisioningCancellation::default(),
                Instant::now(),
                Duration::from_secs(2),
            )
        };
        #[cfg(unix)]
        if self.path.is_dir()
            && let Err(error) = crate::factory_target_cache::owner::release_unlaunched_slot(&self.path)
        {
            tracing::warn!(path = %self.path.display(), %error, "could not release unlaunched build slot");
        }
        let remove = run(&[
            "worktree".as_ref(),
            "remove".as_ref(),
            "--force".as_ref(),
            self.path.as_os_str(),
        ]);
        if self.path.exists() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
        for admin in owned_admin {
            let _ = std::fs::remove_dir_all(admin);
        }
        let branch = run(&["branch".as_ref(), "-D".as_ref(), self.branch.as_ref()]);
        format!(
            "best-effort spawn cleanup: worktree={}, branch={}, path_remaining={}",
            if remove.is_ok() {
                "removed"
            } else {
                "pruned partial checkout"
            },
            if branch.is_ok() {
                "removed"
            } else {
                "absent or removal failed"
            },
            self.path.exists()
        )
    }
}

/// A completed result may be dropped by a queue reset before its consumer runs.
/// Keep cancellation ownership with that result so this race still retires it.
struct RetirementGuard {
    cancellation: Arc<ProvisioningCancellation>,
    plan: Option<CleanupPlan>,
    lease: Option<std::fs::File>,
}
impl Drop for RetirementGuard {
    fn drop(&mut self) {
        if self.cancellation.cancelled.load(Ordering::SeqCst)
            && let Some(plan) = self.plan.take()
        {
            let lease = self.lease.take();
            let _ = std::thread::Builder::new()
                .name("factory-spawn-cleanup".into())
                .spawn(move || {
                    // Event arguments are lazy: cleanup must run even when WARN is disabled.
                    let detail = plan.cleanup();
                    tracing::warn!(%detail, "retired completed provisioner");
                    drop(lease);
                });
        }
    }
}

fn stderr_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(4096)));
    let mut bytes = Vec::new();
    let _ = file.take(4096).read_to_end(&mut bytes);
    let tail = String::from_utf8_lossy(&bytes).trim().to_string();
    if tail.is_empty() {
        String::new()
    } else {
        format!("; provisioner stderr tail: {tail}")
    }
}

/// Cancellation targets only the process group owned by this generation.
/// Aborting a started spawn_blocking handle alone cannot stop its writes.
#[derive(Default)]
pub struct ProvisioningCancellation {
    cancelled: AtomicBool,
    child_pid: Mutex<Option<u32>>,
}

impl ProvisioningCancellation {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let pid = self.child_pid.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = *pid {
            kill_group(pid);
        }
    }
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        // The child was launched with process_group(0). Never signal the
        // daemon's group, which also owns live worker harnesses.
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

/// Entry used before ordinary CLI initialization, without a PTY or daemon.
/// Input/output contain paths and spawn metadata, never credential values.
pub fn run_internal_provisioner(input: &Path, output: &Path) -> anyhow::Result<()> {
    let input_data: ProvisionerInput = serde_json::from_reader(std::fs::File::open(input)?)?;
    if input_data.build_hash != build_hash() {
        let mismatch = ProvisionBuildMismatch {
            daemon_build: input_data.build_hash.clone(),
            provisioner_build: build_hash().into(),
            detail: format!(
                "provision_build_mismatch: daemon build {} differs from provisioner build {}; run cas factory reexec after update",
                input_data.build_hash,
                build_hash()
            ),
        };
        if let Ok(file) = std::fs::File::create(input.with_file_name(BUILD_MISMATCH_FILE)) {
            let _ = serde_json::to_writer(file, &mismatch);
        }
        return Err(mismatch.into());
    }
    let context: WorkerSpawnContext = serde_json::from_value(input_data.context)?;
    let outcome = (|| {
        let worker_name = context.worker_name.clone();
        let project_path = context.project_path.clone();
        let cas_dir = context.cas_dir.clone();
        let task_id = context.task_id.clone();
        let prep = context.resolve().with_context(|| {
            format!(
                "resolving spawn context for '{worker_name}' (project {}, CAS {})",
                project_path.display(),
                cas_dir.display()
            )
        })?;
        serde_json::to_writer(
            std::fs::File::create(input.with_file_name("prepared.json"))?,
            &prep.worktree_info.is_some(),
        )?;
        if let Some(wt) = &prep.worktree_info {
            let plan = CleanupPlan::capture(wt)?;
            serde_json::to_writer(
                std::fs::File::create(input.with_file_name("cleanup.json"))?,
                &plan,
            )?;
        }
        let receipt = super::render_and_ops::epic_workers::spawn_provision_receipt(&prep);
        let warnings = prep.warnings.clone();
        let base_provenance = prep.base_provenance.clone();
        let result = prep.run_for_task(task_id.as_deref()).with_context(|| {
            format!(
                "running spawn preparation for '{worker_name}' (project {}, CAS {})",
                project_path.display(),
                cas_dir.display()
            )
        })?;
        Ok::<_, anyhow::Error>(ProvisionedWorker {
            result,
            warnings,
            base_provenance,
            receipt,
            retirement: None,
        })
    })()
    .map_err(|error| format!("{error:#}"));
    serde_json::to_writer(std::fs::File::create(output)?, &outcome)?;
    cas_store::shared_db::close_idle_connections();
    Ok(())
}

pub fn launch(
    context: WorkerSpawnContext,
    timeout: Duration,
) -> (
    tokio::task::JoinHandle<anyhow::Result<ProvisionedWorker>>,
    Arc<ProvisioningCancellation>,
) {
    launch_with_executable(context, timeout, None)
}

/// Integration support: exercise launch's typed decode and build handshake
/// using Cargo's real CLI binary instead of the integration harness executable.
#[doc(hidden)]
pub async fn launch_provisioner_for_test(
    executable: PathBuf,
    context: serde_json::Value,
) -> anyhow::Result<(WorkerSpawnResult, String)> {
    let (handle, _) = launch_with_executable(
        serde_json::from_value(context)?, Duration::from_secs(30), Some(executable),
    );
    let worker = handle.await??;
    Ok((worker.result, worker.receipt))
}

fn launch_with_executable(
    context: WorkerSpawnContext,
    timeout: Duration,
    executable: Option<PathBuf>,
) -> (
    tokio::task::JoinHandle<anyhow::Result<ProvisionedWorker>>,
    Arc<ProvisioningCancellation>,
) {
    let cancellation = Arc::new(ProvisioningCancellation::default());
    let stop = cancellation.clone();
    let task = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        if stop.cancelled.load(Ordering::SeqCst) {
            anyhow::bail!("provision_cancelled: spawn generation retired before preparation");
        }
        let jobs = context.cas_dir.join("provisioning");
        std::fs::create_dir_all(&jobs)?;
        let jobs = jobs.canonicalize()?;
        // Hold this through completion/retirement: a reset may immediately queue
        // the same name, but its new generation must not race old cleanup.
        let lease = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(jobs.join(format!(
                "{}.lock",
                hex::encode(context.worker_name.as_bytes())
            )))?;
        loop {
            match fs2::FileExt::try_lock_exclusive(&lease) {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    anyhow::ensure!(
                        !stop.cancelled.load(Ordering::SeqCst),
                        "provision_cancelled: waiting for retired generation cleanup"
                    );
                    anyhow::ensure!(
                        started.elapsed() < timeout,
                        "provision_timeout: waiting for retired generation cleanup"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let job = tempfile::tempdir_in(&jobs)?;
        let input = job.path().join("input.json");
        let output = job.path().join("output.json");
        let project_path = context.project_path.clone();
        let spawn_type = context.spawn_type.clone();
        let envelope = ProvisionerInput {
            build_hash: build_hash().into(),
            context: serde_json::to_value(context)?,
        };
        serde_json::to_writer(std::fs::File::create(&input)?, &envelope)?;
        let executable = match executable {
            Some(executable) => executable,
            None => provisioner_executable()?,
        };
        let mut command = Command::new(&executable);
        command
            .current_dir(project_path)
            .arg("--internal-factory-provisioner")
            .arg(&input)
            .arg(&output)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(job.path().join("stderr.log"))?);
        let outcome = (|| {
            run_command(command, &stop, started, timeout)?;
            let outcome: Result<ProvisionedWorker, String> =
                serde_json::from_reader(std::fs::File::open(&output)?)
                    .context("provisioner did not return a valid spawn result")?;
            outcome.map_err(anyhow::Error::msg)
        })();
        // Resolution is a prepared event even if checkout later fails. Emit on
        // the daemon process: the hidden child does not initialize telemetry.
        if let Some(worktrees_enabled) = std::fs::File::open(job.path().join("prepared.json"))
            .ok()
            .and_then(|file| serde_json::from_reader::<_, bool>(file).ok())
        {
            crate::telemetry::track(
                "factory_worker_spawn_prepared",
                vec![
                    ("spawn_type", spawn_type.as_str()),
                    (
                        "worktrees_enabled",
                        if worktrees_enabled { "true" } else { "false" },
                    ),
                ],
            );
        }
        let plan: Option<CleanupPlan> = std::fs::File::open(job.path().join("cleanup.json"))
            .ok()
            .and_then(|file| serde_json::from_reader(file).ok())
            .flatten();
        match outcome {
            Ok(mut worker) => {
                worker.retirement = Some(RetirementGuard {
                    cancellation: stop,
                    plan,
                    lease: Some(lease),
                });
                Ok(worker)
            }
            Err(error) => {
                if let Some(mismatch) = recorded_build_mismatch(&job.path().join(BUILD_MISMATCH_FILE))
                {
                    return Err(mismatch.into());
                }
                if !stop.cancelled.load(Ordering::SeqCst)
                    && started.elapsed() < timeout
                    && !output.exists()
                    && !job.path().join("prepared.json").exists()
                    && plan.is_none()
                    && let Some(mismatch) = detect_older_provisioner_build_mismatch(
                        &executable,
                        job.path(),
                        &stop,
                        started,
                        timeout,
                    )
                {
                    return Err(mismatch.into());
                }
                let cleanup = if let Some(plan) = plan {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::Builder::new()
                        .name("factory-spawn-cleanup".into())
                        .spawn(move || {
                            let detail = plan.cleanup();
                            tracing::warn!(%detail, "failed provisioner cleanup");
                            drop(lease);
                            let _ = tx.send(detail);
                        })?;
                    rx.recv_timeout(Duration::from_millis(250))
                        .unwrap_or_else(|_| "best-effort spawn cleanup continuing off loop".into())
                } else {
                    "no new worktree to clean".into()
                };
                Err(anyhow::anyhow!(
                    "{error:#}{}; {cleanup}",
                    stderr_tail(&job.path().join("stderr.log"))
                ))
            }
        }
    });
    (task, cancellation)
}

/// A kernel-stuck child must not make Tokio wait forever for spawn_blocking
/// during daemon shutdown. Poll reaping for a bounded interval, then transfer
/// only the reap to an ordinary detached OS thread (never the Tokio pool).
fn wait_for_exit(
    timeout: Duration,
    mut poll: impl FnMut() -> std::io::Result<Option<ExitStatus>>,
) -> bool {
    let started = Instant::now();
    loop {
        match poll() {
            Ok(Some(_)) => return true,
            Err(_) => return false,
            Ok(None) if started.elapsed() >= timeout => return false,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn reap_bounded(mut child: Child) {
    if !wait_for_exit(Duration::from_millis(250), || child.try_wait()) {
        let _ = std::thread::Builder::new()
            .name("factory-provisioner-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

/// Shared production/test seam: the command may stall anywhere in preparation.
pub fn run_command(
    mut command: Command,
    cancellation: &ProvisioningCancellation,
    started: Instant,
    timeout: Duration,
) -> anyhow::Result<()> {
    if cancellation.cancelled.load(Ordering::SeqCst) {
        anyhow::bail!("provision_cancelled: spawn generation retired before launch");
    }
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    let executable = command.get_program().to_string_lossy().into_owned();
    let cwd = command.get_current_dir().map(Path::to_path_buf);
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to launch provisioner {executable:?} in {cwd:?}"))?;
    {
        let mut pid = cancellation
            .child_pid
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *pid = Some(child.id());
        if cancellation.cancelled.load(Ordering::SeqCst) {
            kill_group(child.id());
        }
    }
    loop {
        let cancelled = cancellation.cancelled.load(Ordering::SeqCst);
        let timed_out = started.elapsed() >= timeout;
        let mut pid = cancellation
            .child_pid
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cancelled || timed_out {
            kill_group(child.id());
            let _ = child.kill();
            *pid = None;
            drop(pid);
            // Reap outside the daemon loop. Even a kernel-stuck child cannot
            // hold up shutdowns, wake delivery or the reset consumer.
            reap_bounded(child);
            if cancelled {
                anyhow::bail!(
                    "provision_cancelled: spawn generation retired; provisioner group killed"
                );
            }
            anyhow::bail!(
                "provision_timeout: worktree preparation exceeded {} seconds; provisioner group killed",
                timeout.as_secs()
            );
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                *pid = None;
                // A successful result retains its cleanup guard. Let the daemon's
                // generation marker discard it, even when cancel races completion.
                anyhow::ensure!(status.success(), "provisioner exited with {status}");
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => {
                kill_group(child.id());
                let _ = child.kill();
                *pid = None;
                drop(pid);
                reap_bounded(child);
                return Err(error.into());
            }
        }
        drop(pid);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn launch_stalled_for_test(
    command: Command,
    timeout: Duration,
) -> (
    tokio::task::JoinHandle<anyhow::Result<ProvisionedWorker>>,
    Arc<ProvisioningCancellation>,
) {
    let cancellation = Arc::new(ProvisioningCancellation::default());
    let stop = cancellation.clone();
    let task = tokio::task::spawn_blocking(move || {
        run_command(command, &stop, Instant::now(), timeout)?;
        anyhow::bail!("test provisioner exited without a result")
    });
    (task, cancellation)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    /// cas-cef2 (GH #1242): `cas update` swaps the installed binary by
    /// rename. The daemon's pin must still hold the build it started from.
    #[test]
    pub fn pinned_provisioner_survives_an_atomic_binary_update_cas_cef2() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("bin/cas");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "daemon build").unwrap();
        let pin = dir.path().join("sessions/s.provisioner/cas");
        pin_executable(&installed, &pin).unwrap();

        let replacement = dir.path().join("bin/cas.new");
        std::fs::write(&replacement, "installed build").unwrap();
        std::fs::rename(&replacement, &installed).unwrap();

        // pin: the fixture bytes identify which build file the pin holds.
        assert_eq!(std::fs::read_to_string(&pin).unwrap(), "daemon build");
        assert_eq!(std::fs::read_dir(pin.parent().unwrap()).unwrap().count(), 1);
    }

    /// cas-cef2 (Linux): the pin is a link to this process's own image, not
    /// a copy of it, so a daemon start never copies the binary.
    #[cfg(target_os = "linux")]
    #[test]
    pub fn linux_pin_links_the_running_image_without_copying_cas_cef2() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let pin = dir.path().join("pin/cas");
        let image = PathBuf::from(format!("/proc/{}/exe", std::process::id()));
        pin_running_image(&image, &pin).unwrap();
        let link = std::fs::symlink_metadata(&pin).unwrap();
        assert!(link.file_type().is_symlink());
        let pinned = std::fs::metadata(&pin).unwrap();
        let running = std::fs::metadata("/proc/self/exe").unwrap();
        assert_eq!((pinned.dev(), pinned.ino()), (running.dev(), running.ino()));
        assert_eq!(std::fs::read_dir(pin.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    pub fn provisioner_build_mismatch_precedes_context_decode() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.json");
        let output = dir.path().join("output.json");
        std::fs::write(
            &input,
            r#"{"build_hash":"different-fixture-build","context":null}"#,
        )
        .unwrap();
        let error = run_internal_provisioner(&input, &output).unwrap_err();
        let mismatch = error
            .downcast_ref::<ProvisionBuildMismatch>()
            .expect("mismatch returns typed ProvisionBuildMismatch");
        assert_eq!(mismatch.daemon_build, "different-fixture-build");
        assert_eq!(mismatch.provisioner_build, build_hash());
        assert!(dir.path().join(BUILD_MISMATCH_FILE).is_file());
        assert!(!output.exists());
        assert_eq!(
            strip_deleted_suffix(PathBuf::from("/bin/cas (deleted)")),
            PathBuf::from("/bin/cas")
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    pub async fn older_and_typed_provisioner_build_mismatch_detection_cas_cdf6() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let cas_dir = crate::store::init_cas_dir(&project).unwrap();
        let context = || {
            serde_json::json!({
                "worker_name": "probe-worker",
                "spawn_type": "dynamic",
                "isolate": false,
                "task_id": null,
                "project_path": project,
                "cas_dir": cas_dir,
                "worktree_repo_root": null,
                "worktree_root": null,
                "epic_branch": null,
                "current_epic_id": null,
                "factory_session": "provision-test",
            })
        };
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let daemon_build = build_hash();

        let typed = script(
            "typed-provisioner",
            &format!(
                r#"job_dir=$(dirname "$2")
printf '{{"daemon_build":"%s","provisioner_build":"typed-next-build","detail":"provision_build_mismatch: daemon build %s differs from provisioner build typed-next-build; run cas factory reexec after update"}}' '{daemon_build}' '{daemon_build}' > "$job_dir/build_mismatch.json"
exit 1"#
            ),
        );
        let older_with_build_id = script(
            "older-with-build-id",
            r#"if [ "$1" = "--internal-factory-build-id" ]; then printf 'older-build-id\n'; exit 0; fi
printf 'factory provisioner failed: provision_build_mismatch: mismatched\n' >&2
exit 1"#,
        );
        let older_stderr_only = script(
            "older-stderr-only",
            &format!(
                r#"if [ "$1" = "--internal-factory-build-id" ]; then exit 2; fi
printf 'factory provisioner failed: provision_build_mismatch: daemon build %s differs from provisioner build legacy-build; run cas factory reexec after update\n' '{daemon_build}' >&2
exit 1"#
            ),
        );
        let same_build_quoting_marker = script(
            "same-build-quoting-marker",
            &format!(
                r#"if [ "$1" = "--internal-factory-build-id" ]; then printf '%s\n' '{daemon_build}'; exit 0; fi
printf 'factory provisioner failed: provision_build_mismatch: daemon build %s differs from provisioner build fake-build; run cas factory reexec after update\n' '{daemon_build}' >&2
exit 1"#
            ),
        );
        let ordinary_with_output = script(
            "ordinary-with-output",
            &format!(
                r#"if [ "$1" = "--internal-factory-build-id" ]; then printf 'other-build\n'; exit 0; fi
printf '{{"Err":"provision_build_mismatch: daemon build %s differs from provisioner build other-build"}}' '{daemon_build}' > "$3"
exit 0"#
            ),
        );

        let cases = [
            ("typed", typed, Some("typed-next-build")),
            ("older_with_build_id", older_with_build_id, Some("older-build-id")),
            ("older_stderr_only", older_stderr_only, Some("legacy-build")),
            ("same_build_negative", same_build_quoting_marker, None),
            ("ordinary_output_negative", ordinary_with_output, None),
        ];
        for (label, binary, expected_build) in cases {
            let error = launch_provisioner_for_test(binary, context())
                .await
                .err()
                .expect("provisioner test fixture must fail");
            let mismatch = error.downcast_ref::<ProvisionBuildMismatch>();
            assert_eq!(
                mismatch.map(|m| m.provisioner_build.as_str()),
                expected_build,
                "{label}: {error:#}"
            );
            if let Some(mismatch) = mismatch {
                assert_eq!(mismatch.daemon_build, daemon_build, "{label}");
            }
        }
    }

    #[test]
    pub fn stderr_tail_is_bounded_and_keeps_failure_reason() {
        let dir = tempfile::tempdir().unwrap();
        let stderr = dir.path().join("stderr.log");
        std::fs::write(
            &stderr,
            format!("{}\nfatal: fixture git checkout failed", "x".repeat(8192)),
        )
        .unwrap();
        let tail = stderr_tail(&stderr);
        assert!(tail.ends_with("fatal: fixture git checkout failed"));
        assert!(tail.len() < 4200);
    }

    #[cfg(unix)]
    #[test]
    pub fn cancelled_completed_and_partial_checkouts_remove_only_owned_git_artifacts() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git_command = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git_command(&["init", "-b", "main"]);
        git_command(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ]);
        let git = crate::worktree::GitOperations::new(repo.clone());
        let survivor = dir.path().join("survivor");
        git.create_worktree(&survivor, "factory/survivor", Some("main"))
            .unwrap();
        let unrelated_lock = repo.join(".git/refs/heads/factory/survivor.lock");
        std::fs::write(&unrelated_lock, b"another writer").unwrap();
        let wt = WorktreePrep {
            worktree_path: dir.path().join("retired"),
            branch_name: "factory/retired".into(),
            parent_branch: "main".into(),
            base_ref: None,
            repo_root: repo.clone(),
            cas_dir: repo.join(".cas"),
        };
        let plan = CleanupPlan::capture(&wt).unwrap().unwrap();
        git.create_worktree(&wt.worktree_path, &wt.branch_name, Some("main"))
            .unwrap();
        assert!(
            CleanupPlan::capture(&wt).unwrap().is_none(),
            "reuse never owns cleanup"
        );
        let own_lock = repo.join(".git/refs/heads/factory/retired.lock");
        std::fs::write(&own_lock, b"killed writer").unwrap();
        std::fs::write(
            repo.join(".git/worktrees/retired/index.lock"),
            b"killed writer",
        )
        .unwrap();
        let stop = Arc::new(ProvisioningCancellation::default());
        let lease = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.path().join("generation.lock"))
            .unwrap();
        fs2::FileExt::lock_exclusive(&lease).unwrap();
        let guard = RetirementGuard {
            cancellation: stop.clone(),
            plan: Some(plan),
            lease: Some(lease),
        };
        // The child already succeeded; reset now drops its unconsumed result.
        stop.cancel();
        drop(guard);
        let started = Instant::now();
        while (wt.worktree_path.exists() || git.branch_exists(&wt.branch_name).unwrap())
            && started.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!wt.worktree_path.exists());
        assert!(!git.branch_exists(&wt.branch_name).unwrap());
        assert!(!own_lock.exists());
        assert!(!repo.join(".git/worktrees/retired").exists());
        assert!(survivor.join(".git").exists());
        assert!(unrelated_lock.exists());
        assert!(git.branch_exists("factory/survivor").unwrap());
        // Simulate SIGKILL after Git reserved an admin directory but before
        // its gitdir binding was written. Prior admin dirs must survive.
        let plan = CleanupPlan::capture(&wt).unwrap().unwrap();
        git_command(&["branch", "factory/retired"]);
        std::fs::create_dir(&wt.worktree_path).unwrap();
        std::fs::create_dir(repo.join(".git/worktrees/retired")).unwrap();
        std::fs::write(&own_lock, b"killed writer").unwrap();
        let report = plan.cleanup();
        assert!(!wt.worktree_path.exists(), "{report}");
        assert!(!own_lock.exists());
        assert!(!repo.join(".git/worktrees/retired").exists());
        assert!(!git.branch_exists(&wt.branch_name).unwrap());
        assert!(survivor.join(".git").exists());
        assert!(unrelated_lock.exists());
    }

    #[test]
    pub fn stalled_child_reap_has_a_bounded_wait() {
        let started = Instant::now();
        assert!(!wait_for_exit(Duration::from_millis(30), || Ok(None)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    pub async fn stalled_provisioner_times_out_without_blocking_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let entered = dir.path().join("entered");
        let mut command = Command::new("sh");
        command
            .args(["-c", r#"touch "$1"; sleep 30 & wait"#, "fixture"])
            .arg(&entered);
        let started = Instant::now();
        let (handle, _) = launch_stalled_for_test(command, Duration::from_secs(1));
        let mut ticks = 0;
        while !handle.is_finished() && started.elapsed() < Duration::from_secs(3) {
            ticks += 1;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            ticks > 1,
            "the loop must complete passes while the provisioner stalls"
        );
        assert!(entered.exists(), "the fixture must enter provisioning");
        let result = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("provision_timeout")
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    pub fn cancellation_before_launch_prevents_provisioner_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("should-not-exist");
        let stop = ProvisioningCancellation::default();
        stop.cancel();
        let mut command = Command::new("touch");
        command.arg(&path);
        let error =
            run_command(command, &stop, Instant::now(), Duration::from_secs(1)).unwrap_err();
        assert!(error.to_string().contains("provision_cancelled"));
        assert!(!path.exists());
    }
}
