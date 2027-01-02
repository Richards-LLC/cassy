//! Runs one admitted Cargo command, or one batch candidate, under the capped
//! scope, private target and isolated test environment.

use super::*;

/// One selection of a run, with the files the verified-test guard writes.
pub(super) struct Segment {
    pub(super) ran: Selection,
    pub(super) log: Option<PathBuf>,
    pub(super) count: Option<PathBuf>,
    pub(super) pass_lines: bool,
    pub(super) no_retries: bool,
}

pub(super) struct Finished {
    pub(super) status: std::process::ExitStatus,
    /// The runner itself was told to stop, so the status is no test verdict.
    stopped: bool,
    pub(super) elapsed_ms: u128,
}

/// What every command of one worker check shares.
pub(super) struct Launch<'a> {
    pub(super) cas_root: &'a Path,
    pub(super) cache_store: &'a Path,
    pub(super) config: &'a crate::config::FactoryConfig,
    pub(super) slots: &'a Path,
    pub(super) cargo: &'a Path,
    pub(super) scope_runner: Option<&'a Path>,
    pub(super) cassy_workspace: bool,
    pub(super) testing: bool,
    pub(super) grouped_script: bool,
    pub(super) live_headful: bool,
    pub(super) isolated_test_env: Option<&'a Path>,
    pub(super) test_env: &'a [String],
    pub(super) host_path_opt_out: Option<&'a str>,
}

impl Launch<'_> {
    /// Build and run the queued changes this run can share a build with.
    /// `None` means this run builds alone, in the slot it already holds; if
    /// `admission` is gone by then, a build has run since it was measured.
    pub(super) fn batch(&self, waiter: &mut batch::Waiter, admission: &mut Option<File>,
        ready: &dyn Fn() -> Result<()>) -> Result<Option<batch::Candidate>>
    {
        // A batch saves work; failing to form one must not fail this run.
        let mut next = waiter.lead().unwrap_or_else(|error| {
            println!("worker-check: building alone; no batch could be formed: {error:#}");
            None
        });
        while let Some(batch) = next.take() {
            let repo = batch.repo().to_path_buf();
            let target_dir = crate::factory_scratch::worker_target_dir(&repo);
            // Admission already passed for this slot; only the batch checkout's
            // own disk and fresh memory are still unknown.
            let violations = crate::factory_build_guard::inspect_held_build(self.cas_root, self.config, true, Some(&target_dir))
                .admission_violations(true);
            if !violations.is_empty() {
                println!("worker-check: not building this batch; its checkout has no capacity: {}", violations.join("; "));
                return Ok(None);
            }
            let logs = receipt_path(self.cas_root, &repo, &batch.commit).parent().context("receipt directory")?.join("logs");
            std::fs::create_dir_all(&logs)?;
            let mut counts = Vec::new();
            let mut segments = Vec::new();
            for ran in batch.selections() {
                let (mut log, mut count) = (None, None);
                if self.testing {
                    // The verified-test guard creates this file when its
                    // command starts; no file means the command never ran.
                    let file = logs.join(format!("selected-tests-{}.log", uuid::Uuid::new_v4()));
                    println!("Batch test log: {}", file.display());
                    log = Some(file);
                    let path = tempfile::NamedTempFile::new_in(self.slots)?.into_temp_path();
                    count = Some(path.to_path_buf());
                    counts.push(path);
                }
                segments.push(Segment { ran, log, count, pass_lines: true, no_retries: true });
            }
            let finished = self.run(&repo, &repo, &repo, &target_dir, &segments, admission, ready)?;
            crate::factory_target_cache::parked::hold_live_size(&repo);
            let (started, not_run): (Vec<_>, Vec<_>) = segments.into_iter()
                .partition(|segment| segment.log.as_ref().is_none_or(|log| log.exists()));
            let ran = started.into_iter().map(|segment| batch.ran(segment.ran, segment.log)).collect::<Result<Vec<_>>>()?;
            let not_run = not_run.into_iter().map(|segment| segment.ran).collect();
            if finished.stopped {
                bail!("the batch builder was stopped ({}); its other runs queue again", finished.status);
            }
            let unchanged = require_unchanged_head(&repo, &batch.commit);
            if finished.status.success() && unchanged.is_ok() {
                return batch.pass(ran, finished.elapsed_ms as u64).map(Some);
            }
            let status = unchanged.err().map_or_else(|| finished.status.to_string(), |error| format!("{error:#}"));
            next = batch.split(waiter, status, ran, not_run).unwrap_or_else(|error| {
                println!("worker-check: building alone; the failed batch could not be split further: {error:#}");
                None
            });
        }
        Ok(None)
    }

    /// `admission` is released once the command has started.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run(&self, repo: &Path, workspace: &Path, cwd: &Path, target_dir: &Path, segments: &[Segment],
        admission: &mut Option<File>, ready: &dyn Fn() -> Result<()>) -> Result<Finished>
    {
        let Launch { cas_root, cache_store, config, slots, cargo, scope_runner, cassy_workspace, testing,
            live_headful, isolated_test_env, test_env, host_path_opt_out, .. } = *self;
        let first = segments.first().context("a worker check runs at least one selection")?;
        // A parked target may contain proof logs but no debug artifacts. Seed only
        // missing children from the published immutable baseline under the lane lock.
        if let Err(error) = Application.seed_worker_target_from_baseline(cache_store, repo) {
            tracing::warn!(%error, "worker target re-seed skipped; Cargo will rebuild privately");
        }
        if let Err(error) = crate::factory_review_scratch::seed_target_from_worker(cas_root, repo) {
            tracing::warn!(%error, "review worker seed skipped; Cargo will rebuild privately");
        }
        #[cfg(unix)]
        let target_lease = crate::factory_target_cache::owner::acquire(cache_store, repo)?;
        #[cfg(unix)]
        discard_shared_fingerprints(target_dir)?;
        if let Some(reason) = host_path_opt_out {
            println!("Worker test PATH: host opt-out: {reason}");
        }
        #[cfg(unix)]
        let test_path = if testing && host_path_opt_out.is_none() {
            Some(isolated_test_path(cargo, cwd, slots)?)
        } else { None };
        #[cfg(unix)]
        let private_cargo = test_path.as_ref().map(|(bin, _)| bin.path().join("cargo"));
        #[cfg(unix)]
        let cargo = private_cargo.as_deref().unwrap_or(cargo);
        let mut command = if let Some((count, log)) = first.count.as_ref().zip(first.log.as_ref()) {
            // Embed the shared zero-test guard so projects need no cas-src scripts.
            let verified = include_str!("../../../../scripts/run-verified-tests.sh");
            let mut command = if self.grouped_script || segments.len() > 1 {
                let mut group = Command::new("python3");
                group.arg("-c").arg(include_str!("../../../../scripts/worker-proof-group.py"))
                    .arg(verified).arg(cargo).arg(count).arg(log);
                group
            } else {
                let mut plain = Command::new("bash");
                plain.arg("-c").arg(verified).arg("worker-verified-tests");
                plain
            };
            if cassy_workspace {
                // Ignore archive roots that would redirect tests to another tree.
                command.env("CAS_TEST_WORKSPACE_ROOT", workspace)
                    .env("NEXTEST_WORKSPACE_ROOT", workspace);
            }
            // Match CI's caller environment at the test boundary. Admission and
            // lease handling still use the worker's own environment.
            for (key, _) in std::env::vars_os() {
                let name = key.as_encoded_bytes();
                if name.starts_with(b"CAS_FACTORY_")
                    || matches!(
                        name,
                        b"CAS_SESSION_ID"
                            | b"CAS_AGENT_ID"
                            | b"CAS_AGENT_NAME"
                            | b"CAS_AGENT_ROLE"
                            | b"CAS_SUPERVISOR_NAME"
                            | b"CAS_ROOT"
                            | b"CAS_CLONE_PATH"
                    )
                {
                    command.env_remove(key);
                }
            }
            command
                .env("VERIFIED_TEST_REPO_ROOT", workspace)
                .env("VERIFIED_TEST_COUNT_FILE", count)
                .env("VERIFIED_TEST_LOG", log)
                .env("CARGO", cargo);
            command.env("CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS", "120");
            command.env("CAS_WORKER_REDACT_NAMES", SECRET_ENV_NAMES);
            command
        } else {
            let mut command = Command::new(cargo);
            command.args(first.ran.cargo_args());
            // cas-edeb: a nested check must not reuse an outer test's lease runner.
            if let Some(variable) = crate::factory_target_cache::owner::host_runner_env() {
                command.env_remove(variable);
            }
            command
        };
        strip_secret_env(&mut command, if live_headful { &HEADFUL_CREDENTIALS } else { &[] });
        #[cfg(unix)]
        if testing
            && target_lease.is_none()
            && let Some(variable) = crate::factory_target_cache::owner::host_runner_env()
        {
            // Managed review checkouts have no lease-aware runner to replace this value.
            command.env_remove(variable);
        }
        #[cfg(unix)]
        if let Some((_, path)) = &test_path {
            command.env("PATH", path);
        }
        for (index, segment) in segments.iter().enumerate() {
            let Some((count, log)) = segment.count.as_ref().zip(segment.log.as_ref()) else { break };
            if index > 0 {
                command.arg("--and").arg(count).arg(log);
            }
            command.args(segment.ran.cargo_args());
            if segment.pass_lines {
                command.args(["--status-level", "pass"]);
            }
            if live_headful {
                command.args(["--success-output", "immediate"]);
            }
            if segment.no_retries {
                command.args(["--retries", "0"]);
            }
        }
        command
            .current_dir(workspace)
            .env("CARGO_TARGET_DIR", target_dir)
            .env("RUSTC_WRAPPER", "")
            .env("RUSTC_WORKSPACE_WRAPPER", "");
        // A separate short namespace leaves room for Unix socket fixture names.
        let temporary = crate::factory_scratch::prepare_test_tmp(cas_root, repo)?;
        for key in ["TMPDIR", "TMP", "TEMP"] {
            command.env(key, &temporary);
        }
        #[cfg(unix)]
        {
            use cas_mux::worker_sandbox::{SANDBOX_ENV, SCCACHE_DIR_ENV, SHADOW, sccache_dir};
            let sandboxed = cfg!(target_os = "macos") && std::env::var(SANDBOX_ENV).as_deref() == Ok(SHADOW);
            let private_cache = sandboxed.then(|| sccache_dir(&temporary)).flatten().filter(|dir| {
                std::env::var_os(SCCACHE_DIR_ENV).as_deref() == Some(dir.as_os_str())
            });
            command.env_remove(SCCACHE_DIR_ENV);
            if (!sandboxed || private_cache.is_some())
                && crate::factory_target_cache::owner::slot_key(target_dir).is_some()
                && let Some(cache) = worker_sccache()
            {
                let wrapper_dir = if let Some(dir) = private_cache.as_deref() {
                    std::fs::create_dir_all(dir)?;
                    command.env(SCCACHE_DIR_ENV, dir);
                    dir
                } else {
                    slots
                };
                command.env("RUSTC_WRAPPER", crate::factory_target_cache::owner::write_sccache_wrapper(wrapper_dir)?)
                    .env("CAS_WORKER_SCCACHE", cache)
                    .env("SCCACHE_IGNORE_SERVER_IO_ERROR", "1");
            }
        }
        for spec in test_env {
            let (key, value) = test_environment_spec(spec).expect("validated test environment");
            match value {
                Some(value) => { command.env(key, value); }
                None => { command.env_remove(key); }
            }
        }
        // Bootstrap/admission keep their inherited identity. Only the final
        // Cargo/test child receives this private configuration directory.
        if let Some(directory) = isolated_test_env {
            command.env("XDG_CONFIG_HOME", directory);
            println!("Worker test environment: provider credentials removed; private XDG_CONFIG_HOME");
        }
        let scope_directory = tempfile::tempdir_in(slots)?;
        let high = crate::factory_build_memory::memory_high(
            config.worker_memory_high_gib,
            config.max_concurrent_builders,
            &std::fs::read_to_string("/proc/meminfo").unwrap_or_default(),
        );
        let mut command = crate::factory_build_memory::scope_command(
            command, scope_runner, high, &scope_directory.path().join("started"),
        );
        #[cfg(unix)]
        if let Some(lease) = &target_lease {
            lease.inherit(&mut command);
            // cas-4ad0: test binaries start through a runner that closes the
            // inherited lease, so a test's leaked child cannot hold the worktree.
            if testing
                && let Some(variable) = crate::factory_target_cache::owner::host_runner_env()
            {
                let runner = crate::factory_target_cache::owner::write_release_runner(slots)?;
                command.env(variable, runner);
            }
        }
        #[cfg(unix)]
        {
            command.process_group(0);
        }
        #[cfg(unix)]
        let worker_signals = WorkerWaitSignals::install()?;
        ready()?;
        let started = std::time::Instant::now();
        let mut child = command
            .spawn()
            .context("start capped worker Cargo command")?;
        if let Some(admission) = admission.take() {
            FileExt::unlock(&admission)?;
        }
        let mut stopped = false;
        #[cfg(unix)]
        let status = wait_for_worker_command(&mut child, &mut stopped)?;
        #[cfg(not(unix))]
        let status = child.wait()?;
        #[cfg(unix)]
        drop(worker_signals);
        Ok(Finished { status, stopped, elapsed_ms: started.elapsed().as_millis() })
    }
}
