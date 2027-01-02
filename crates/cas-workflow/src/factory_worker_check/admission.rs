//! Build admission: the serialized admission lock, capped builder slots,
//! capacity refusals and the queue a detached run waits in for a slot.

use super::*;

pub(super) fn waiting_for_admission(reason: &str) -> String {
    format!("Waiting for build admission: {reason}.\nCapacity wait: keep the task in_progress and retain its lease. Do not set blocked, page the supervisor or arm retry reminders for capacity: a backgrounded run queues for a builder slot, starts when one frees and wakes you once with its result. Priority queues stay quiet, while disk waits share a supervisor notice after 20 minutes, or 5 when nothing is building, that updates only when waiting workers or reclaimable bytes change. Report an actual need for assistance immediately.")
}

/// A typed capacity refusal: retryable without rerunning anything before it.
#[derive(Debug)]
pub(super) struct AdmissionWait(pub(super) String);
impl std::fmt::Display for AdmissionWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for AdmissionWait {}

/// A queued run's admission retry interval; short in any unit-test process.
pub(super) fn admission_poll() -> std::time::Duration {
    if cas_runtime::in_unit_test_process() {
        std::time::Duration::from_millis(50)
    } else {
        std::time::Duration::from_secs(10)
    }
}

thread_local! {
    /// cas-fa0f: the detached run this thread produces; it owes its worker one
    /// completion wake, so it queues for admission instead of exiting.
    static QUEUED_RUN: std::cell::RefCell<Option<(PathBuf, String)>> = const { std::cell::RefCell::new(None) };
}

/// Queue this thread's admissions for `run` while the guard lives.
pub struct QueuedRun(());
impl QueuedRun {
    pub fn enter(root: &Path, run: &str) -> Self {
        QUEUED_RUN.with(|queued| *queued.borrow_mut() = Some((root.to_path_buf(), run.to_string())));
        Self(())
    }
}
impl Drop for QueuedRun {
    fn drop(&mut self) {
        QUEUED_RUN.with(|queued| *queued.borrow_mut() = None);
    }
}

/// The detached run this thread produces, when it may queue.
pub(super) fn queued_run() -> Option<String> {
    QUEUED_RUN.with(|queued| queued.borrow().as_ref().map(|(_, run)| run.clone()))
}

/// Retry `attempt` while it refuses for capacity and a queued run's worker is
/// still there to receive its completion. Each refusal refreshes the durable
/// capacity wait, which keeps the run's priority position and escalation.
/// A foreground refusal names `command`, the backgrounded form that queues.
pub(super) fn admit<T>(command: &str, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let mut queued_since = None;
    loop {
        match attempt() {
            Err(error) if error.downcast_ref::<AdmissionWait>().is_some()
                && QUEUED_RUN.with(|queued| queued.borrow().as_ref()
                    .is_some_and(|(root, run)| crate::factory_worker_runs::owner_current(root, run))) =>
            {
                if queued_since.is_none() {
                    queued_since = Some(std::time::Instant::now());
                    println!("worker-check: queued for build admission; this run starts when capacity frees and wakes its worker once.\n{error}");
                }
                std::thread::sleep(admission_poll());
            }
            Err(error) if queued_since.is_none() && error.downcast_ref::<AdmissionWait>().is_some() => {
                return Err(AdmissionWait(format!("{error}\nQueue it instead: {command}")).into());
            }
            result => {
                if let Some(since) = queued_since && result.is_ok() {
                    println!("worker-check: admitted after {}s in the build queue", since.elapsed().as_secs());
                }
                return result;
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct CapacityRefusal(pub(super) String);
impl std::fmt::Display for CapacityRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&waiting_for_admission(&self.0))
    }
}
impl std::error::Error for CapacityRefusal {}

/// The exact backgrounded form of this capped command: a detached, queued
/// run of this runner. Raw cargo is refused for workers (H-03, cas-23114).
/// It keeps the run's isolated test environment, so the queued run tests
/// what was asked. Each `--test-env` value was validated first and cannot
/// hold a credential: provider keys are only ever scrubbed, and a database
/// URL must be password-free. A value repeats only what its caller passed.
pub(super) fn queue_command(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> String {
    format!("mkdir -p target && {} > target/worker-check.log 2>&1", check_command(cas_root, args, isolated_test_env, test_env, true))
}

/// This capped command as a shell line, every word quoted for `sh`.
pub(super) fn check_command(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String], detach: bool) -> String {
    let quote = |arg: &str| if !arg.is_empty() && arg.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_@.+/=:,-".contains(&byte)) {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    };
    let mut options = String::new();
    if let Some(directory) = isolated_test_env {
        options.push_str(&format!(" --isolated-test-env {}", quote(&directory.display().to_string())));
    }
    for spec in test_env {
        options.push_str(&format!(" --test-env {}", quote(spec)));
    }
    let words = args.iter().map(|arg| quote(arg)).collect::<Vec<_>>().join(" ");
    let detach = if detach { " --detach" } else { "" };
    format!("cas factory worker-check --cas-root {}{options}{detach} -- {words}",
        quote(&cas_root.display().to_string()))
}

pub(super) fn recorded_refusal(root: &Path, repo: &Path, cause: &str, kind: crate::factory_capacity_wait::CapacityKind) -> anyhow::Error {
    let message = match crate::factory_capacity_wait::record_refusal_with_kind(root, repo, cause, kind, chrono::Utc::now()) {
        Ok(Some(wait)) => format!("{}\nCapacity wait recorded for {}.", waiting_for_admission(&wait.cause), wait.task_id),
        Ok(None) => waiting_for_admission(cause),
        Err(error) => format!("{}\nCapacity wait could not be recorded: {error}. Report storage/ownership assistance if needed.", waiting_for_admission(cause)),
    };
    AdmissionWait(message).into()
}

#[derive(Debug)]
pub struct BuilderSlot {
    pub(super) file: Option<File>,
    pub(super) index: usize,
    pub(super) root: PathBuf,
}

impl BuilderSlot {
    pub(super) fn audit(&self, event: &str) {
        use std::io::Write;
        // Never panic in Drop if a caller closes its log stream.
        let _ = writeln!(std::io::stdout().lock(), "worker-check slot: {}", serde_json::json!({
            "event": event,
            "utc": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "slot": self.index,
            "pid": std::process::id(),
            "root": self.root,
        }));
    }
}

impl Drop for BuilderSlot {
    fn drop(&mut self) {
        // Record while still locked: another holder's admission must follow
        // this release record, including on early error returns.
        self.audit("released");
        drop(self.file.take());
    }
}

pub fn acquire_slot(root: &Path, cap: usize) -> Result<BuilderSlot> {
    std::fs::create_dir_all(root)?;
    for index in 0..cap {
        let slot = lock_file(&root.join(cas_types::factory_scratch::slot_lock_name(index)))?;
        match slot.try_lock_exclusive() {
            Ok(()) => {
                let slot = BuilderSlot { file: Some(slot), index, root: root.to_path_buf() };
                slot.audit("admitted");
                return Ok(slot);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(CapacityRefusal(format!("max_concurrent_builders={cap} slots are occupied")).into())
}

/// cas-23114 (cas-2965): host-pressure admission for a capped build in `repo`.
/// A worker's build never takes CAS_FACTORY_BUILD_GUARD=off. The worker role
/// it runs under, or a live worker owning the checkout, makes it a worker's.
pub(super) fn inspect_build(root: &Path, config: &crate::config::FactoryConfig, repo: &Path, target_dir: Option<&Path>) -> crate::factory_build_guard::BuildGuardSnapshot {
    let worker = crate::harness_policy::is_worker_from_env()
        || crate::factory_worker_runs::worker_owned(root, repo);
    crate::factory_build_guard::inspect_build(root, config, worker, target_dir)
}

/// A factory daemon's candidate build takes the same admission and builder slot
/// as a capped check. Holding the returned file holds the slot.
pub fn admit_daemon_build(cas_root: &Path) -> std::result::Result<File, String> {
    admit_build(cas_root, None)
}

/// [`admit_daemon_build`] for a worker check in `repo` (cas-23114).
pub(super) fn admit_checkout_build(cas_root: &Path, repo: &Path) -> std::result::Result<File, String> {
    admit_build(cas_root, Some(repo))
}

fn admit_build(cas_root: &Path, repo: Option<&Path>) -> std::result::Result<File, String> {
    let admit = || -> Result<std::result::Result<File, String>> {
        let config = crate::config::Config::load(cas_root)?.factory();
        let slots = cas_root.join(cas_types::factory_scratch::WORKER_CHECK_SLOTS_DIR);
        std::fs::create_dir_all(&slots)?;
        let admission = lock_file(&slots.join(cas_types::factory_scratch::ADMISSION_LOCK_FILE))?;
        admission.lock_exclusive()?;
        let snapshot = match repo {
            Some(repo) => inspect_build(cas_root, &config, repo, None),
            None => crate::factory_build_guard::inspect(cas_root, &config, 1),
        };
        let violations = snapshot.violations();
        if !violations.is_empty() {
            return Ok(Err(violations.join("; ")));
        }
        for index in 0..config.max_concurrent_builders {
            let slot = lock_file(&slots.join(cas_types::factory_scratch::slot_lock_name(index)))?;
            if slot.try_lock_exclusive().is_ok() {
                report_disabled_admission(cas_root, &snapshot);
                return Ok(Ok(slot));
            }
        }
        Ok(Err(format!(
            "max_concurrent_builders={} slots are occupied",
            config.max_concurrent_builders
        )))
    };
    admit().unwrap_or_else(|error| Err(format!("{error:#}")))
}

// gate-audit[forward]: A completed admission can suppress the soft capacity policy through the operator env setting; hard slots have already been acquired.
pub(super) fn report_disabled_admission(root: &Path, snapshot: &crate::factory_build_guard::BuildGuardSnapshot) {
    if snapshot.disabled {
        let tag = crate::gates::override_tag("G-135", "Build admission accepted with CAS_FACTORY_BUILD_GUARD=off");
        crate::gates::facts::observe_cli_output(root, &tag);
        eprintln!("{tag}");
    }
}

pub(super) fn violation_refusal(root: &Path, repo: &Path, snapshot: &crate::factory_build_guard::BuildGuardSnapshot, violations: &[String]) -> anyhow::Error {
    let disk_wait = snapshot.disk.as_ref().and_then(|disk| disk.as_ref().ok()).is_some_and(|disk|
        crate::factory_build_guard::disk_pressure(disk, snapshot.live_cargo_workers.saturating_add(snapshot.requested_builders)));
    let kind = if disk_wait { crate::factory_capacity_wait::CapacityKind::Disk }
        else { crate::factory_capacity_wait::CapacityKind::Other };
    recorded_refusal(root, repo, &violations.join("; "), kind)
}

/// cas-45cd (GH #2165): changed-test classification costs minutes and its result
/// is thrown away when admission refuses. Refuse an obviously saturated host
/// (soft guard such as memory PSI, or every builder slot held) before
/// classifying, without taking any lock or slot. The authoritative check still
/// runs under the admission lock after classification.
pub(super) fn capacity_preflight(root: &Path, repo: &Path, config: &crate::config::FactoryConfig, slots: &Path, target_dir: &Path) -> Result<()> {
    let snapshot = inspect_build(root, config, repo, Some(target_dir));
    let violations = snapshot.violations();
    if !violations.is_empty() {
        return Err(violation_refusal(root, repo, &snapshot, &violations));
    }
    if available_slot_count(slots, config.max_concurrent_builders)? == 0 {
        return Err(recorded_refusal(root, repo,
            &format!("max_concurrent_builders={} slots are occupied", config.max_concurrent_builders),
            crate::factory_capacity_wait::CapacityKind::Other));
    }
    Ok(())
}

pub(super) fn available_slot_count(root: &Path, cap: usize) -> Result<usize> {
    std::fs::create_dir_all(root)?;
    let mut available = 0;
    for index in 0..cap {
        let slot = lock_file(&root.join(cas_types::factory_scratch::slot_lock_name(index)))?;
        match slot.try_lock_exclusive() {
            Ok(()) => available += 1,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(available)
}
