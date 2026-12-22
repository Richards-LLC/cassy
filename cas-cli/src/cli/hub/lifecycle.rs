use std::fs::OpenOptions;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::bounded_process::Command;
use crate::cli::{Cli, JsonReportedFailure, hub_service, json_error_message};
use crate::config::HubTransportMode;
use crate::hub::{
    DEFAULT_HUB_PORT, HubLockHolder, HubProcessRecord, HubRuntimePaths, TailscaleServeManager,
    TailscaleServeReceipt, TransportSecurity, validate_control_bind,
};

use super::{
    HUB_CONNECTION_DRAIN_TIMEOUT, HubDisplayState, HubServeArgs, PUBLICATION_PENDING,
    host_transport_mode, hub_display_state, hub_state_label, lock_holder_display_state,
    lock_holder_display_state_with_timeout, lock_holder_termination_message, process_is_running,
    publication_required, record_is_live, record_is_ready, render_status, status, tailscale_enabled,
};

const HUB_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const HUB_LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);
// Leave the launcher's readiness budget time to observe a peer or child exit.
pub(super) const HUB_STARTUP_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const _: () = assert!(HUB_STARTUP_LOCK_TIMEOUT.as_nanos() < HUB_LAUNCH_TIMEOUT.as_nanos());
const HUB_PEER_RECORD_PUBLISH_TIMEOUT: Duration = Duration::from_millis(250);
const HUB_PEER_RECORD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const OPERATOR_STOP_FILE: &str = "operator-stopped";

pub(super) fn clear_operator_stop(paths: &HubRuntimePaths) -> Result<()> {
    match std::fs::remove_file(paths.root().join(OPERATOR_STOP_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("clear explicit hub stop"),
    }
}

pub(super) fn hub_launch_timeout(tailscale_serve: bool) -> Duration {
    if tailscale_serve {
        HUB_LAUNCH_TIMEOUT + TailscaleServeManager::successful_ensure_budget()
    } else {
        HUB_LAUNCH_TIMEOUT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HubLaunchOrigin {
    Cli,
    Update,
    Worker,
}

impl HubLaunchOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Update => "update",
            Self::Worker => "worker",
        }
    }
}

fn cli_launch_origin() -> HubLaunchOrigin {
    if std::env::var("CAS_AGENT_ROLE").ok().as_deref() == Some("worker") {
        HubLaunchOrigin::Worker
    } else {
        HubLaunchOrigin::Cli
    }
}

/// A hub launched by a factory worker must leave both worker containment
/// tiers. The process-group tier is handled by `setsid`; the cgroup tier needs
/// the shared-server sibling scope and a pre-exec barrier.
fn factory_worker_session() -> Option<String> {
    if std::env::var("CAS_AGENT_ROLE").ok().as_deref() != Some("worker") {
        return None;
    }
    std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HubStartDecision {
    Keep,
    Restart {
        version_drift: bool,
        flags_differ: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HubRestartSpec {
    bind: IpAddr,
    pub(super) port: u16,
    pub(super) preferred_port: Option<u16>,
    pub(super) transport_mode: HubTransportMode,
    pub(super) tailscale_port: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HubRestartOutcome {
    pub(crate) transport_error: Option<String>,
    pub(crate) previous_version: Option<String>,
    pub(crate) current_version: Option<String>,
    pub(crate) service_managed: bool,
    pub(crate) prior_state: String,
    pub(crate) action: String,
    pub(crate) verified: bool,
    pub(crate) loopback_verified: bool,
    pub(crate) transport_verified: Option<bool>,
    pub(crate) transport_warning: Option<String>,
    pub(crate) recovery_attempted: bool,
    pub(crate) public_url: Option<String>,
    pub(crate) failure: Option<String>,
    pub(crate) remedy: Option<String>,
}

pub(super) struct HubUpdateVerification {
    public_url: Option<String>,
    pub(super) transport_verified: Option<bool>,
    pub(super) transport_warning: Option<String>,
    pub(super) remedy: Option<String>,
}

pub(super) fn resolved_tailscale_request(
    requested: bool,
    requested_port: u16,
    owned_receipt: Option<&TailscaleServeReceipt>,
) -> (bool, u16) {
    let port = if requested && requested_port == 443 {
        owned_receipt.map_or(requested_port, |receipt| receipt.https_port)
    } else {
        requested_port
    };
    (requested, port)
}

pub(super) fn resolve_lifecycle_tailscale_request(
    requested: bool,
    requested_port: u16,
    paths: &HubRuntimePaths,
) -> Result<(bool, u16)> {
    // Bad/unavailable Serve state is diagnosed by ensure() in the child, which
    // can retain a healthy loopback listener; it must not prevent the launch.
    let receipt = if requested {
        TailscaleServeManager::new(paths.root())
            .owned_receipt()
            .ok()
            .flatten()
    } else {
        None
    };
    let (enabled, port) = resolved_tailscale_request(
        requested,
        requested_port,
        receipt.as_ref(),
    );
    // A deliberate stop/loopback switch removes the ownership receipt, but
    // its verified teardown still carries the operator's stable HTTPS port.
    let port = if enabled && requested_port == 443 && receipt.is_none() {
        TailscaleServeManager::new(paths.root()).last_https_port().unwrap_or(port)
    } else { port };
    Ok((enabled, port))
}

pub(super) fn decide_live_start(
    record: &HubProcessRecord,
    args: &HubServeArgs,
    tailscale_serve: bool,
    tailscale_port: u16,
    binary_version: &str,
    publication_required: bool,
) -> HubStartDecision {
    let version_drift = record.version != binary_version;
    let tailscale_flags_differ = tailscale_enabled(record) != tailscale_serve
        || (tailscale_serve
            && record
                .tailscale_serve_port
                .is_some_and(|port| port != tailscale_port));
    let target_missing =
        tailscale_serve && !serve_request_settled(record, publication_required);
    let flags_differ = record.bind != args.bind.to_string()
        || record.port != args.port
        || tailscale_flags_differ
        || target_missing;

    if version_drift || flags_differ {
        HubStartDecision::Restart {
            version_drift,
            flags_differ,
        }
    } else {
        HubStartDecision::Keep
    }
}

/// Does an already-running hub satisfy the launch we were about to perform?
///
/// cas-bf90. Two concurrent lifecycle commands (`hub start` and `hub restart`)
/// both stop the old hub and both try to launch a replacement. Whichever
/// arrives second then waits on the machine lock — but the winner's brand-new
/// hub legitimately *holds* that lock, so the loser's wait condition can never
/// become true. It burned the full [`HUB_LIFECYCLE_TIMEOUT`] and then reported
/// failure, even though the state it wanted ("a hub matching my flags is
/// running") had already been reached. Measured before this predicate existed:
/// the losing command failed in ~80% of concurrent iterations, always after a
/// full 10 s stall.
///
/// The waiters asked "is the lock free?" when what they care about is "is a
/// satisfying hub live?". This answers the second question.
///
/// Deliberately NOT [`decide_live_start`]: that function drives whether to
/// restart, and its `record.port != args.port` comparison is right there and
/// must not change. Here an ephemeral request (`--port 0`) means "any port is
/// acceptable", so a hub on a kernel-assigned port does satisfy it — otherwise
/// this predicate could never be true for the `--port 0` callers that hit the
/// race most often.
pub(super) fn running_hub_satisfies_request(
    record: &HubProcessRecord,
    args: &HubServeArgs,
    tailscale_serve: bool,
    tailscale_port: u16,
    binary_version: &str,
    publication_required: bool,
) -> bool {
    if record.version != binary_version || record.bind != args.bind.to_string() {
        return false;
    }
    // Port 0 asks the kernel to choose; any concrete port honours that request.
    if args.port != 0 && record.port != args.port {
        return false;
    }
    if tailscale_enabled(record) != tailscale_serve {
        return false;
    }
    // A specific Serve port was requested: the live hub must be using it.
    if tailscale_serve
        && record
            .tailscale_serve_port
            .is_some_and(|port| port != tailscale_port)
    {
        return false;
    }
    if tailscale_serve && !serve_request_settled(record, publication_required) {
        return false;
    }
    true
}

/// A warned Auto hub satisfies local lifecycle requests while its background
/// publication is pending. Required callers demand a published route.
fn serve_request_settled(record: &HubProcessRecord, publication_required: bool) -> bool {
    match (&record.tailscale_serve_target, &record.transport_warning) {
        (Some(_), None) => true,
        (_, Some(_)) => !publication_required,
        (None, None) => false,
    }
}

/// What the caller intends to do once the hub is stopped.
///
/// cas-bf90. `stop_with_output` serves two very different callers. A plain
/// `cas hub stop` demands the machine actually end up without a hub, so a live
/// hub appearing mid-wait is a reason to keep waiting, never a success. A
/// stop-to-relaunch (`hub restart`, or `hub start` when flags differ) only
/// wants "a hub with these flags is running" — and a concurrent command may
/// have produced exactly that while we waited. Passing the intent explicitly
/// keeps those two meanings apart instead of overloading one wait.
struct RelaunchIntent<'a> {
    args: &'a HubServeArgs,
    tailscale_serve: bool,
    tailscale_port: u16,
}

/// How a stop resolved.
enum StopOutcome {
    /// The hub is gone and the machine is quiescent.
    Stopped(HubStopReceipt),
    /// A concurrent command already produced the hub the caller was going to
    /// relaunch. Only reachable with a [`RelaunchIntent`].
    ///
    /// The caller MUST return success directly rather than continuing into its
    /// relaunch: the teardown steps after the wait (`remove_process_record`,
    /// cgroup kill, Tailscale disable) would otherwise dismantle a healthy hub
    /// this command does not own.
    AlreadySatisfied(Box<HubProcessRecord>),
}

#[derive(Serialize)]
struct HubStopReceipt {
    stopped: bool,
    pid: Option<u32>,
    tailscale_serve_removed: bool,
    tailscale_warning: Option<String>,
}

#[derive(Serialize)]
struct HubRestartStopReceipt {
    stopped: bool,
    pid: Option<u32>,
    tailscale_serve_removed: Option<bool>,
    tailscale_warning: Option<String>,
    already_satisfied: bool,
}

struct HubStartOutcome {
    record: HubProcessRecord,
    already_satisfied: bool,
}

impl HubStartOutcome {
    fn into_restart_json(self) -> Result<serde_json::Value> {
        let mut value = serde_json::to_value(self.record)?;
        let object = value
            .as_object_mut()
            .context("hub process record must serialize as a JSON object")?;
        object.insert(
            "already_satisfied".to_owned(),
            serde_json::Value::Bool(self.already_satisfied),
        );
        Ok(value)
    }
}

impl From<HubStopReceipt> for HubRestartStopReceipt {
    fn from(stop: HubStopReceipt) -> Self {
        Self {
            stopped: stop.stopped,
            pid: stop.pid,
            tailscale_serve_removed: Some(stop.tailscale_serve_removed),
            tailscale_warning: stop.tailscale_warning,
            already_satisfied: false,
        }
    }
}

impl HubRestartStopReceipt {
    fn already_satisfied() -> Self {
        Self {
            stopped: false,
            pid: None,
            tailscale_serve_removed: None,
            tailscale_warning: None,
            already_satisfied: true,
        }
    }
}

enum StopWait {
    /// Keep the machine exclusive until old-generation cleanup finishes.
    Quiescent(crate::hub::HubInstanceLock),
    AlreadySatisfied(Box<HubProcessRecord>),
}

/// Wait for exclusive cleanup ownership, unless the relaunch is already done.
///
/// `settle_pid` is the hub we just signalled: quiescence additionally requires
/// that process to be gone. `stale_pid` is never accepted as satisfying — the
/// hub we are trying to replace must not be mistaken for the replacement.
// gate-audit[force]: selector Non-factory Hub process-stop strategy; stopping replacement processes still requires the machine lock.
fn wait_for_stop_or_satisfying_hub(
    paths: &HubRuntimePaths,
    settle_pid: Option<u32>,
    stale_pid: Option<u32>,
    timeout: Duration,
    relaunch: Option<&RelaunchIntent<'_>>,
    force: bool,
    stop_deadline: Option<crate::bounded_process::Deadline>,
) -> Result<StopWait> {
    #[cfg(debug_assertions)]
    mark_restart_stop_waiter_for_test()?;

    let deadline = Instant::now() + timeout;
    loop {
        ensure_stop_budget(stop_deadline)?;
        let holder = paths
            .lock_holders()
            .into_iter()
            .find(|holder| force || Some(holder.pid) != settle_pid);
        if let Some(holder) = holder.as_ref() && force {
            terminate_lock_holder_before(paths, holder, stop_deadline)?;
            continue;
        }
        let lock = paths.try_acquire_instance_lock()?;
        // A forced recovery owns the machine lock, which is authoritative for
        // hub lifetime. Older detached launchers can leave a reaped-late PID
        // after their listener and lock are already gone; waiting on kill(0)
        // alone then reports a false stop timeout.
        let quiescent = lock.is_some()
            && (force || settle_pid.is_none_or(|pid| !process_is_running(pid)));
        if quiescent {
            let mut lock = lock.expect("quiescence requires the machine lock");
            lock.set_phase("stopping")?;
            return Ok(StopWait::Quiescent(lock));
        }
        drop(lock);
        if let Some(intent) = relaunch
            && let Ok(record) = paths.read_process_record()
            && stale_pid != Some(record.pid)
            && running_hub_satisfies_request(
                &record,
                intent.args,
                intent.tailscale_serve,
                intent.tailscale_port,
                env!("CARGO_PKG_VERSION"),
                publication_required(),
            )
            && record_is_ready(paths, &record)
        {
            return Ok(StopWait::AlreadySatisfied(Box::new(record)));
        }
        if Instant::now() >= deadline {
            if let Some(holder) = holder.as_ref()
                && (force || !holder.is_stopping())
            {
                terminate_lock_holder_before(paths, holder, stop_deadline)?;
                continue;
            }
            match settle_pid {
                Some(pid) => anyhow::bail!(
                    "cas hub pid {pid} or its machine lock remained live after {:.1}s; no replacement was started",
                    timeout.as_secs_f64()
                ),
                None => anyhow::bail!(
                    "cas hub machine lock remained held after {:.1}s; the old instance may still be shutting down and no replacement was started",
                    timeout.as_secs_f64()
                ),
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn terminate_lock_holder(paths: &HubRuntimePaths, holder: &HubLockHolder) -> Result<()> {
    terminate_lock_holder_before(paths, holder, None)
}

fn terminate_lock_holder_before(
    paths: &HubRuntimePaths,
    holder: &HubLockHolder,
    stop_deadline: Option<crate::bounded_process::Deadline>,
) -> Result<()> {
    anyhow::ensure!(
        holder.pid != std::process::id(),
        "refusing to terminate the current cas hub lifecycle process"
    );
    eprintln!("{}", lock_holder_termination_message(paths, holder));

    #[cfg(unix)]
    {
        // SAFETY: the lock file itself proves this PID owns the private hub
        // lock; SIGTERM gives a normal hub a chance to release it cleanly.
        let result = unsafe { libc::kill(holder.pid as libc::pid_t, libc::SIGTERM) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).context("terminate wedged cas hub lock holder");
            }
        }
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/PID", &holder.pid.to_string()])
            .status()
            .context("terminate wedged cas hub lock holder")?;
    }

    let graceful_deadline = Instant::now() + stop_wait_budget(stop_deadline, HUB_CONNECTION_DRAIN_TIMEOUT);
    while Instant::now() < graceful_deadline {
        if let Some(lock) = paths.try_acquire_instance_lock()? {
            drop(lock);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    #[cfg(unix)]
    {
        // SAFETY: this is the same private lock owner that did not release
        // after SIGTERM; SIGKILL is the bounded final recovery step.
        let result = unsafe { libc::kill(holder.pid as libc::pid_t, libc::SIGKILL) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).context("force-terminate wedged cas hub lock holder");
            }
        }
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/F", "/PID", &holder.pid.to_string()])
            .status()
            .context("force-terminate wedged cas hub lock holder")?;
    }

    let kill_deadline = Instant::now() + stop_wait_budget(stop_deadline, HUB_CONNECTION_DRAIN_TIMEOUT);
    while Instant::now() < kill_deadline {
        if let Some(lock) = paths.try_acquire_instance_lock()? {
            drop(lock);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!(
        "cas hub lock holder pid {} did not release the machine lock after termination",
        holder.pid
    )
}

/// How a launch attempt resolved its race with a concurrent lifecycle command.
enum LaunchWait {
    /// We hold the machine lock and are responsible for launching.
    Acquired(crate::hub::HubInstanceLock),
    /// Someone else already launched the hub we wanted; nothing left to do.
    AlreadySatisfied(Box<HubProcessRecord>),
}

/// Wait for the machine lock, but stop early if the state we wanted arrives.
///
/// cas-bf90. [`crate::hub::HubRuntimePaths::wait_for_instance_lock`] asks only
/// "is the lock free?". When a concurrent `hub start`/`hub restart` has just
/// launched a healthy replacement, that replacement holds the lock for its
/// whole life, so the question can never become true and the caller fails after
/// the full timeout — despite the outcome it wanted already existing. This asks
/// the question the caller actually cares about alongside the lock.
///
/// The liveness probe is deliberately last: it is an HTTP health call, so the
/// cheap record/flag comparison rejects non-matching hubs first, and the probe
/// only runs while we are genuinely contended.
fn wait_for_lock_or_satisfying_hub(
    paths: &HubRuntimePaths,
    timeout: Duration,
    args: &HubServeArgs,
    tailscale_serve: bool,
    tailscale_port: u16,
) -> Result<LaunchWait> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lock) = paths.try_acquire_instance_lock()? {
            return Ok(LaunchWait::Acquired(lock));
        }
        hold_hub_test_barrier(
            "CAS_TEST_HUB_LAUNCH_WAIT_BARRIER",
            "launch-waiter",
            "release-launch-waiter",
            std::process::id(),
        )?;
        if let Ok(record) = paths.read_process_record()
            && running_hub_satisfies_request(
                &record,
                args,
                tailscale_serve,
                tailscale_port,
                env!("CARGO_PKG_VERSION"),
                publication_required(),
            )
            && record_is_ready(paths, &record)
        {
            return Ok(LaunchWait::AlreadySatisfied(Box::new(record)));
        }
        if Instant::now() >= deadline {
            if tailscale_serve
                && let Some(holder) = paths.lock_holders().into_iter().find(|holder| {
                    holder.phase.as_deref() == Some("starting")
                        && holder.age.is_some_and(|age| age < hub_launch_timeout(true))
                })
            {
                anyhow::bail!(
                    "cas hub launch waiter: {}; run `cas hub status` after startup completes",
                    hub_state_label(
                        lock_holder_display_state_with_timeout(&holder, hub_launch_timeout(true)),
                        holder.pid
                    )
                );
            }
            // Distinct from the runtime's generic lock-wait message on purpose:
            // three separate sites could previously emit identical text, so an
            // operator (or a test) could not tell which wait actually expired.
            anyhow::bail!(
                "cas hub launch waiter: machine lock remained held after {:.1}s and no running hub matched the requested flags; no replacement was started",
                timeout.as_secs_f64()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn start(args: &HubServeArgs, cli: &Cli, tailscale_serve: bool, tailscale_port: u16) -> Result<()> {
    validate_control_bind(SocketAddr::new(args.bind, args.port), TransportSecurity::Plaintext)?;
    clear_operator_stop(&HubRuntimePaths::default_for_user()?)?;
    if hub_service::installed_service_exists()? {
        let paths = HubRuntimePaths::default_for_user()?;
        let (enabled, port) = resolve_lifecycle_tailscale_request(tailscale_serve, tailscale_port, &paths)?;
        let record = paths.read_process_record().ok();
        anyhow::ensure!(args.port == 0 || args.port == DEFAULT_HUB_PORT
            || record.as_ref().is_some_and(|record| record.port == args.port),
            "The installed hub service owns its listener port.\nUse `cas hub restart`, or uninstall the service to choose another port.");
        let mut request = args.clone();
        if request.port == DEFAULT_HUB_PORT {
            // A flagless start inherits the installed service's listener.
            request.port = 0;
        }
        if record.as_ref().is_some_and(|record| {
            record.launched_by.as_deref() == Some("service")
                && record_is_ready(&paths, record)
                && running_hub_satisfies_request(
                    record, &request, enabled, port, env!("CARGO_PKG_VERSION"),
                    publication_required(),
                )
        }) {
            return status(cli);
        }
        if hub_service::restart_supervised(cli, enabled, port)? {
            return status(cli);
        }
    }
    start_with_output_from(
        args,
        cli,
        tailscale_serve,
        tailscale_port,
        true,
        cli_launch_origin(),
    )
}

// gate-audit[force]: selector Uses the existing process and lock checks for forced hub recovery.
pub(super) fn restart(
    serve: &HubServeArgs,
    cli: &Cli,
    requested: bool,
    requested_port: u16,
) -> Result<()> {
    validate_control_bind(
        SocketAddr::new(serve.bind, serve.port),
        TransportSecurity::Plaintext,
    )?;
    let paths = HubRuntimePaths::default_for_user()?;
    let (tailscale_serve, tailscale_port) =
        resolve_lifecycle_tailscale_request(requested, requested_port, &paths)?;
    clear_operator_stop(&paths)?;
    if hub_service::restart_supervised(cli, tailscale_serve, tailscale_port)? {
        return status(cli);
    }
    // `hub restart` is a stop-to-relaunch, so its stop carries the
    // intent: if a concurrent lifecycle command already produced a hub
    // with these flags, the restart's goal is met and waiting out the
    // machine lock would be exactly the cas-bf90 stall. Plain
    // `hub stop` still goes through stop(), which passes no intent.
    match stop_with_output(
        cli,
        !cli.json,
        Some(RelaunchIntent {
            args: serve,
            tailscale_serve,
            tailscale_port,
        }),
        serve.force,
    )? {
        StopOutcome::AlreadySatisfied(record) => {
            if cli.json {
                let stop = HubRestartStopReceipt::already_satisfied();
                let start = HubStartOutcome {
                    record: *record,
                    already_satisfied: true,
                }
                .into_restart_json()?;
                println!(
                    "{}",
                    serde_json::json!({"stop": stop, "start": start})
                );
            } else {
                println!(
                    "hub already running (pid {}, version {}) — a concurrent start won the race",
                    record.pid, record.version
                );
            }
            Ok(())
        }
        StopOutcome::Stopped(stop) => {
            let stop = HubRestartStopReceipt::from(stop);
            let start = match start_with_output_resolved(
                serve,
                cli,
                tailscale_serve,
                tailscale_port,
                !cli.json,
                cli_launch_origin(),
            ) {
                Ok(start) => start,
                Err(error) if cli.json => {
                    let message = json_error_message(&error);
                    println!(
                        "{}",
                        serde_json::json!({
                            "status": "error",
                            "message": message,
                            "stop": stop,
                        })
                    );
                    return Err(JsonReportedFailure(error).into());
                }
                Err(error) => return Err(error),
            };
            if cli.json {
                let start = start.into_restart_json()?;
                println!("{}", serde_json::json!({"stop": stop, "start": start}));
            }
            Ok(())
        }
    }
}

fn start_with_output_from(
    args: &HubServeArgs,
    cli: &Cli,
    tailscale_serve: bool,
    tailscale_port: u16,
    emit_output: bool,
    launch_origin: HubLaunchOrigin,
) -> Result<()> {
    let paths = HubRuntimePaths::default_for_user()?;
    validate_control_bind(
        SocketAddr::new(args.bind, args.port),
        TransportSecurity::Plaintext,
    )?;
    crate::hub::ensure_private_dir(paths.root())?;
    let (tailscale_serve, tailscale_port) = resolve_lifecycle_tailscale_request(
        tailscale_serve,
        tailscale_port,
        &paths,
    )?;
    start_with_output_resolved(
        args,
        cli,
        tailscale_serve,
        tailscale_port,
        emit_output,
        launch_origin,
    )
    .map(|_| ())
}

fn peer_hub_record_after_child_exit(
    paths: &HubRuntimePaths,
    launcher_pid: u32,
) -> Result<Option<u32>> {
    let mut deadline = None;
    loop {
        let peer_holders = paths
            .lock_holders()
            .into_iter()
            .filter(|holder| holder.pid != launcher_pid && process_is_running(holder.pid))
            .map(|holder| holder.pid)
            .collect::<Vec<_>>();
        if let Some(record) = paths.read_process_record().ok()
            && peer_holders.contains(&record.pid)
        {
            return Ok(Some(record.pid));
        }
        if peer_holders.is_empty() {
            return Ok(None);
        }
        if deadline.is_none() {
            hold_hub_test_barrier(
                "CAS_TEST_HUB_PEER_RECORD_WAIT_BARRIER",
                "peer-record-wait",
                "release-peer-record-wait",
                launcher_pid,
            )?;
            deadline = Some(Instant::now() + HUB_PEER_RECORD_PUBLISH_TIMEOUT);
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        std::thread::sleep(HUB_PEER_RECORD_POLL_INTERVAL);
    }
}

// gate-audit[force]: selector Non-factory Hub lifecycle recovery; lock ownership and process identity remain enforced.
fn start_with_output_resolved(
    args: &HubServeArgs,
    cli: &Cli,
    tailscale_serve: bool,
    tailscale_port: u16,
    emit_output: bool,
    launch_origin: HubLaunchOrigin,
) -> Result<HubStartOutcome> {
    let paths = HubRuntimePaths::default_for_user()?;
    validate_control_bind(
        SocketAddr::new(args.bind, args.port),
        TransportSecurity::Plaintext,
    )?;
    crate::hub::ensure_private_dir(paths.root())?;
    match paths.read_process_record() {
        Ok(record) if record_is_ready(&paths, &record) => {
            match decide_live_start(
                &record,
                args,
                tailscale_serve,
                tailscale_port,
                env!("CARGO_PKG_VERSION"),
                publication_required(),
            ) {
                HubStartDecision::Keep => {
                    if emit_output {
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::json!({
                                    "running": true,
                                    "record": record,
                                    "binary": env!("CARGO_PKG_VERSION"),
                                })
                            );
                        } else {
                            println!(
                                "{}",
                                render_status(
                                    &record,
                                    HubDisplayState::Running,
                                    env!("CARGO_PKG_VERSION"),
                                )
                            );
                        }
                    }
                    return Ok(HubStartOutcome {
                        record,
                        already_satisfied: true,
                    });
                }
                HubStartDecision::Restart {
                    version_drift,
                    flags_differ,
                } => {
                    if emit_output && !cli.json {
                        let detail = match (version_drift, flags_differ) {
                            (true, true) => format!(
                                "binary is {} / flags differ",
                                env!("CARGO_PKG_VERSION")
                            ),
                            (true, false) => {
                                format!("binary is {}", env!("CARGO_PKG_VERSION"))
                            }
                            (false, true) => "flags differ".to_owned(),
                            (false, false) => unreachable!("restart requires drift"),
                        };
                        println!(
                            "hub running (pid {}, version {}) — {detail}; restarting…",
                            record.pid, record.version
                        );
                    }
                    if let StopOutcome::AlreadySatisfied(record) = stop_with_output(
                        cli,
                        emit_output,
                        Some(RelaunchIntent {
                            args,
                            tailscale_serve,
                            tailscale_port,
                        }),
                        args.force,
                    )? {
                        if emit_output && cli.json {
                            println!("{}", serde_json::to_string(&record)?);
                        } else if emit_output {
                            println!(
                                "hub already running (pid {}, version {}) — a concurrent start won the race",
                                record.pid, record.version
                            );
                        }
                        return Ok(HubStartOutcome {
                            record: *record,
                            already_satisfied: true,
                        });
                    }
                    return start_with_output_resolved(
                        args,
                        cli,
                        tailscale_serve,
                        tailscale_port,
                        emit_output,
                        launch_origin,
                    );
                }
            }
        }
        Ok(_) | Err(_) => {}
    }
    // A missing/stale PID record is not ownership evidence. Acquire the
    // authoritative machine lock before cleaning stale state or launching a
    // replacement, then release it immediately before the child takes over.
    //
    // cas-bf90: race a concurrent lifecycle command rather than only the lock.
    // If that command's replacement hub is already up and satisfies what we
    // were about to launch, we are done — waiting out the full timeout on a
    // lock its healthy hub legitimately holds produced a guaranteed stall and a
    // spurious failure.
    let launch_guard = match wait_for_lock_or_satisfying_hub(
        &paths,
        HUB_LIFECYCLE_TIMEOUT,
        args,
        tailscale_serve,
        tailscale_port,
    )? {
        LaunchWait::Acquired(lock) => lock,
        LaunchWait::AlreadySatisfied(record) => {
            if emit_output && cli.json {
                println!("{}", serde_json::to_string(&record)?);
            } else if emit_output {
                println!(
                    "hub already running (pid {}, version {}) — a concurrent start won the race",
                    record.pid, record.version
                );
            }
            return Ok(HubStartOutcome {
                record: *record,
                already_satisfied: true,
            });
        }
    };
    cleanup_stale_launcher_files(paths.root());
    let prior_record = paths.read_process_record().ok();
    let stale_cgroup = prior_record.as_ref().and_then(|record| record.cgroup.clone());
    let prior_serve_target = prior_record.as_ref().and_then(|record| {
        Some((record.tailscale_serve_port?, record.tailscale_serve_target.clone()?))
    });
    // A killed hub cannot tear down its owned proxy. Once exclusive ownership
    // is proven, remove only the exact unchanged mapping described by its
    // private receipt; this also recovers record-absent abrupt deaths.
    let _ = TailscaleServeManager::new(paths.root()).disable_owned();
    if let Some(cgroup) = stale_cgroup {
        let _ = crate::ui::factory::cgroup::kill_scope(&cgroup);
        crate::ui::factory::cgroup::remove_scope(&cgroup);
    }
    paths.remove_process_record()?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log_path())?;
    let error_log = log.try_clone()?;
    let launched_at = chrono::Utc::now().to_rfc3339();
    let stamp = chrono::Utc::now().timestamp_micros();
    let launcher_pid_file = paths
        .root()
        .join(format!(".launcher-{stamp}-{}.pid", std::process::id()));
    let launch_file = paths
        .root()
        .join(format!(".launcher-{stamp}-{}.go", std::process::id()));
    let startup_error_file = paths
        .root()
        .join(format!(".launcher-{stamp}-{}.error", std::process::id()));
    let _startup_error_file_guard = ScopedFile::new(startup_error_file.clone());
    let _launcher_pid_file_guard = ScopedFile::new(launcher_pid_file.clone());
    let _launch_file_guard = ScopedFile::new(launch_file.clone());

    // The shell is only a barrier launcher. It is placed in its final cgroup
    // before it forks or execs anything, then execs the hub in the same fresh
    // session. Thus the recorded hub pid is also the session/process-group
    // leader and worker cgroup teardown cannot reach it.
    #[cfg(unix)]
    let launcher_script = r#"printf '%s' "$$" > "$1"; while [ ! -f "$2" ]; do /bin/sleep 0.01; done; cgroup=; IFS= read -r cgroup < "$2" || :; shift 2; if [ -n "$cgroup" ]; then set -- "$@" --cgroup "$cgroup"; fi; exec "$0" "$@""#;
    #[cfg(not(unix))]
    let launcher_script = r#"printf '%s' "$$" > "$1"; while [ ! -f "$2" ]; do sleep 0.01; done; cgroup=; IFS= read -r cgroup < "$2" || :; shift 2; if [ -n "$cgroup" ]; then set -- "$@" --cgroup "$cgroup"; fi; exec "$0" "$@""#;
    let executable = std::env::current_exe()?;
    #[cfg(unix)]
    let mut command = Command::new("/bin/sh");
    #[cfg(not(unix))]
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(launcher_script)
        .arg(&executable)
        .arg(&launcher_pid_file)
        .arg(&launch_file)
        .arg("hub")
        .arg("serve")
        .arg("--bind")
        .arg(args.bind.to_string())
        .arg("--port")
        .arg(args.port.to_string())
        .arg("--launched-by")
        .arg(launch_origin.as_str())
        .arg("--launched-at")
        .arg(&launched_at)
        .arg("--startup-error-file")
        .arg(&startup_error_file)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(error_log));
    if tailscale_serve {
        command
            .arg("--tailscale-serve")
            .arg("--tailscale-serve-port")
            .arg(tailscale_port.to_string());
    } else {
        command.arg("--no-tailscale-serve");
    }
    if let Some(executable) = std::env::var_os("TAILSCALE").filter(|value| !value.is_empty()) {
        command.env("TAILSCALE", executable);
    }
    if let Some(socket) = std::env::var_os("TAILSCALE_SOCKET")
        .or_else(|| TailscaleServeManager::new(paths.root()).socket().map(ToOwned::to_owned)) {
        command.env("TAILSCALE_SOCKET", socket);
    }
    if let Some(port) = args.preferred_port {
        command.arg("--preferred-port").arg(port.to_string());
    }
    if let Some((port, target)) = prior_serve_target {
        command
            .arg("--prior-tailscale-serve-port")
            .arg(port.to_string())
            .arg("--prior-tailscale-serve-target")
            .arg(target);
    }
    #[cfg(unix)]
    {
        // SAFETY: setsid is async-signal-safe and runs in the child between
        // fork and exec. The shell then execs the hub without forking again.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().context("spawn detached cas hub launcher")?;
    let launcher_pid = match read_published_pid(&launcher_pid_file) {
        Ok(pid) => pid,
        Err(error) => {
            terminate_failed_launch(&mut child, None);
            return Err(error);
        }
    };
    let cgroup = factory_worker_session().and_then(|session| {
        crate::ui::factory::cgroup::join_shared_scope(
            &session,
            &format!("hub-{launcher_pid}"),
            launcher_pid,
        )
    });
    drop(launch_guard);
    hold_hub_test_barrier(
        "CAS_TEST_HUB_LAUNCH_BARRIER",
        "launcher",
        "release-launchers",
        launcher_pid,
    )?;
    let launch_metadata = cgroup
        .as_deref()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Err(error) = std::fs::write(&launch_file, launch_metadata) {
        terminate_failed_launch(&mut child, cgroup.as_deref());
        return Err(error.into());
    }
    hold_hub_test_barrier(
        "CAS_TEST_HUB_LAUNCH_BARRIER",
        "monitor",
        "release-monitors",
        launcher_pid,
    )?;

    let deadline = Instant::now() + hub_launch_timeout(tailscale_serve);
    while Instant::now() < deadline {
        if let Ok(record) = paths.read_process_record() {
            if record_is_ready(&paths, &record) {
                let already_satisfied = record.pid != launcher_pid
                    || record.launched_at.as_deref() != Some(launched_at.as_str());
                if already_satisfied {
                    terminate_failed_launch(&mut child, cgroup.as_deref());
                }
                if let Err(error) = hold_hub_test_barrier(
                    "CAS_TEST_HUB_READY_BARRIER",
                    "ready-observer",
                    "release-ready-observers",
                    launcher_pid,
                ) {
                    terminate_failed_launch(&mut child, cgroup.as_deref());
                    return Err(error);
                }
                if tailscale_serve && host_transport_mode()? == HubTransportMode::Required
                    && let Some(warning) = &record.transport_warning
                {
                    let warning = warning.clone();
                    stop_with_output(cli, false, None, false)?;
                    anyhow::bail!("Tailscale Serve failed: {warning}; use `cas hub start --loopback` for local access");
                }
                if emit_output && cli.json {
                    println!("{}", serde_json::to_string(&record)?);
                } else if emit_output {
                    let endpoint = record
                        .public_url
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("http://{}:{}", record.bind, record.port));
                    println!("Cassy hub started at {endpoint} (pid {})", record.pid);
                }
                return Ok(HubStartOutcome {
                    record,
                    already_satisfied,
                });
            }
        }
        if let Some(status) = child.try_wait().context("poll detached cas hub")? {
            let winner_pid = peer_hub_record_after_child_exit(&paths, launcher_pid)?;
            if let Some(winner_pid) = winner_pid {
                let error = anyhow::anyhow!(
                    "another cas hub instance won the machine lock (pid {winner_pid}); replacement process exited with {status} before becoming ready; inspect {}",
                    paths.log_path().display()
                );
                terminate_failed_launch(&mut child, cgroup.as_deref());
                return Err(error);
            }
            let startup_reason = std::fs::read_to_string(&startup_error_file)
                .ok()
                .filter(|reason| !reason.trim().is_empty())
                .map(|reason| format!(": {}", reason.trim()))
                .unwrap_or_default();
            let error = anyhow::anyhow!(
                "cas hub replacement exited with {status} before becoming ready{startup_reason}; inspect {}",
                paths.log_path().display()
            );
            terminate_failed_launch(&mut child, cgroup.as_deref());
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Ok(record) = paths.read_process_record()
        && record.pid != launcher_pid
        && record_is_live(&record)
        && running_hub_satisfies_request(
            &record,
            args,
            tailscale_serve,
            tailscale_port,
            env!("CARGO_PKG_VERSION"),
            publication_required(),
        )
    {
        if record_is_ready(&paths, &record) {
            terminate_failed_launch(&mut child, cgroup.as_deref());
            return Ok(HubStartOutcome {
                record,
                already_satisfied: true,
            });
        }
        if paths
            .lock_holders()
            .iter()
            .any(|holder| holder.pid == record.pid)
        {
            let pid = record.pid;
            terminate_failed_launch(&mut child, cgroup.as_deref());
            anyhow::bail!(
                "another cas hub instance won the machine lock (pid {pid}); this restart launch did not become ready before timeout; inspect {}",
                paths.log_path().display()
            );
        }
    }
    let error = anyhow::anyhow!(
        "cas hub did not become ready; inspect {}",
        paths.log_path().display()
    );
    terminate_failed_launch(&mut child, cgroup.as_deref());
    Err(error)
}

struct ScopedFile(std::path::PathBuf);

fn cleanup_stale_launcher_files(root: &std::path::Path) {
    cleanup_stale_launcher_files_with(root, process_is_running);
}

pub(super) fn cleanup_stale_launcher_files_with(
    root: &std::path::Path,
    is_alive: impl Fn(u32) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(name) = name.strip_prefix(".launcher-") else {
            continue;
        };
        let Some((stem, extension)) = name.rsplit_once('.') else {
            continue;
        };
        if !matches!(extension, "pid" | "go" | "error") {
            continue;
        }
        let Some((stamp, pid)) = stem.rsplit_once('-') else {
            continue;
        };
        if stamp.parse::<i64>().is_err() {
            continue;
        }
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if pid == 0 || pid > i32::MAX as u32 || is_alive(pid) {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

impl ScopedFile {
    fn new(path: std::path::PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for ScopedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn read_published_pid(path: &std::path::Path) -> Result<u32> {
    let deadline = Instant::now() + HUB_LAUNCH_TIMEOUT;
    loop {
        if let Ok(contents) = std::fs::read_to_string(path)
            && let Ok(pid) = contents.trim().parse::<u32>()
        {
            return Ok(pid);
        }
        if Instant::now() >= deadline {
            anyhow::bail!("hub launcher never published its pid");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn terminate_failed_launch(
    child: &mut std::process::Child,
    cgroup: Option<&std::path::Path>,
) {
    if let Some(cgroup) = cgroup {
        let _ = crate::ui::factory::cgroup::kill_scope(cgroup);
    }
    let _ = child.kill();
    let _ = child.wait();
    if let Some(cgroup) = cgroup {
        crate::ui::factory::cgroup::remove_scope(cgroup);
    }
}

#[cfg(debug_assertions)]
pub(super) fn hold_hub_test_barrier(
    environment: &str,
    marker: &str,
    release: &str,
    pid: u32,
) -> Result<()> {
    use std::fs;
    use std::path::PathBuf;

    let Some(root) = std::env::var_os(environment) else {
        return Ok(());
    };
    let root = PathBuf::from(root);
    fs::create_dir_all(&root)?;
    fs::write(
        root.join(format!("{marker}-{pid}")),
        format!("{}\n", std::process::id()),
    )?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !root.join(release).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::ensure!(
        root.join(release).exists(),
        "test hub barrier {environment} timed out"
    );
    Ok(())
}

#[cfg(not(debug_assertions))]
pub(super) fn hold_hub_test_barrier(
    _environment: &str,
    _marker: &str,
    _release: &str,
    _pid: u32,
) -> Result<()> {
    Ok(())
}

#[cfg(debug_assertions)]
fn mark_restart_stop_waiter_for_test() -> Result<()> {
    let Some(root) = std::env::var_os("CAS_TEST_HUB_LOCK_RELEASE_BARRIER") else {
        return Ok(());
    };
    let root = std::path::PathBuf::from(root);
    std::fs::write(
        root.join(format!("restart-stop-waiter-{}", std::process::id())),
        b"waiting\n",
    )?;
    Ok(())
}

pub(super) fn stop(cli: &Cli, force: bool) -> Result<()> {
    let paths = HubRuntimePaths::default_for_user()?;
    crate::hub::ensure_private_dir(paths.root())?;
    // Record intent before stopping: even a failed stop must not authorize
    // update (including install-on-publish) to relaunch the hub later.
    std::fs::write(paths.root().join(OPERATOR_STOP_FILE), chrono::Utc::now().to_rfc3339())
        .context("record explicit hub stop")?;
    let deadline = hub_service::stop_deadline();
    hub_service::stop_supervised(deadline)?;
    // No relaunch intent: a live hub can never mean success here, so this
    // keeps the pre-cas-bf90 behaviour exactly.
    stop_with_output_before(cli, true, None, force, Some(deadline)).map(|_| ())
}

/// Stop a live hub that is outside the installed service before the service
/// manager is asked to start its own instance.
pub(crate) fn stop_for_service(cli: &Cli, force: bool) -> Result<()> {
    stop_with_output(cli, false, None, force).map(|_| ())
}

fn stop_with_output(
    cli: &Cli,
    emit_output: bool,
    relaunch: Option<RelaunchIntent<'_>>,
    force: bool,
) -> Result<StopOutcome> {
    stop_with_output_before(cli, emit_output, relaunch, force, None)
}

fn stop_wait_budget(deadline: Option<crate::bounded_process::Deadline>, cap: Duration) -> Duration {
    deadline.map_or(cap, |deadline| deadline.remaining().min(cap))
}

fn ensure_stop_budget(deadline: Option<crate::bounded_process::Deadline>) -> Result<()> {
    anyhow::ensure!(deadline.is_none_or(|deadline| !deadline.remaining().is_zero()),
        "cas hub stop exceeded its 15s end-state budget");
    Ok(())
}

fn stop_with_output_before(
    cli: &Cli,
    emit_output: bool,
    relaunch: Option<RelaunchIntent<'_>>,
    force: bool,
    stop_deadline: Option<crate::bounded_process::Deadline>,
) -> Result<StopOutcome> {
    ensure_stop_budget(stop_deadline)?;
    let paths = HubRuntimePaths::default_for_user()?;
    let record = paths.read_process_record().ok();
    let stale_pid = record.as_ref().map(|record| record.pid);
    let hub_cgroup = record.as_ref().and_then(|record| record.cgroup.clone());
    let manager = TailscaleServeManager::new(paths.root());
    let tailscale_manager = match stop_deadline {
        Some(deadline) => manager.within_deadline(deadline),
        None => manager,
    };
    // Capture the exact mapping we own before asking the hub to exit. The
    // foreground process now always tears it down on SIGTERM, so stop must
    // judge the final outcome instead of which process issued `serve off`.
    let owned_tailscale_receipt = tailscale_manager.owned_receipt();
    let cleanup_lock = if record.as_ref().is_some_and(record_is_live) {
        let record = record.as_ref().expect("live record exists");
        #[cfg(unix)]
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(record.pid as i32),
            nix::sys::signal::Signal::SIGTERM,
        )?;
        #[cfg(windows)]
        Command::new("taskkill")
            .args(["/PID", &record.pid.to_string()])
            .status()?;
        hold_hub_test_barrier(
            "CAS_TEST_HUB_STOP_WAIT_BARRIER",
            "stop-wait",
            "release-stop-wait",
            std::process::id(),
        )?;
        wait_for_stop_or_satisfying_hub(
            &paths,
            Some(record.pid),
            stale_pid,
            stop_wait_budget(stop_deadline, HUB_LIFECYCLE_TIMEOUT),
            relaunch.as_ref(),
            force,
            stop_deadline,
        )?
    } else {
        // Record absence does not authorize stale cleanup: a shutting-down hub
        // may already have removed it while still holding the machine lock.
        wait_for_stop_or_satisfying_hub(
            &paths,
            None,
            stale_pid,
            stop_wait_budget(stop_deadline, HUB_LIFECYCLE_TIMEOUT),
            relaunch.as_ref(),
            force,
            stop_deadline,
        )?
    };
    let cleanup_lock = match cleanup_lock {
        StopWait::AlreadySatisfied(record) => {
            // Adoption skips teardown of the live peer, but not removal of an
            // empty old scope. Never kill here or remove a shared/ancestor
            // scope containing the winner (including legacy shared scopes).
            if let Some(old_scope) = hub_cgroup.as_deref()
                && record.cgroup.as_deref().is_none_or(|live_scope| !live_scope.starts_with(old_scope))
            {
                crate::ui::factory::cgroup::remove_scope(old_scope);
            }
            return Ok(StopOutcome::AlreadySatisfied(record));
        }
        StopWait::Quiescent(lock) => lock,
    };
    hold_hub_test_barrier(
        "CAS_TEST_HUB_STOP_CLEANUP_BARRIER",
        "stop-cleanup",
        "release-stop-cleanup",
        std::process::id(),
    )?;
    if let Some(cgroup) = hub_cgroup {
        if let Err(error) = crate::ui::factory::cgroup::kill_scope(&cgroup) {
            tracing::warn!(
                cgroup = %cgroup.display(),
                error = %error,
                "cas-8716: failed to drain the detached hub cgroup"
            );
        }
        crate::ui::factory::cgroup::remove_scope(&cgroup);
    }
    let tailscale_result = tailscale_manager.disable_owned();
    let tailscale_outcome = match tailscale_result {
        Ok(Some(receipt)) => Ok((true, Some(receipt))),
        Ok(None) => match owned_tailscale_receipt {
            Ok(Some(receipt)) => tailscale_manager
                .mapping_is_absent(&receipt)
                .map(|absent| (absent, None)),
            Ok(None) => Ok((false, None)),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    paths.remove_process_record()?;
    ensure_stop_budget(stop_deadline)?;
    // Launchers and foreground hubs publish under this same machine lock.
    // Releasing it before cleanup would let a replacement's record or owned
    // Tailscale mapping be removed by the previous generation's stop.
    drop(cleanup_lock);
    let receipt = HubStopReceipt {
        stopped: true,
        pid: record.as_ref().map(|record| record.pid),
        tailscale_serve_removed: matches!(&tailscale_outcome, Ok((true, _))),
        tailscale_warning: tailscale_outcome
            .as_ref()
            .err()
            .map(ToString::to_string),
    };
    if emit_output && cli.json {
        println!("{}", serde_json::to_string(&receipt)?);
    } else if emit_output {
        if let Some(record) = &record {
            println!("Cassy hub stopped (pid {})", record.pid);
        } else {
            println!("Cassy hub was not running");
        }
        match &tailscale_outcome {
            Ok((true, Some(receipt))) => println!(
                "Removed Cassy Tailscale Serve mapping at {}",
                receipt.public_url
            ),
            Ok((true, None)) => {
                println!("Cassy Tailscale Serve mapping was removed as the hub exited")
            }
            Ok((false, _)) => {}
            Err(error) => eprintln!("Tailscale Serve mapping left untouched: {error}"),
        }
    }
    Ok(StopOutcome::Stopped(receipt))
}

fn update_prior_state(
    paths: &HubRuntimePaths,
    record: Option<&HubProcessRecord>,
    holder: Option<&HubLockHolder>,
    has_receipt: bool,
) -> &'static str {
    let state = record.map(|record| hub_display_state(paths, record)).or_else(|| {
        holder.map(lock_holder_display_state)
    });
    match state {
        Some(HubDisplayState::Exited) => "exited",
        Some(HubDisplayState::Starting { wedged: false, .. }) => "starting",
        Some(HubDisplayState::Starting { wedged: true, .. }) => "startup_wedged",
        Some(HubDisplayState::Stopping { .. }) => "stopping",
        Some(HubDisplayState::Unresponsive { .. }) => "unresponsive",
        Some(HubDisplayState::Running) => "running",
        None if has_receipt => "exited",
        None => "none",
    }
}

pub(super) fn update_restart_spec(
    record: Option<&HubProcessRecord>,
    receipt: Option<&TailscaleServeReceipt>,
    transport_mode: HubTransportMode,
) -> Result<HubRestartSpec> {
    let bind = record
        .map(|record| record.bind.parse())
        .transpose()
        .context("invalid bind address in hub process record")?
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    Ok(HubRestartSpec {
        bind,
        // A recordless legacy route does not preserve the old bind port. Let
        // the kernel choose a free port rather than colliding with another
        // hub's well-known port on the same machine. A port the kernel chose
        // is only a preference: another process can take it once the hub dies.
        port: record.map_or(0, |record| if record.kernel_assigned_port { 0 } else { record.port }),
        preferred_port: record
            .filter(|record| record.kernel_assigned_port)
            .map(|record| record.port),
        transport_mode,
        tailscale_port: receipt
            .map(|receipt| receipt.https_port)
            .or_else(|| record.and_then(|record| record.tailscale_serve_port))
            .unwrap_or(443),
    })
}

fn verify_updated_hub(
    paths: &HubRuntimePaths,
    binary_version: &str,
    spec: &HubRestartSpec,
) -> Result<HubUpdateVerification> {
    let record = paths.read_process_record().context("new hub has no process record")?;
    anyhow::ensure!(record.version == binary_version, "hub still runs version {}", record.version);
    anyhow::ensure!(record.bind == spec.bind.to_string() && (spec.port == 0 || record.port == spec.port),
        "hub restarted with different bind or port");
    let holder = paths.read_lock_owner().context("new hub does not hold its machine lock")?;
    anyhow::ensure!(holder.pid == record.pid && holder.phase == "running",
        "new hub lock is not in running phase");
    anyhow::ensure!(record_is_live(&record), "new hub loopback /v1/health is not ready");
    if !spec.transport_mode.publishes() {
        anyhow::ensure!(
            !tailscale_enabled(&record),
            "hub still requests Tailscale Serve despite opt-out"
        );
        return Ok(HubUpdateVerification {
            public_url: None,
            transport_verified: None,
            transport_warning: None,
            remedy: None,
        });
    }
    // GH #1643: a service restart records the pending placeholder and
    // publishes in the background. Let that attempt settle, so a route that
    // is published is probed below instead of reported inactive.
    let record = settle_pending_publication(paths, record, PUBLICATION_SETTLE);
    if let Some(warning) = record.transport_warning.as_deref() {
        spec.transport_mode.require_publication(false).with_context(|| warning.to_owned())?;
        if warning == PUBLICATION_PENDING {
            return Ok(HubUpdateVerification {
                public_url: None,
                transport_verified: None,
                transport_warning: Some("Tailscale Serve publication re-check pending; retrying in background".to_owned()),
                remedy: Some("Publication retries automatically; check `cas hub status` shortly.".to_owned()),
            });
        }
        return Ok(unavailable_update_transport(warning));
    }
    let manager = TailscaleServeManager::new(paths.root());
    let receipt = manager.owned_receipt()?.context("Tailscale Serve ownership receipt is missing")?;
    anyhow::ensure!(receipt.https_port == spec.tailscale_port,
        "Tailscale Serve published the wrong HTTPS port");
    anyhow::ensure!(record.tailscale_serve_target.as_deref() == Some(receipt.local_target.as_str()),
        "Tailscale Serve receipt does not name the new hub shim");
    let handlers = manager.serve_handlers(spec.tailscale_port)?;
    anyhow::ensure!(handlers == vec![("/".to_owned(), receipt.local_target.clone())],
        "Tailscale Serve status does not route to the new hub shim");
    let public_url = record.public_url.as_deref().context("new hub has no Tailscale public URL")?;
    let health_url = format!("{}/v1/health", public_url.trim_end_matches('/'));
    let public_health: Result<serde_json::Value> = ureq::get(&health_url)
        .timeout(Duration::from_secs(5))
        .call()
        .with_context(|| format!("public Tailscale /v1/health unavailable at {health_url}"))
        .and_then(|response| {
            response
                .into_json()
                .context("public Tailscale /v1/health returned invalid JSON")
        });
    let public_failure = match public_health {
        Ok(health) if health["schema_version"] == 1 && health["ready"] == true => None,
        Ok(_) => Some("public Tailscale /v1/health did not report ready".to_owned()),
        Err(error) => Some(format!("{error:#}")),
    };
    spec.transport_mode.require_publication(public_failure.is_none())?;
    let remedy = public_failure.as_ref().map(|_| {
        "Check MagicDNS and `tailscale status`, then retry the public URL; the hub and Serve route are healthy.".to_owned()
    });
    Ok(HubUpdateVerification {
        public_url: Some(public_url.to_owned()),
        transport_verified: Some(public_failure.is_none()),
        transport_warning: public_failure.map(|failure| format!("{health_url}: {failure}")),
        remedy,
    })
}

/// How long `cas update` waits for that background attempt.
const PUBLICATION_SETTLE: Duration = Duration::from_secs(20);

/// Re-read the same hub's record until the background publication replaces
/// the pending placeholder (published, or a real failure) or `timeout` ends.
pub(super) fn settle_pending_publication(
    paths: &HubRuntimePaths,
    mut record: HubProcessRecord,
    timeout: Duration,
) -> HubProcessRecord {
    let deadline = Instant::now() + timeout;
    while record.transport_warning.as_deref() == Some(PUBLICATION_PENDING) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        match paths.read_process_record() {
            Ok(next) if next.pid == record.pid => record = next,
            _ => break,
        }
    }
    record
}

pub(super) fn unavailable_update_transport(warning: &str) -> HubUpdateVerification {
    HubUpdateVerification {
        public_url: None,
        transport_verified: Some(false),
        transport_warning: Some(format!(
            "Tailscale Serve inactive: {warning}; hub remains loopback-only"
        )),
        remedy: Some("Publication retries automatically; no restart is needed.".to_owned()),
    }
}

pub(super) fn should_start_stopped_hub(service_installed: bool, identity_exists: bool) -> bool {
    service_installed || identity_exists
}

fn finish_update_hub_verification(
    outcome: &mut HubRestartOutcome,
    verification: HubUpdateVerification,
    binary_version: &str,
    cli: &Cli,
) {
    outcome.verified = true;
    outcome.loopback_verified = true;
    outcome.transport_verified = verification.transport_verified;
    outcome.transport_warning = verification.transport_warning;
    outcome.current_version = Some(binary_version.to_owned());
    outcome.public_url = verification.public_url;
    outcome.failure = None;
    outcome.remedy = verification.remedy;
    if !cli.json {
        let transport = if outcome.transport_verified == Some(false) {
            if outcome.public_url.is_some() {
                "loopback (public Tailscale URL needs attention)"
            } else {
                "loopback (Tailscale Serve inactive)"
            }
        } else {
            outcome.public_url.as_deref().unwrap_or("loopback")
        };
        let restart = if outcome.action == "restarted" || outcome.action == "started" {
            format!(
                " → {}{}",
                outcome.action,
                if outcome.recovery_attempted {
                    " after one recovery"
                } else {
                    ""
                }
            )
        } else {
            String::new()
        };
        println!(
            "cas update: hub was {}{restart} → verified at {transport}",
            outcome.prior_state,
        );
        if let Some(warning) = outcome.transport_warning.as_deref() {
            eprintln!("{}", format_update_transport_warning(warning));
            if let Some(remedy) = outcome.remedy.as_deref() {
                eprintln!("cas update: {remedy}");
            }
        }
    }
}

fn format_update_transport_warning(warning: &str) -> String {
    if let Some(cause) = warning.strip_prefix("Tailscale Serve inactive: ") {
        format!("cas update: Tailscale Serve inactive:\n  {cause}")
    } else {
        format!("cas update: {warning}")
    }
}

fn capture_update_hub_evidence(paths: &HubRuntimePaths, reason: &str) {
    use std::io::{Read, Seek, SeekFrom};
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let evidence = paths.root().join(format!("update-recovery-{stamp}.txt"));
    let mut tail = Vec::new();
    if let Ok(mut log) = std::fs::File::open(paths.log_path()) {
        if let Ok(len) = log.metadata().map(|metadata| metadata.len()) {
            let _ = log.seek(SeekFrom::Start(len.saturating_sub(8192)));
            let _ = log.read_to_end(&mut tail);
        }
    }
    let _ = std::fs::write(&evidence, format!(
        "verification failure: {reason}\nprocess record: {:?}\nlock: {:?}\nhub.log tail:\n{}",
        paths.read_process_record().ok(),
        paths.read_lock_owner(),
        String::from_utf8_lossy(&tail),
    ));
    #[cfg(target_os = "macos")]
    if let Some(pid) = paths.read_process_record().ok().map(|record| record.pid) {
        let _ = Command::new("sample")
            .args([pid.to_string(), "2".to_owned(), "-file".to_owned(),
                paths.root().join(format!("update-recovery-{stamp}.sample.txt")).display().to_string()])
            .status();
    }
    #[cfg(target_os = "linux")]
    if let Some(pid) = paths.read_process_record().ok().map(|record| record.pid) {
        if let Ok(stack) = std::fs::read(format!("/proc/{pid}/stack")) {
            let _ = std::fs::write(paths.root().join(format!("update-recovery-{stamp}.stack.txt")), stack);
        }
    }
}

pub(super) fn process_image_replaced(pid: u32) -> bool {
    cas_runtime::process_liveness::process_executable(pid)
        .is_some_and(|image| image.as_os_str().as_encoded_bytes().ends_with(b" (deleted)"))
}

/// After a binary swap, converge every previously present hub to the new
/// binary and verify both loopback and the requested transport.
pub(crate) fn restart_stale_hub(
    binary_version: &str,
    cli: &Cli,
) -> Result<HubRestartOutcome> {
    // cas-621ec: rewrite an installed unit to the current restart policy
    // before any early return below, so a hub that needs no restart, or is
    // not running at all, still gets the new policy on this update.
    let transport_mode = host_transport_mode()?;
    let tailscale_serve = transport_mode.publishes();
    // cas-93356: this update installed a newer release, which supersedes a hotfix pin.
    let pin_advanced = hub_service::advance_managed_hub_pin()
        .context("cannot advance the hub pin; see `scripts/hub-pin.sh inspect` before retrying `cas update`")?;
    // Never restart through a definition we could not validate or refresh:
    // the manager would simply launch its old candidate again.
    let service_changed = hub_service::refresh_installed_service(tailscale_serve)
        .context("cannot refresh hub service; run `cas hub service install` before retrying `cas update`")?
        || pin_advanced;
    let paths = HubRuntimePaths::default_for_user()?;
    if paths.root().join(OPERATOR_STOP_FILE).try_exists()? {
        if !cli.json {
            println!("cas update: hub stopped by operator; leaving stopped (resume with `cas hub start`)");
        }
        return Ok(HubRestartOutcome {
            prior_state: "operator_stopped".to_owned(),
            action: "skipped".to_owned(),
            ..Default::default()
        });
    }
    let record = paths.read_process_record().ok();
    let holder = paths.lock_holders().into_iter().next();
    let receipt = TailscaleServeManager::new(paths.root())
        .owned_receipt()
        .ok()
        .flatten();
    let prior_state =
        update_prior_state(&paths, record.as_ref(), holder.as_ref(), receipt.is_some());
    let mut spec = update_restart_spec(record.as_ref(), receipt.as_ref(), transport_mode)?;
    if record.is_none()
        && receipt.is_none()
        && let Some(port) = hub_service::installed_https_port()?
    {
        spec.tailscale_port = port;
    }
    let mut outcome = HubRestartOutcome {
        prior_state: prior_state.to_owned(),
        action: "skipped".to_owned(),
        previous_version: record.as_ref().map(|record| record.version.clone()),
        ..Default::default()
    };
    if prior_state == "none"
        && !should_start_stopped_hub(
            hub_service::installed_service_exists()?,
            paths.root().join("machine-id").is_file(),
        )
    {
        outcome.remedy = Some("Hub not running; start with `cas hub start`.".to_owned());
        if !cli.json {
            println!("cas update: hub not running; start with `cas hub start`");
        }
        return Ok(outcome);
    }
    if !service_changed
        && prior_state == "running"
        && record.as_ref().is_some_and(|record| {
            record.version == binary_version && !process_image_replaced(record.pid)
        })
        && let Ok(verification) = verify_updated_hub(&paths, binary_version, &spec)
    {
        outcome.action = "verified".to_owned();
        outcome.service_managed = record
            .as_ref()
            .is_some_and(|record| record.launched_by.as_deref() == Some("service"));
        finish_update_hub_verification(&mut outcome, verification, binary_version, cli);
        return Ok(outcome);
    }
    let args = HubServeArgs {
        bind: spec.bind,
        port: spec.port,
        preferred_port: spec.preferred_port,
        ..HubServeArgs::default()
    };
    let attempt = || -> Result<bool> {
        // The service manager owns its own stop/start sequence; a detached hub
        // must be stopped through the same force path as `cas hub restart`.
        if hub_service::restart_supervised(cli, spec.transport_mode.publishes(), spec.tailscale_port)? {
            return Ok(true);
        }
        let stopped = stop_with_output(
            cli,
            false,
            Some(RelaunchIntent {
                args: &args,
                tailscale_serve: spec.transport_mode.publishes(),
                tailscale_port: spec.tailscale_port,
            }),
            true,
        )?;
        if !matches!(stopped, StopOutcome::AlreadySatisfied(_)) {
            start_with_output_from(
                &args,
                cli,
                spec.transport_mode.publishes(),
                spec.tailscale_port,
                false,
                HubLaunchOrigin::Update,
            )?;
        }
        Ok(false)
    };
    outcome.action = if matches!(prior_state, "none" | "exited") {
        "started"
    } else {
        "restarted"
    }
    .to_owned();
    // Starting a previously absent hub is best effort: one bounded attempt
    // leaves an explicit receipt but cannot block installation/refresh.
    let attempts = if prior_state == "none" { 1 } else { 2 };
    for number in 0..attempts {
        if number == 1 {
            outcome.recovery_attempted = true;
        }
        let result = attempt().and_then(|service_managed| {
            outcome.service_managed = service_managed;
            verify_updated_hub(&paths, binary_version, &spec)
        });
        match result {
            Ok(verification) => {
                finish_update_hub_verification(&mut outcome, verification, binary_version, cli);
                return Ok(outcome);
            }
            Err(error) => {
                let message = format!("{error:#}");
                if number == 0 {
                    capture_update_hub_evidence(&paths, &message);
                }
                outcome.failure = Some(message);
            }
        }
    }
    outcome.action = if prior_state == "none" {
        "start_failed"
    } else {
        "failed"
    }
    .to_owned();
    if let Ok(record) = paths.read_process_record()
        && record.version == binary_version
    {
        outcome.current_version = Some(binary_version.to_owned());
        outcome.loopback_verified = record_is_ready(&paths, &record);
        outcome.public_url = record.public_url;
    }
    outcome.transport_verified = spec.transport_mode.publishes().then_some(false);
    let remedy = if spec.transport_mode.publishes() {
        "Inspect ~/.cas/hub/update-recovery-*.txt, then run `cas hub restart --force --tailscale-serve`."
    } else {
        "Inspect ~/.cas/hub/update-recovery-*.txt, then run `cas hub restart --force`."
    };
    outcome.remedy = Some(remedy.to_owned());
    if spec.transport_mode.publishes()
        && (prior_state != "none" || transport_mode == HubTransportMode::Required) {
        outcome.transport_error = outcome.failure.as_ref().map(|failure| {
            format!("cas update: Tailscale Serve verification failed: {failure}; {remedy}")
        });
    }
    if !cli.json {
        let operation = if prior_state == "none" {
            "hub start failed; update continues"
        } else {
            "hub restart verification failed after one recovery"
        };
        eprintln!(
            "cas update: {operation}: {}; {remedy}",
            outcome.failure.as_deref().unwrap_or("unknown failure")
        );
    }
    Ok(outcome)
}
