//! Same-PID daemon replacement. Inherited originals keep custody until every
//! pane has been staged; errors before that point exec the pinned old image.
use super::*;
use crate::factory::app::handoff::{AppHandoff, reexec_job_blocker};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const HANDOFF_SCHEMA: u32 = 1;
const HANDOFF_ENV: &str = "CAS_DAEMON_HANDOFF_FD";
const FALLBACK_ENV: &str = "CAS_DAEMON_HANDOFF_FALLBACK";
const ROLLBACK_ENV: &str = "CAS_DAEMON_ROLLBACK_BINARY";

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::factory::daemon) struct PostReexecNotice {
    pub(in crate::factory::daemon) summary: String,
    pub(in crate::factory::daemon) recovered_prompt: String,
    pub(in crate::factory::daemon) fallback_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::factory::daemon) pre_queued_notice_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::factory::daemon) failed_provisioner:
        Option<runtime::queue_and_events::ExecutableIdentity>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Handoff {
    schema: u32,
    pub(super) session: String,
    old_version: String,
    nonce: String,
    rollback: PathBuf,
    pub(super) listener: i32,
    pub(super) gui_listener: i32,
    pub(super) ws_listener: Option<i32>,
    pub(super) teams_present: bool,
    reply: Option<i32>,
    #[serde(default)]
    reply_pending: Vec<u8>,
    /// cas-c7bf: cleanup jobs this reexec marked failed past their deadline.
    #[serde(default)]
    cleared_jobs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_reexec_notice: Option<PostReexecNotice>,
    pub(super) app: AppHandoff,
}

pub use cas_delivery::factory_wire::protocol::ReexecReceipt;

fn running_version() -> String {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(version) = std::env::var("CAS_REEXEC_TEST_VERSION") {
        return version;
    }
    cas_types::CAS_VERSION.to_owned()
}

pub fn handoff_check(schema: u32) -> Result<serde_json::Value> {
    ensure!(
        schema == HANDOFF_SCHEMA,
        "Unsupported daemon handoff schema {schema}; supported: {HANDOFF_SCHEMA}"
    );
    Ok(serde_json::json!({
        "supported_schemas": [HANDOFF_SCHEMA],
        "post_reexec_notice": true,
    }))
}

struct PreflightInfo {
    supports_post_reexec_notice: bool,
}

async fn preflight(binary: &Path) -> Result<PreflightInfo> {
    let mut command = crate::bounded_process::AsyncCommand::new(binary);
    command
        .args([
            "factory",
            "handoff-check",
            "--schema",
            &HANDOFF_SCHEMA.to_string(),
        ])
        .env_remove(HANDOFF_ENV)
        .env_remove(FALLBACK_ENV)
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .context("Daemon reexec preflight timed out; session untouched")?
        .context("Daemon reexec preflight could not run; session untouched")?;
    ensure!(
        output.status.success(),
        "Daemon reexec preflight refused ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout)
        .context("Daemon reexec preflight returned an invalid schema response")?;
    ensure!(
        reply["supported_schemas"]
            .as_array()
            .is_some_and(|schemas| schemas
                .iter()
                .any(|schema| schema.as_u64() == Some(HANDOFF_SCHEMA as u64))),
        "Daemon reexec preflight does not accept handoff schema {HANDOFF_SCHEMA}"
    );
    Ok(PreflightInfo {
        supports_post_reexec_notice: reply["post_reexec_notice"].as_bool().unwrap_or(false),
    })
}

impl FactoryDaemon {
    pub async fn reexec(
        &mut self,
        binary: &Path,
        version: &str,
        reply: Option<(RawFd, Vec<u8>)>,
        nonce: &str,
    ) -> Result<()> {
        self.reexec_with_notice(binary, version, reply, nonce, None)
            .await
    }

    pub(in crate::factory::daemon) async fn reexec_onto_installed_build(
        &mut self,
        binary: &Path,
        build: &str,
        notice: PostReexecNotice,
    ) -> Result<()> {
        let nonce = format!("provision-build-skew-{}", uuid::Uuid::new_v4());
        self.reexec_with_notice(binary, build, None, &nonce, Some(notice))
            .await
    }

    async fn reexec_with_notice(
        &mut self,
        binary: &Path,
        _version: &str,
        reply: Option<(RawFd, Vec<u8>)>,
        nonce: &str,
        mut notice: Option<PostReexecNotice>,
    ) -> Result<()> {
        // This must be first: an unsupported candidate cannot change input,
        // readers, queues, files, socket flags, metadata or the running image.
        let preflight_info = preflight(binary).await?;
        ensure!(
            !self.build_skew_probing(),
            "Build-skew recovery probe is in flight; retry reexec"
        );
        let now = std::time::Instant::now();
        let mut blockers = Vec::new();
        if let Some((worker, request_id, _, _, _)) = &self.spawn_task {
            let occurrence = request_id
                .map(|id| format!("spawn_request:{id}"))
                .unwrap_or_else(|| "untracked".into());
            blockers.push(reexec_job_blocker(
                "active_spawn",
                worker,
                &occurrence,
                self.spawn_started_at,
                now,
            ));
        }
        for pending in &self.pending_spawns {
            let (kind, workers, request_id) = match pending {
                PendingSpawn::Anonymous { request_id, .. } => {
                    ("queued_spawn", vec!["unassigned"], *request_id)
                }
                PendingSpawn::Named {
                    request_id, name, ..
                } => ("queued_spawn", vec![name.as_str()], *request_id),
                PendingSpawn::Shutdown {
                    request_id, names, ..
                } => (
                    "queued_shutdown",
                    if names.is_empty() {
                        vec!["unselected"]
                    } else {
                        names.iter().map(String::as_str).collect()
                    },
                    *request_id,
                ),
                PendingSpawn::Respawn(name) => ("queued_respawn", vec![name.as_str()], None),
                PendingSpawn::Recycle {
                    request_id, name, ..
                } => ("queued_recycle", vec![name.as_str()], Some(*request_id)),
                PendingSpawn::Shell { name, .. } => ("queued_shell", vec![name.as_str()], None),
                PendingSpawn::KillShell { name } => {
                    ("queued_shell_removal", vec![name.as_str()], None)
                }
            };
            let occurrence = request_id
                .map(|id| format!("spawn_request:{id}"))
                .unwrap_or_else(|| "untracked".into());
            for worker in workers {
                blockers.push(reexec_job_blocker(kind, worker, &occurrence, None, now));
            }
        }
        if !self.relay_jobs.crash_cleanups.is_empty() {
            self.reconcile_crash_cleanup_completions();
        }
        let crash_occurrences = self.relay_jobs.crash_cleanups.iter()
            .map(|(key, pending)| (pending.worker.as_str(), key.as_str()));
        let cleared_jobs = self.app.ensure_reexec_jobs_idle(blockers, crash_occurrences)?;
        ensure!(
            self.app.mux.handoff_ready(),
            "Pane injection is still active; retry reexec"
        );
        self.queue_jobs
            .flush_for_reexec(self.app.cas_dir(), Duration::from_secs(5))
            .await?;
        // cas-c7bf: checked after the flush, which lets a running poll finish
        // and deposit its batch.
        let held = self.queue_jobs.spawn_ingress.undelivered_request_ids();
        ensure!(
            held.is_empty(),
            "Spawn batch in flight (spawn requests {}); retry reexec",
            held.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        );
        let store_worker = runtime::store_worker::global();
        ensure!(
            store_worker.wait_idle(Duration::from_secs(5)),
            "Durable stores did not flush before reexec: {} store writes still queued or running after 5s; the session keeps running unchanged; retry reexec once the store writer drains",
            store_worker.pending()
        );
        let rollback = pin_rollback(&self.session_name)?;
        let prepared = self.app.prepare_handoff().await;
        let app = match prepared {
            Ok(app) => app,
            Err(error) => {
                self.resume_after_failed_reexec().await;
                return Err(error);
            }
        };
        let mut pre_queued_notice_id = None;
        if let Some(post_notice) = notice.as_mut()
            && !preflight_info.supports_post_reexec_notice
        {
            match runtime::queue_and_events::enqueue_build_skew_notice_now(
                self.app.cas_dir(),
                self.app.supervisor_name(),
                &self.session_name,
                &post_notice.summary,
                &post_notice.recovered_prompt,
                false,
            ) {
                Ok(id) => {
                    post_notice.pre_queued_notice_id = Some(id);
                    pre_queued_notice_id = Some(id);
                }
                Err(error) => {
                    self.resume_after_failed_reexec().await;
                    return Err(error.context(
                        "could not queue the reexec notice; the session keeps running unchanged",
                    ));
                }
            }
        }
        let manifest = Handoff {
            schema: HANDOFF_SCHEMA,
            session: self.session_name.clone(),
            old_version: running_version(),
            nonce: nonce.to_owned(),
            rollback: rollback.to_path_buf(),
            listener: self.listener.as_raw_fd(),
            gui_listener: self.gui_listener.as_raw_fd(),
            ws_listener: self.ws_listener.as_ref().map(AsRawFd::as_raw_fd),
            teams_present: self.teams.is_some(),
            reply: reply.as_ref().map(|(fd, _)| *fd),
            reply_pending: reply.map(|(_, pending)| pending).unwrap_or_default(),
            cleared_jobs,
            post_reexec_notice: notice,
            app,
        };
        let result = (|| {
            let file = manifest_file(&self.session_name, &manifest)?;
            let keep = manifest.fds(file.as_raw_fd());
            let flags = inherit_only(&keep)?;
            let error = exec_image(binary, file.as_raw_fd(), false, &manifest.rollback);
            restore_flags(&flags);
            Err(anyhow::anyhow!(error).context("Daemon exec failed; resumed current image"))
        })();
        if let Some(id) = pre_queued_notice_id {
            runtime::queue_and_events::retract_build_skew_notice(
                self.app.cas_dir(),
                id,
                "build-skew automatic reexec failed before exec",
            );
        }
        self.resume_after_failed_reexec().await;
        result
    }

    async fn resume_after_failed_reexec(&mut self) {
        for pane in self.app.mux.panes_mut() {
            if let Err(error) = pane.resume_recording_after_handoff().await {
                tracing::error!(%error, "Could not resume pane recording after failed reexec");
            }
            if let Err(error) = pane.resume_after_handoff() {
                tracing::error!(%error, "Could not resume pane reader after failed reexec");
            }
        }
    }
}

pub(in crate::factory::daemon) const INSTALLED_BUILD_PROBE_DEADLINE: Duration =
    Duration::from_secs(5);

pub(in crate::factory::daemon) enum InstalledReexecTarget {
    DifferentBuild { binary: PathBuf, build: String },
    MatchesDaemon { binary: PathBuf, build: String },
}

pub(in crate::factory::daemon) fn installed_binary_path() -> Result<PathBuf> {
    let binary = if cas_runtime::in_unit_test_process() {
        std::env::var_os("CAS_SELF_REEXEC_TEST_BINARY")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("no installed cas test binary configured"))?
    } else {
        crate::factory::app::provisioning::strip_deleted_suffix(std::env::current_exe()?)
    };
    ensure!(
        !binary
            .parent()
            .and_then(Path::extension)
            .is_some_and(|ext| ext == "provisioner"),
        "this daemon runs from its session pin {}, not an installed cas",
        binary.display()
    );
    ensure!(
        binary.is_file(),
        "no installed cas executable at {}",
        binary.display()
    );
    Ok(binary)
}

pub(in crate::factory::daemon) async fn installed_reexec_target() -> Result<InstalledReexecTarget> {
    let binary = installed_binary_path()?;
    let build = crate::factory::app::provisioning::probe_build_hash_within(
        &binary,
        INSTALLED_BUILD_PROBE_DEADLINE,
    )
    .await?;
    if build == crate::factory::session::build_hash() {
        Ok(InstalledReexecTarget::MatchesDaemon { binary, build })
    } else {
        Ok(InstalledReexecTarget::DifferentBuild { binary, build })
    }
}

impl Handoff {
    fn fds(&self, manifest: RawFd) -> Vec<RawFd> {
        let mut fds = vec![manifest, self.listener, self.gui_listener];
        fds.extend(self.ws_listener);
        fds.extend(self.reply);
        fds.extend(
            self.app
                .mux
                .panes
                .iter()
                .filter_map(|pane| pane.pty.as_ref().map(|pty| pty.master_fd)),
        );
        fds.sort_unstable();
        fds.dedup();
        fds
    }
}

fn use_rollback_fixture(unit_test_process: bool) -> bool {
    unit_test_process && std::env::var_os("CAS_REEXEC_TEST_ROOT").is_some()
}

fn pin_rollback(session: &str) -> Result<tempfile::TempPath> {
    let root = dirs::home_dir()
        .context("No home for daemon rollback pin")?
        .join(".local/lib/cassy/hub/versions");
    std::fs::create_dir_all(&root)?;
    let path = tempfile::NamedTempFile::new_in(&root)?.into_temp_path();
    #[cfg(target_os = "linux")]
    let source = PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let source = crate::factory::provisioner_pin_path(session);
    let fixture = use_rollback_fixture(cas_runtime::in_unit_test_process());
    if fixture {
        // The fixture's stable test image can be linked. Copying a gigabyte
        // debug image per exec would exhaust a RAM-backed test HOME.
        std::fs::remove_file(&path)?;
        std::os::unix::fs::symlink(std::env::current_exe()?, &path)
            .context("Could not link isolated rollback test image")?;
    } else {
        std::fs::copy(source, &path).context("Could not preserve old daemon for rollback")?;
    }
    if !fixture {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    }
    File::open(&path)?.sync_all()?;
    Ok(path)
}

#[cfg(any(not(target_os = "linux"), test, feature = "test-support"))]
fn preserve_startup_image(source: &Path, pin: &Path) -> Result<()> {
    if pin.is_file() {
        return Ok(());
    }
    let parent = pin.parent().context("Rollback pin has no parent")?;
    std::fs::create_dir_all(parent)?;
    let staged = tempfile::NamedTempFile::new_in(parent)?;
    // Copy rather than link: even an in-place install must leave our boot
    // image intact. Publish only a complete, executable, durable snapshot.
    std::fs::copy(source, staged.path()).context("Could not snapshot daemon startup image")?;
    std::fs::set_permissions(staged.path(), std::fs::Permissions::from_mode(0o700))?;
    staged.as_file().sync_all()?;
    publish_startup_image(staged, pin)?;
    Ok(())
}

#[cfg(any(not(target_os = "linux"), test, feature = "test-support"))]
fn publish_startup_image(staged: tempfile::NamedTempFile, pin: &Path) -> Result<()> {
    match staged.persist_noclobber(pin) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists && pin.is_file() => {
            Ok(())
        }
        Err(error) => {
            Err(anyhow::Error::new(error).context("Could not publish daemon startup image"))
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn pin_startup_image(session: &str) -> Result<()> {
    // Resolve this at boot. After an install this path names the new image.
    let source = std::env::current_exe().context("Could not locate daemon startup image")?;
    preserve_startup_image(&source, &crate::factory::provisioner_pin_path(session))
}

#[cfg(test)]
pub mod startup_pin_tests {
    use super::*;

    #[test]
    pub fn rollback_fixture_requires_the_test_process_and_root() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let unit_test_process = cas_runtime::in_unit_test_process();
        assert!(!use_rollback_fixture(unit_test_process));

        let root = env.home().join(".cas");
        env.set("CAS_REEXEC_TEST_ROOT", root);
        assert!(!use_rollback_fixture(false));
        assert!(use_rollback_fixture(unit_test_process));
    }

    #[test]
    pub fn startup_creates_missing_rollback_pin_before_installed_image_changes() {
        let root = tempfile::tempdir().unwrap();
        let installed = root.path().join("installed-cas");
        let pin = root.path().join("session.provisioner/cas");
        std::fs::write(&installed, b"running daemon image").unwrap();
        assert!(!pin.exists());

        preserve_startup_image(&installed, &pin).unwrap();
        assert_eq!(std::fs::read(&pin).unwrap(), b"running daemon image");

        let raced_pin = root.path().join("concurrent-pin");
        let staged = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        std::fs::write(staged.path(), b"losing publisher").unwrap();
        // Another startup publishes after our copy but before our rename.
        std::fs::write(&raced_pin, b"winning publisher").unwrap();
        publish_startup_image(staged, &raced_pin).unwrap();
        assert_eq!(std::fs::read(&raced_pin).unwrap(), b"winning publisher");

        // An independent snapshot survives even an install that rewrites
        // the original inode. Rechecking startup cannot replace that pin.
        std::fs::write(&installed, b"new installed image").unwrap();
        preserve_startup_image(&installed, &pin).unwrap();
        assert_eq!(std::fs::read(&pin).unwrap(), b"running daemon image");
    }
}

fn manifest_file(session: &str, manifest: &Handoff) -> Result<File> {
    #[cfg(target_os = "linux")]
    let mut file = {
        let fd = unsafe {
            libc::memfd_create(
                c"cas-daemon-handoff".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        ensure!(
            fd >= 0,
            "Could not create handoff memfd: {}",
            std::io::Error::last_os_error()
        );
        unsafe { File::from_raw_fd(fd) }
    };
    #[cfg(not(target_os = "linux"))]
    let mut file = {
        let root = crate::factory::session::session_log_dir(session);
        std::fs::create_dir_all(&root)?;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        tempfile::tempfile_in(root)? // unlinked immediately; only our fd survives.
    };
    #[cfg(target_os = "linux")]
    let _ = session;
    serde_json::to_writer(&mut file, manifest)?;
    file.flush()?;
    file.sync_all()?;
    file.rewind()?;
    #[cfg(target_os = "linux")]
    ensure!(
        unsafe {
            libc::fcntl(
                file.as_raw_fd(),
                libc::F_ADD_SEALS,
                libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL,
            )
        } == 0,
        "Could not seal daemon handoff: {}",
        std::io::Error::last_os_error()
    );
    Ok(file)
}

fn open_fds() -> Result<Vec<RawFd>> {
    #[cfg(target_os = "linux")]
    {
        Ok(std::fs::read_dir("/proc/self/fd")?
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .filter(|fd| *fd > 2)
            .collect())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        ensure!(max > 0, "Could not enumerate descriptors before reexec");
        Ok((3..max as i32)
            .filter(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } >= 0)
            .collect())
    }
}

fn inherit_only(keep: &[RawFd]) -> Result<Vec<(RawFd, i32)>> {
    let mut originals = Vec::new();
    for fd in open_fds()? {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            continue;
        } // the enumeration's own fd has closed.
        let next = if keep.contains(&fd) {
            flags & !libc::FD_CLOEXEC
        } else {
            flags | libc::FD_CLOEXEC
        };
        if next != flags {
            originals.push((fd, flags));
            if unsafe { libc::fcntl(fd, libc::F_SETFD, next) } < 0 {
                restore_flags(&originals);
                bail!(
                    "Could not prepare inherited descriptor {fd}: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
    Ok(originals)
}
fn restore_flags(originals: &[(RawFd, i32)]) {
    for (fd, flags) in originals {
        unsafe {
            libc::fcntl(*fd, libc::F_SETFD, *flags);
        }
    }
}
pub fn exec_image(
    binary: &Path,
    manifest: RawFd,
    fallback: bool,
    rollback: &Path,
) -> std::io::Error {
    let mut command = crate::bounded_process::Command::new(binary);
    // The worker route fixed at startup survives the new image.
    if let Some(route) = cas_mux::gateway::pinned_route() {
        command.env(cas_mux::gateway::ROUTE_ENV, route);
    }
    let error = command
        .arg0(std::env::args_os().next().unwrap_or_default())
        .args(std::env::args_os().skip(1))
        .env(HANDOFF_ENV, manifest.to_string())
        .env(FALLBACK_ENV, if fallback { "1" } else { "0" })
        .env(ROLLBACK_ENV, rollback)
        .exec();
    // Command resets SIGPIPE before exec even when exec then fails. The old
    // image remains a server and must survive writes to disconnected peers.
    crate::server_signals::ignore_sigpipe_for_server();
    error
}

pub(super) fn duplicate(fd: RawFd) -> Result<RawFd> {
    let clone = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    ensure!(
        clone >= 0,
        "Inherited descriptor {fd} is unavailable: {}",
        std::io::Error::last_os_error()
    );
    Ok(clone)
}

/// Called before ordinary CLI startup so the original argv never forks again.
pub fn resume_inherited_daemon(
    fd: String,
    fallback: bool,
    rollback: Option<PathBuf>,
) -> std::process::ExitCode {
    let adopted = std::cell::Cell::new(false);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        resume(fd.clone(), fallback, &adopted)
    }));
    let result = match result {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("panic before daemon adoption completed")),
    };
    if result.is_err() && !adopted.get() && !fallback {
        if let (Some(rollback), Ok(fd)) = (rollback, fd.parse::<RawFd>()) {
            // Even schema decoding and runtime construction failures reach this
            // one-shot fallback. The original inherited fds still hold custody.
            eprintln!(
                "Daemon reexec refused adoption: {}; restoring previous image",
                result.as_ref().unwrap_err()
            );
            let error = exec_image(&rollback, fd, true, &rollback);
            eprintln!("Daemon rollback exec failed: {error}");
        }
    }
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Daemon reexec failed: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn resume(fd: String, fallback: bool, adopted: &std::cell::Cell<bool>) -> Result<()> {
    let fd = fd
        .parse::<RawFd>()
        .context("Invalid daemon handoff descriptor")?;
    ensure!(fd > 2, "Invalid daemon handoff descriptor");
    let mut file = unsafe { File::from_raw_fd(duplicate(fd)?) };
    file.rewind()?;
    let mut data = Vec::new();
    file.take(256 * 1024 * 1024).read_to_end(&mut data)?;
    let manifest: Handoff =
        serde_json::from_slice(&data).context("Invalid daemon handoff manifest")?;
    let staged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<_> {
        ensure!(
            manifest.schema == HANDOFF_SCHEMA,
            "Unsupported inherited daemon schema {}",
            manifest.schema
        );
        #[cfg(any(test, feature = "test-support"))]
        if !fallback && std::env::var_os("CAS_REEXEC_TEST_PANIC").is_some() {
            panic!("injected adopt failure");
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let daemon = runtime.block_on(async {
            let app = FactoryApp::from_handoff(&manifest.app)?;
            let listener = unsafe { UnixListener::from_raw_fd(duplicate(manifest.listener)?) };
            let daemon = process::from_app_after_fork(
                app,
                listener,
                manifest.session.clone(),
                Some(&manifest),
            )?;
            crate::factory::pin_daemon_provisioner(&manifest.session)?;
            Result::<_>::Ok(daemon)
        })?;
        Ok((runtime, daemon))
    }));
    let (runtime, mut daemon) = match staged {
        Ok(Ok(adopted)) => adopted,
        failure => {
            let reason = match failure {
                Ok(Err(error)) => format!("{error:#}"),
                _ => "panic before pane adoption completed".to_owned(),
            };
            crate::factory::record_daemon_lifecycle(
                &manifest.session,
                "daemon_reexec_fallback",
                &reason,
            );
            bail!("Daemon adoption failed: {reason}");
        }
    };
    // A reconnecting raw client gets its initial replay from pane_buffers,
    // independently of the restored server terminal. Seed it before accepting
    // clients so a quiet adopted pane cannot reconnect with an empty screen.
    for pane in &manifest.app.mux.panes {
        let mut replay = runtime::relay::PaneBuffer::default();
        replay.replace_with(pane.terminal.clone());
        daemon.pane_buffers.insert(pane.id.clone(), replay);
    }
    // All terminals and handles now exist. Commit custody before readers start;
    // no fallback can replay consumed PTY output after this point.
    runtime.block_on(async {
        for pane in daemon.app.mux.panes_mut() {
            pane.resume_recording_after_handoff().await?;
        }
        for pane in daemon.app.mux.panes_mut() {
            if let Some(state) = manifest
                .app
                .mux
                .panes
                .iter()
                .find(|state| state.id == pane.id())
            {
                pane.commit_startup_brief(state);
            }
        }
        adopted.set(true);
        daemon.app.mux.resume_after_handoff()?;
        Result::<()>::Ok(())
    })?;
    if let Some(notice) = manifest.post_reexec_notice.as_ref() {
        apply_post_reexec_notice(&mut daemon, &manifest.session, notice, fallback);
    }
    if !fallback
        && let Err(error) = daemon.app.queue_supervisor_brief_reload(
            &manifest.session,
            daemon.app.installed_supervisor_brief_digest(),
        )
    {
        tracing::warn!(%error, session = %manifest.session, "could not queue supervisor brief reload");
    }
    let _ = std::fs::remove_file(&manifest.rollback);
    let receipt = ReexecReceipt {
        session: manifest.session.clone(),
        nonce: manifest.nonce.clone(),
        pid: std::process::id(),
        old_version: manifest.old_version.clone(),
        version: if fallback {
            manifest.old_version.clone()
        } else {
            running_version()
        },
        build: crate::factory::session::build_hash().into(),
        panes_adopted: manifest.app.mux.panes.len(),
        fallback,
        error: fallback.then(|| "Candidate failed before adoption; restored previous image".into()),
        cleared_stale_jobs: manifest.cleared_jobs.clone(),
        at: chrono::Utc::now(),
    };
    crate::factory::record_daemon_lifecycle(
        &manifest.session,
        "daemon_reexec",
        &serde_json::to_string(&receipt)?,
    );
    if let Some(reply) = manifest.reply {
        let send = (|| -> Result<()> {
            let mut stream = unsafe { UnixStream::from_raw_fd(duplicate(reply)?) };
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            // The first bytes may finish a frame partially sent before exec.
            // Keep its suffix ahead of our receipt so the requester can parse.
            stream.write_all(&manifest.reply_pending)?;
            stream.write_all(&crate::factory::protocol::encode_message(
                &crate::factory::protocol::DaemonMessage::ReexecResult {
                    receipt: receipt.clone(),
                },
            )?)?;
            Ok(())
        })();
        if let Err(error) = send {
            tracing::warn!(%error, "Reexec succeeded but its requester disconnected");
        }
    }
    for inherited in manifest.fds(fd) {
        unsafe {
            libc::close(inherited);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    if std::env::var_os("CAS_REEXEC_TEST_ROOT").is_some() {
        return runtime.block_on(runtime::reexec_tests::finish_exec_probe(
            &mut daemon,
            &receipt,
        ));
    }
    runtime.block_on(daemon.run())
}

pub(super) fn apply_post_reexec_notice(
    daemon: &mut FactoryDaemon,
    session: &str,
    notice: &PostReexecNotice,
    fallback: bool,
) {
    if fallback {
        if let Some(id) = notice.pre_queued_notice_id {
            runtime::queue_and_events::retract_build_skew_notice(
                daemon.app.cas_dir(),
                id,
                "build-skew automatic reexec rolled back before adoption",
            );
        }
        daemon.restore_build_skew_after_fallback(notice.failed_provisioner.clone());
        if let Err(error) = runtime::queue_and_events::enqueue_build_skew_notice_now(
            daemon.app.cas_dir(),
            daemon.app.supervisor_name(),
            session,
            &notice.summary,
            &notice.fallback_prompt,
            true,
        ) {
            tracing::warn!(%error, %session, "could not queue build-skew rollback notice");
        }
    } else if notice.pre_queued_notice_id.is_none()
        && let Err(error) = runtime::queue_and_events::enqueue_build_skew_notice_now(
            daemon.app.cas_dir(),
            daemon.app.supervisor_name(),
            session,
            &notice.summary,
            &notice.recovered_prompt,
            true,
        )
    {
        tracing::warn!(%error, %session, "could not queue build-skew recovery notice");
    }
}
