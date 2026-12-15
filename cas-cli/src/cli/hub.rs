use std::fs::OpenOptions;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bridge::server::session;
use crate::cli::Cli;
use crate::config::{Config, HubTransportMode};
use crate::hub::factory_hooks::{
    FleetOperation, FleetOperationError, HostFuture, HubBridgeHooks, HubOpsHooks,
};
use crate::hub::{
    AuthStore, DEFAULT_HUB_PORT, HubLockHolder, HubProcessRecord, HubRuntimePaths,
    MachineIdentityStore, PairingPrefill, Scope, TailscaleServeManager, TailscaleServeReceipt,
    TransportSecurity, validate_control_bind,
};
use crate::ops::fleet;
use crate::ui::factory::MessageAttribution;

mod lifecycle;
mod runtime_hooks;
mod server;
#[cfg(test)]
mod tests;

pub(crate) use lifecycle::{HubRestartOutcome, restart_stale_hub, stop_for_service};

use lifecycle::{HUB_LAUNCH_TIMEOUT, clear_operator_stop, hub_launch_timeout, restart, start, stop};
use server::serve_foreground_logged;

const HUB_CONNECTION_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Service Auto startup's placeholder until background publication settles.
const PUBLICATION_PENDING: &str = "Tailscale Serve publication pending; retrying in background";
#[derive(Args, Debug, Clone)]
#[command(max_term_width = 80)]
pub struct HubArgs {
    /// Publish through tailnet-only Tailscale Serve HTTPS (on by default)
    #[arg(long, global = true, conflicts_with = "no_tailscale_serve")]
    pub tailscale_serve: bool,
    /// Keep this launch loopback-only (overrides hub.transport_mode for this launch)
    #[arg(long, visible_alias = "loopback", global = true, conflicts_with = "tailscale_serve")]
    pub no_tailscale_serve: bool,
    /// Tailscale Serve HTTPS port (443 is the stable no-port URL)
    #[arg(long, global = true, default_value_t = 443)]
    pub tailscale_serve_port: u16,
    #[command(subcommand)]
    pub command: Option<HubCommands>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum HubCommands {
    /// Start the machine hub as a detached, single-instance service
    Start(HubServeArgs),
    /// Run the hub in the foreground (service-manager entrypoint)
    #[command(hide = true)]
    Serve(HubServeArgs),
    /// Report the durable hub process and endpoint state
    Status,
    /// Gracefully stop the machine hub
    Stop(HubStopArgs),
    /// Stop and start the hub while preserving machine identity
    ///
    /// Detached restart: one `{stop,start}` JSON; start errors include `stop`.
    ///
    /// Stop keys: `stopped`, `pid`, `tailscale_serve_removed`, `tailscale_warning`.
    ///
    /// Stop also has `already_satisfied`; supervised restart reports hub status.
    ///
    /// Start also has `already_satisfied` when a peer launches the requested hub.
    Restart(HubServeArgs),
    /// Install, inspect, or remove boot-persistent hub supervision
    Service(HubServiceArgs),
    /// Mint a ten-minute one-time browser pairing invitation
    Pair(HubPairArgs),
    /// Serve a candidate Commander build (hub-web/dist) on a loopback preview origin that reads live data and cannot change anything
    Preview(super::hub_preview::HubPreviewArgs),
    /// Approve a Commander page's short-code pairing request through Petra Stella Cloud
    Authorize(HubAuthorizeArgs),
    /// List or revoke paired Commander devices
    Auth(HubAuthArgs),
    /// Enroll this hub in your account's cloud operator inbox and approve devices
    Operator(super::hub_operator::HubOperatorArgs),
    /// Internal reaper for a factory daemon in a separate service unit.
    #[command(hide = true)]
    ReapDaemon(HubReapDaemonArgs),
}

#[derive(Args, Debug, Clone)]
pub struct HubReapDaemonArgs {
    #[arg(long)]
    pub session: String,
    #[arg(long)]
    pub cwd: std::path::PathBuf,
    #[arg(long)]
    pub workers: u8,
    #[arg(long)]
    pub supervisor_cli: String,
}

#[derive(Args, Debug, Clone)]
pub struct HubServiceArgs {
    #[command(subcommand)]
    pub command: HubServiceCommands,
}

#[derive(Args, Debug, Clone, Default)]
pub struct HubServiceInstallArgs {
    /// Preview the service definition and manager actions without changing the host
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub enum HubServiceCommands {
    /// Install and start a user-level hub service with Tailscale Serve by default
    Install(HubServiceInstallArgs),
    /// Report service-manager supervision alongside hub health
    Status,
    /// Stop and remove service-manager supervision without touching hub identity or auth
    Uninstall,
}

#[derive(Args, Debug, Clone)]
pub struct HubPairArgs {
    /// Exact controller origin to authorize (scheme, host, and port)
    #[arg(long)]
    pub origin: String,
    /// Maximum scopes the pairing exchange may request
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "machine:read,session:read,pane:read"
    )]
    pub scopes: Vec<String>,
    /// Hub address the link prefills in the pairing form (defaults to the
    /// running hub's Tailscale Serve URL, then `hub.public_url`)
    #[arg(long)]
    pub hub_url: Option<String>,
    /// cas-e719: run only the operator-only gate, print `launch check: ...`
    /// and exit before minting anything (the release operator launch smoke).
    #[arg(long, hide = true)]
    pub check_launch: bool,
}

#[derive(Args, Debug, Clone)]
pub struct HubAuthorizeArgs {
    /// Eight-character code displayed by Commander (for example K7MW-4H2Q)
    pub code: String,
    /// Reduce the page-requested scopes; may never add a scope
    #[arg(long, value_delimiter = ',')]
    pub scopes: Option<Vec<String>>,
    /// Public hub URL when the hub record has no Tailscale Serve URL
    #[arg(long)]
    pub hub_url: Option<String>,
    /// Skip only this host's public Hub readiness check.
    ///
    /// This does not bypass URL validation, consent, authentication, origin
    /// checks, or one-time token handling.
    #[arg(long)]
    pub skip_hub_readiness: bool,
    /// Approve without an interactive confirmation prompt
    #[arg(long)]
    pub yes: bool,
    /// cas-e719: run only the operator-only gate, print `launch check: ...`
    /// and exit before contacting the relay (the release operator launch smoke).
    #[arg(long, hide = true)]
    pub check_launch: bool,
}

#[derive(Args, Debug, Clone)]
pub struct HubAuthArgs {
    #[command(subcommand)]
    pub command: HubAuthCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum HubAuthCommands {
    /// List paired devices without credentials or key material
    List,
    /// Revoke a device immediately and disconnect its live sockets
    Revoke { device_id: String },
}

#[derive(Args, Debug, Clone)]
pub struct HubServeArgs {
    /// Stable listener address (plaintext is restricted to loopback)
    #[arg(long, default_value = "127.0.0.1")]
    pub bind: IpAddr,
    /// Stable listener port
    #[arg(long, default_value_t = DEFAULT_HUB_PORT)]
    pub port: u16,
    /// Internal provenance for the durable process record.
    #[arg(long, hide = true, default_value = "cli")]
    pub launched_by: String,
    /// Internal timestamp captured by the detached launcher.
    #[arg(long, hide = true)]
    pub launched_at: Option<String>,
    /// Launch-owned channel for a detached child's startup failure.
    #[arg(long, hide = true)]
    pub startup_error_file: Option<std::path::PathBuf>,
    /// Cassy-created cgroup scope passed through the detached launch barrier.
    #[arg(long, hide = true)]
    pub cgroup: Option<std::path::PathBuf>,
    /// Ownership evidence captured before the launcher removes an old record.
    #[arg(long, hide = true)]
    pub prior_tailscale_serve_port: Option<u16>,
    #[arg(long, hide = true)]
    pub prior_tailscale_serve_target: Option<String>,
    /// Reclaim a wedged hub lock without waiting for the lifecycle timeout.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct HubStopArgs {
    /// Reclaim a wedged hub lock without waiting for the lifecycle timeout.
    #[arg(long)]
    pub force: bool,
}

impl Default for HubServeArgs {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: DEFAULT_HUB_PORT,
            launched_by: "cli".to_owned(),
            launched_at: None,
            startup_error_file: None,
            cgroup: None,
            prior_tailscale_serve_port: None,
            prior_tailscale_serve_target: None,
            force: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct HubTransportReport {
    status: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual_target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remedy: Option<String>,
}

impl HubTransportReport {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            status: "ok".to_owned(),
            message: message.into(),
            expected_target: None,
            actual_target: None,
            remedy: None,
        }
    }

    fn fail(
        message: impl Into<String>,
        expected_target: Option<String>,
        actual_target: Option<String>,
    ) -> Self {
        Self::fail_with_remedy(
            message,
            expected_target,
            actual_target,
            "Run `cas hub restart --tailscale-serve` to republish the route.".to_owned(),
        )
    }

    fn fail_with_remedy(
        message: impl Into<String>,
        expected_target: Option<String>,
        actual_target: Option<String>,
        remedy: String,
    ) -> Self {
        Self {
            status: "fail".to_owned(),
            message: message.into(),
            expected_target,
            actual_target,
            remedy: Some(remedy),
        }
    }

    fn wedged_lock(holder: &HubLockHolder, tailscale: bool) -> Self {
        let command = if tailscale {
            "cas hub restart --force --tailscale-serve"
        } else {
            "cas hub restart --force"
        };
        let state = lock_holder_display_state_with_timeout(holder, hub_launch_timeout(tailscale));
        let remedy = match state {
            HubDisplayState::Starting { wedged: false, .. } | HubDisplayState::Stopping { .. } => {
                "Run `cas hub status` again after this phase completes.".to_owned()
            }
            _ => format!("Run `{command}` to recover the hub."),
        };
        Self::fail_with_remedy(
            format!("hub machine lock: {}", hub_state_label(state, holder.pid)),
            None,
            None,
            remedy,
        )
    }

    fn unavailable(error: impl Into<String>) -> Self {
        Self::fail(
            format!("cannot inspect the CAS-created Tailscale Serve route: {}", error.into()),
            None,
            None,
        )
    }

    fn supervised_unavailable(warning: impl Into<String>) -> Self {
        Self::fail_with_remedy(
            format!(
                "hub is supervised but not publishable: Tailscale Serve is unavailable: {}",
                warning.into()
            ),
            None,
            None,
            "Run `cas hub restart --tailscale-serve`.".to_owned(),
        )
    }

    pub(crate) fn is_failure(&self) -> bool {
        self.status == "fail"
    }

    pub(crate) fn is_supervised_unavailable(&self) -> bool {
        self.message
            .starts_with("hub is supervised but not publishable")
    }

    pub(crate) fn is_signed_in_loopback_warning(&self) -> bool {
        self.message
            .starts_with("hub is loopback-only while Tailscale is signed in")
            || self
                .message
                .starts_with("hub is loopback-only; Tailscale is signed in")
    }

    pub(crate) fn message_with_remedy(&self) -> String {
        match &self.remedy {
            Some(remedy) if self.message.contains('\n') => format!("{}\n{remedy}", self.message),
            Some(remedy) => format!("{}; {remedy}", self.message),
            None => self.message.clone(),
        }
    }
}

fn default_hub_command() -> HubCommands {
    HubCommands::Status
}

/// The machine hub reads host configuration, independent of the invoking project.
/// An old process record/receipt preserves ports, never the publication policy.
fn host_transport_mode() -> Result<HubTransportMode> {
    let root = crate::store::known_repos::host_cas_dir();
    Ok(Config::load(&root)?.hub.unwrap_or_default().transport_mode())
}

fn host_tailscale_default() -> Result<bool> {
    Ok(host_transport_mode()?.publishes())
}

// Required explicitly refuses publication failure. Auto always preserves local
// access and retries publication without asking the service manager to restart.
fn publication_failure_is_fatal(mode: HubTransportMode) -> bool {
    mode == HubTransportMode::Required
}

fn tailscale_policy(explicit_on: bool, explicit_off: bool, configured: bool) -> bool {
    !explicit_off && (explicit_on || configured)
}

fn tailscale_enabled(record: &HubProcessRecord) -> bool {
    record.tailscale_cli.is_some()
        || record.tailscale_serve_port.is_some()
        || record.public_url.is_some()
}

fn publication_required() -> bool {
    host_transport_mode().map_or(true, |mode| mode == HubTransportMode::Required)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HubDisplayState {
    Exited,
    Starting { age_secs: u64, wedged: bool },
    Stopping { age_secs: u64 },
    Unresponsive { age_secs: u64 },
    Running,
}

fn record_age_secs(record: &HubProcessRecord) -> u64 {
    chrono::DateTime::parse_from_rfc3339(&record.started_at)
        .ok()
        .map(|started| {
            (chrono::Utc::now() - started.with_timezone(&chrono::Utc))
                .num_seconds()
                .max(0) as u64
        })
        .unwrap_or(0)
}

pub(super) fn hub_display_state(
    paths: &HubRuntimePaths,
    record: &HubProcessRecord,
) -> HubDisplayState {
    if !process_is_running(record.pid) {
        return HubDisplayState::Exited;
    }
    let ready = record_is_ready(paths, record);
    if ready {
        return HubDisplayState::Running;
    }
    let holder = paths
        .lock_holders()
        .into_iter()
        .find(|holder| holder.pid == record.pid);
    let age_secs = holder
        .as_ref()
        .and_then(|holder| holder.age)
        .map(|age| age.as_secs())
        .unwrap_or_else(|| record_age_secs(record));
    if holder.as_ref().and_then(|holder| holder.phase.as_deref()) == Some("starting") {
        return HubDisplayState::Starting {
            age_secs,
            wedged: age_secs >= hub_launch_timeout(record.tailscale_cli.is_some()).as_secs(),
        };
    }
    if holder.as_ref().and_then(|holder| holder.phase.as_deref()) == Some("stopping") {
        return HubDisplayState::Stopping { age_secs };
    }
    HubDisplayState::Unresponsive { age_secs }
}

pub(super) fn hub_state_remedy(state: HubDisplayState, pid: u32) -> String {
    match state {
        HubDisplayState::Exited => "Run `cas hub start`.".to_owned(),
        HubDisplayState::Starting { wedged: false, .. } => {
            "Wait for startup, then run `cas hub status` again.".to_owned()
        }
        HubDisplayState::Starting { wedged: true, .. } => {
            "Run `cas hub restart --force` to recover wedged startup.".to_owned()
        }
        HubDisplayState::Stopping { .. } => "Wait for shutdown, then run `cas hub status` again.".to_owned(),
        HubDisplayState::Unresponsive { .. } if cfg!(target_os = "macos") => {
            format!("Run `sample {pid}` for evidence; then `cas hub restart --force`.")
        }
        HubDisplayState::Unresponsive { .. } => {
            "Run `cas hub restart --force` to recover the hub.".to_owned()
        }
        HubDisplayState::Running => String::new(),
    }
}

/// The hub-line remedy for a hub with a runtime record. An exited hub that
/// recorded Serve gives the same single command as the Serve line, so the
/// post-reboot screen offers one remedy rather than two (cas-ea2b).
pub(super) fn hub_record_remedy(record: &HubProcessRecord, state: HubDisplayState) -> String {
    if state == HubDisplayState::Exited && tailscale_enabled(record) {
        "Run `cas hub restart --tailscale-serve`.".to_owned()
    } else {
        hub_state_remedy(state, record.pid)
    }
}

fn hub_record_state_json(record: &HubProcessRecord, state: HubDisplayState) -> serde_json::Value {
    let mut json = hub_state_json(state, record.pid);
    json["remedy"] = hub_record_remedy(record, state).into();
    json
}

pub(super) fn hub_state_label(state: HubDisplayState, pid: u32) -> String {
    match state {
        HubDisplayState::Exited => format!("last pid {pid} exited"),
        HubDisplayState::Starting { age_secs, wedged: false } => {
            format!("pid {pid} is starting for {age_secs}s")
        }
        HubDisplayState::Starting { age_secs, wedged: true } => {
            format!("pid {pid} is wedged in startup after {age_secs}s")
        }
        HubDisplayState::Stopping { age_secs } => {
            format!("pid {pid} is stopping; lock held for {age_secs}s")
        }
        HubDisplayState::Unresponsive { age_secs } => {
            format!("pid {pid} is running for {age_secs}s but not answering")
        }
        HubDisplayState::Running => format!("pid {pid} is running and ready"),
    }
}

pub(super) fn lock_holder_display_state(holder: &HubLockHolder) -> HubDisplayState {
    lock_holder_display_state_with_timeout(holder, HUB_LAUNCH_TIMEOUT)
}

fn lock_holder_display_state_with_timeout(
    holder: &HubLockHolder,
    launch_timeout: Duration,
) -> HubDisplayState {
    let age_secs = holder.age.map(|age| age.as_secs()).unwrap_or(0);
    if holder.phase.as_deref() == Some("starting") {
        HubDisplayState::Starting {
            age_secs,
            wedged: age_secs >= launch_timeout.as_secs(),
        }
    } else if holder.phase.as_deref() == Some("stopping") {
        HubDisplayState::Stopping { age_secs }
    } else {
        HubDisplayState::Unresponsive { age_secs }
    }
}

fn lock_holder_state_json(holder: &HubLockHolder) -> serde_json::Value {
    hub_state_json(lock_holder_display_state(holder), holder.pid)
}

fn lock_holder_termination_label(paths: &HubRuntimePaths, holder: &HubLockHolder) -> String {
    let state = paths
        .read_process_record()
        .ok()
        .filter(|record| record.pid == holder.pid)
        .map(|record| hub_display_state(paths, &record))
        .unwrap_or_else(|| lock_holder_display_state(holder));
    hub_state_label(state, holder.pid)
}

fn lock_holder_termination_message(paths: &HubRuntimePaths, holder: &HubLockHolder) -> String {
    format!(
        "cas hub {}; terminating lock holder",
        lock_holder_termination_label(paths, holder)
    )
}

fn hub_state_json(state: HubDisplayState, pid: u32) -> serde_json::Value {
    let (kind, age_secs) = match state {
        HubDisplayState::Exited => ("exited", None),
        HubDisplayState::Starting { age_secs, wedged: false } => ("starting", Some(age_secs)),
        HubDisplayState::Starting { age_secs, wedged: true } => ("startup_wedged", Some(age_secs)),
        HubDisplayState::Stopping { age_secs } => ("stopping", Some(age_secs)),
        HubDisplayState::Unresponsive { age_secs } => ("unresponsive", Some(age_secs)),
        HubDisplayState::Running => ("running", None),
    };
    serde_json::json!({
        "kind": kind,
        "pid": pid,
        "age_secs": age_secs,
        "message": hub_state_label(state, pid),
        "remedy": hub_state_remedy(state, pid),
    })
}

fn render_status(
    record: &HubProcessRecord,
    state: HubDisplayState,
    binary_version: &str,
) -> String {
    let mut rendered = if state == HubDisplayState::Running {
        let endpoint = record
            .public_url
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("http://{}:{}", record.bind, record.port));
        let local = local_pairing_origin(record);
        // cas-b790: name the origin a local browser pairs with, never the shim.
        let shim = record
            .tailscale_serve_target
            .as_deref()
            .map(|target| format!("\n  ({target} is the Tailscale Serve shim, not a pairing origin)"))
            .unwrap_or_default();
        format!(
            "Cassy hub is running and ready at {endpoint}\n  pid {}, version {}, binary: {binary_version}\n  Pair from this machine: cas hub pair --origin {local} --hub-url {local}{shim}",
            record.pid, record.version
        )
    } else {
        format!(
            "Cassy hub: {}\n  remedy: {}\n  started by {} at {}\n  version {}, binary: {binary_version}",
            hub_state_label(state, record.pid),
            hub_record_remedy(record, state),
            record.launched_by.as_deref().unwrap_or("unknown"),
            record
                .launched_at
                .as_deref()
                .unwrap_or(&record.started_at),
            record.version,
        )
    };
    if let Some(warning) = version_warning(state, &record.version, binary_version) {
        rendered.push_str(&format!("\nWarning: {warning}"));
    }
    rendered
}

fn version_warning(
    state: HubDisplayState,
    running_version: &str,
    binary_version: &str,
) -> Option<String> {
    (state == HubDisplayState::Running && running_version != binary_version).then(|| {
        format!(
            "hub version drift (running {running_version}, binary {binary_version})\n  Fix: cas hub service install"
        )
    })
}

pub fn execute(args: &HubArgs, cli: &Cli) -> Result<()> {
    let result = execute_command(args, cli);
    let required_policy = matches!(
        args.command,
        Some(HubCommands::Start(_) | HubCommands::Restart(_))
    )
        && host_transport_mode().is_ok_and(|mode| mode == HubTransportMode::Required);
    // Warn on every interactive path, including an already-running hub and JSON
    // output. Keep diagnostics on stderr so stdout remains one JSON document.
    if !required_policy
        && matches!(args.command, Some(HubCommands::Start(_) | HubCommands::Restart(_)))
        && let Ok(paths) = HubRuntimePaths::default_for_user()
        && let Ok(record) = paths.read_process_record()
        && let Some(warning) = &record.transport_warning
        && record_is_ready(&paths, &record)
    {
        eprintln!("{}", format_hub_transport_warning(warning));
    }
    result
}

fn format_hub_transport_warning(warning: &str) -> String {
    format!(
        "Tailscale Serve inactive; hub is loopback-only.\n\
         Cause: {warning}\n\
         Publication retries automatically in the background."
    )
}

fn required_transport_refusal(
    args: &HubArgs,
    paths: &HubRuntimePaths,
    issue: Option<&str>,
) -> String {
    let (operation, loopback, retry) = match &args.command {
        Some(HubCommands::Restart(_)) => {
            let state = paths
                .read_process_record()
                .ok()
                .filter(|record| record_is_ready(paths, record))
                .map(|record| {
                    format!(
                        "Restart refused; existing hub (pid {}) remains running.",
                        record.pid
                    )
                })
                .unwrap_or_else(|| "Restart refused before stopping any hub.".to_owned());
            (state, "cas hub restart --loopback", "cas hub restart")
        }
        _ => (
            "Start refused; no hub was started.".to_owned(),
            "cas hub start --loopback",
            "cas hub start",
        ),
    };
    let mut message = format!("Hub transport required: Tailscale is unavailable.\n{operation}");
    if let Some(issue) = issue {
        message.push('\n');
        message.push_str(issue);
    }
    message.push_str(&format!(
        "\nRetry: TAILSCALE_SOCKET=<signed-in-socket> {retry}.\nOr run `{loopback}`."
    ));
    message
}

// gate-audit[force]: selector Dispatches explicit non-factory Hub lifecycle recovery; each operation still validates process/lock authority.
fn execute_command(args: &HubArgs, cli: &Cli) -> Result<()> {
    let requested = match &args.command {
        Some(HubCommands::Start(_) | HubCommands::Restart(_) | HubCommands::Serve(_))
        | Some(HubCommands::Service(HubServiceArgs {
            command: HubServiceCommands::Install(_),
            ..
        })) => tailscale_policy(
            args.tailscale_serve,
            args.no_tailscale_serve,
            if args.tailscale_serve || args.no_tailscale_serve {
                true
            } else {
                host_tailscale_default()?
            },
        ),
        _ => args.tailscale_serve,
    };
    if requested && host_transport_mode()? == HubTransportMode::Required
        && matches!(args.command, Some(HubCommands::Start(_) | HubCommands::Restart(_))) {
        let paths = HubRuntimePaths::default_for_user()?;
        let manager = TailscaleServeManager::new(paths.root());
        if !manager.cli_available() {
            anyhow::bail!(required_transport_refusal(args, &paths, None));
        }
        let issue = manager.login_issue().unwrap_or_else(|error| Some(error.to_string()));
        if let Some(issue) = issue {
            anyhow::bail!(required_transport_refusal(args, &paths, Some(&issue)));
        }
    }
    match args.command.clone().unwrap_or_else(default_hub_command) {
        HubCommands::Start(serve) => start(&serve, cli, requested, args.tailscale_serve_port),
        HubCommands::ReapDaemon(reap) => reap_factory_daemon(&reap),
        HubCommands::Serve(serve) => serve_foreground(&serve, requested, args.tailscale_serve_port),
        HubCommands::Status => status(cli),
        HubCommands::Stop(stop_args) => stop(cli, stop_args.force),
        HubCommands::Restart(serve) => restart(&serve, cli, requested, args.tailscale_serve_port),
        HubCommands::Service(service) => {
            if matches!(&service.command, HubServiceCommands::Install(install) if !install.dry_run) {
                clear_operator_stop(&HubRuntimePaths::default_for_user()?)?;
            }
            super::hub_service::manage_service(
                &service.command,
                cli,
                requested,
                args.tailscale_serve_port,
            )
        }
        HubCommands::Pair(pair) => pair_device(&pair, cli),
        HubCommands::Preview(preview) => super::hub_preview::preview(&preview, cli),
        HubCommands::Authorize(authorize) => super::hub_reverse_pairing::authorize(&authorize, cli),
        HubCommands::Auth(auth) => manage_auth(&auth, cli),
        HubCommands::Operator(operator) => super::hub_operator::execute(&operator, cli),
    }
}

#[cfg(unix)]
fn reap_factory_daemon(args: &HubReapDaemonArgs) -> Result<()> {
    use crate::bounded_process::Command;
    use std::process::Stdio;
    let executable = std::env::current_exe()?;
    let store = crate::hub::DaemonExitEvidenceStore::default_for_user()
        .ok_or_else(|| anyhow::anyhow!("home directory unavailable for daemon exit receipts"))?;
    let supervisor_cli = args
        .supervisor_cli
        .parse::<cas_mux::SupervisorCli>()
        .map_err(|error| anyhow::anyhow!(error))?;
    anyhow::ensure!(
        matches!(
            supervisor_cli,
            cas_mux::SupervisorCli::Claude
                | cas_mux::SupervisorCli::Codex
                | cas_mux::SupervisorCli::Grok
                | cas_mux::SupervisorCli::Agy
        ),
        "unsupported supervisor CLI"
    );
    let child = Command::new(executable)
        .args(["factory", "daemon", "--session", &args.session, "--cwd"])
        .arg(&args.cwd)
        .args([
            "--workers",
            &args.workers.to_string(),
            "--supervisor-cli",
            supervisor_cli.backend().name(),
            "--worker-cli",
            supervisor_cli.backend().name(),
            "--foreground",
        ])
        .stdin(Stdio::null())
        .spawn()?;
    let receipt = crate::hub::reap_spawned_daemon(&args.session, child, store)?;
    let code = match receipt.exit {
        crate::hub::ProcessExit::Code(code) => code,
        crate::hub::ProcessExit::Signal(signal) => 128 + signal,
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(not(unix))]
fn reap_factory_daemon(_args: &HubReapDaemonArgs) -> Result<()> {
    anyhow::bail!("factory daemon reaper requires Unix")
}

fn hub_log_line(message: &str) -> String {
    format!(
        "{} {message}",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    )
}

fn serve_foreground(args: &HubServeArgs, tailscale_serve: bool, tailscale_port: u16) -> Result<()> {
    // A Commander client that disconnects mid-response must not kill the hub
    // (cas-621ec): hyper writes with writev, which raises SIGPIPE.
    crate::server_signals::ignore_sigpipe_for_server();
    let addr = SocketAddr::new(args.bind, args.port);
    validate_control_bind(addr, TransportSecurity::Plaintext)?;
    let paths = HubRuntimePaths::default_for_user()?;
    // Create the log before any optional external probe. A failed or
    // non-responsive Tailscale CLI must leave an operator-visible startup
    // breadcrumb even when the service manager captures stdout separately.
    crate::hub::ensure_private_dir(paths.root())?;
    let mut startup_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log_path())?;
    // One "starting" line per process start. The matching "exited" line below
    // tells a clean stop or an error apart from a kill: a start line with no
    // exit line before the next start means the process died by signal.
    writeln!(
        startup_log,
        "{}",
        hub_log_line(&format!(
            "cas hub serve starting (tailscale_serve={tailscale_serve}, bind={addr}, pid={}, launched_by={})",
            std::process::id(),
            args.launched_by,
        ))
    )?;
    // cas-cb94: launchd hands the hub a soft limit of 256 descriptors; a
    // request burst exhausted it on prowl and every auth-store read failed.
    let nofile_limit = match crate::hub::open_files::raise_nofile_limit(
        crate::hub::open_files::HUB_NOFILE_TARGET,
    ) {
        Ok(limit) => {
            writeln!(
                startup_log,
                "{}",
                hub_log_line(&format!(
                    "cas hub serve open-file limit {} (was {}, hard {})",
                    limit.soft, limit.before, limit.hard
                ))
            )?;
            Some(limit.soft)
        }
        Err(error) => {
            writeln!(
                startup_log,
                "{}",
                hub_log_line(&format!("cas hub serve open-file limit unchanged: {error}"))
            )?;
            None
        }
    };
    startup_log.flush()?;
    let result = serve_foreground_logged(
        args,
        tailscale_serve,
        tailscale_port,
        addr,
        paths,
        startup_log.try_clone()?,
        nofile_limit,
    );
    let exit_line = match &result {
        Ok(()) => format!("cas hub serve exited cleanly (pid={})", std::process::id()),
        Err(error) => format!(
            "cas hub serve exited with error (pid={}): {error:#}",
            std::process::id()
        ),
    };
    let _ = writeln!(startup_log, "{}", hub_log_line(&exit_line));
    let _ = startup_log.flush();
    result
}

pub(super) fn auth_store() -> Result<AuthStore> {
    let paths = HubRuntimePaths::default_for_user()?;
    let machine = MachineIdentityStore::new(paths.root()).load_or_create()?;
    AuthStore::open(paths.root(), machine.id)
}

/// The account's home from the passwd database, never `$HOME` (which any
/// process can point at a scratch directory).
pub(super) fn account_home() -> Option<std::path::PathBuf> {
    nix::unistd::User::from_uid(nix::unistd::getuid())
        .ok()
        .flatten()
        .map(|user| user.dir)
}

/// cas-3c26: whether `hub_root` is the account's own machine hub, the one
/// that controls the operator's real factory panes. A hub under another
/// `HOME` (a test fixture's) controls nothing real. Unknown fails closed.
pub(crate) fn pairing_targets_operator_hub(
    hub_root: &std::path::Path,
    account_home: Option<&std::path::Path>,
) -> bool {
    let Some(home) = account_home else {
        return true;
    };
    let operator_root = HubRuntimePaths::for_home(home).root().to_path_buf();
    let canonical =
        |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical(hub_root) == canonical(&operator_root)
}

/// cas-3c26: admit a `cas hub pair`. Minting an invitation hands a device
/// the scopes it names (`pane:input`, `message:send` drive this machine's
/// agents), so only the operator does it: an agent context is refused, then
/// the operator confirms the origin and scopes. `confirm` receives the
/// summary and answers the prompt.
pub(crate) fn pairing_admission(
    context: &crate::config::operator_policy::InvocationContext,
    origin: &str,
    scopes: &[Scope],
    confirm: &mut dyn FnMut(&str) -> bool,
) -> std::result::Result<(), String> {
    if let Some(refusal) = crate::config::operator_policy::operator_action_refusal(
        "Pairing a Commander device",
        "run `cas hub pair` yourself from your own terminal",
        context,
    ) {
        return Err(refusal);
    }
    let names = |control: bool| {
        let names: Vec<&str> = scopes
            .iter()
            .filter(|scope| super::hub_reverse_pairing::is_control_scope(**scope) == control)
            .map(|scope| scope.as_str())
            .collect();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    };
    let summary = format!(
        "Pair a Commander device from {origin}\nRead scopes: {}\nControl scopes: {} \
         (control lets the device type into panes, message and interrupt this machine's agents)",
        names(false),
        names(true)
    );
    if !confirm(&summary) {
        return Err("Pairing not confirmed by the operator; no invitation was minted.".to_string());
    }
    Ok(())
}

/// cas-b790: the Tailscale Serve shim is a loopback listener for Tailscale's
/// TLS proxy, not a Commander origin. A pairing made through it succeeds, but
/// every API call then fails with 401, so refuse it and name the hub origin.
fn pairing_origin_refusal(
    record: Option<&HubProcessRecord>,
    origin: &str,
    hub_url: Option<&str>,
) -> Option<String> {
    let record = record?;
    let target = record.tailscale_serve_target.as_deref()?;
    let shim_port = url::Url::parse(target).ok()?.port_or_known_default()?;
    let through_shim = |candidate: &str| {
        url::Url::parse(candidate).ok().is_some_and(|url| {
            url.port_or_known_default() == Some(shim_port)
                && url.host().is_some_and(|host| match host {
                    url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
                    url::Host::Ipv4(ip) => ip.is_loopback(),
                    url::Host::Ipv6(ip) => ip.is_loopback(),
                })
        })
    };
    if !through_shim(origin) && !hub_url.is_some_and(through_shim) {
        return None;
    }
    let local = local_pairing_origin(record);
    let remote = record
        .public_url
        .as_deref()
        .map(|url| format!(" From another device, pair with the Tailscale URL {}.", url.trim_end_matches('/')))
        .unwrap_or_default();
    Some(format!(
        "Refused: {target} is this hub's Tailscale Serve shim, a loopback listener for Tailscale's TLS proxy, not a Commander origin. A device paired through it gets 401 on every API call, and no invitation was minted. Pair from this machine with: cas hub pair --origin {local} --hub-url {local}.{remote}"
    ))
}

/// The loopback origin the hub itself serves Commander from.
fn local_pairing_origin(record: &HubProcessRecord) -> String {
    let host = match record.bind.as_str() {
        "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
        bind => bind,
    };
    format!("http://{host}:{}", record.port)
}

fn pair_device(args: &HubPairArgs, cli: &Cli) -> Result<()> {
    let scopes: Vec<Scope> = args
        .scopes
        .iter()
        .map(|scope| Scope::parse(scope))
        .collect::<Result<_>>()?;
    // cas-e719: the launch smoke runs under a throwaway HOME, whose hub the
    // gate below would not consider the operator's, so it checks the gate
    // itself rather than through `pairing_targets_operator_hub`.
    if args.check_launch {
        if let Some(refusal) = crate::config::operator_policy::operator_action_refusal(
            "Pairing a Commander device",
            "run `cas hub pair` yourself from your own terminal",
            &crate::config::operator_policy::InvocationContext::from_process(),
        ) {
            anyhow::bail!(refusal);
        }
        println!("launch check: the operator may pair a Commander device");
        return Ok(());
    }
    // cas-b790: refuse the Tailscale Serve shim before any prompt or mint.
    let live = HubRuntimePaths::default_for_user()
        .ok()
        .and_then(|paths| paths.read_process_record().ok());
    if let Some(refusal) = pairing_origin_refusal(live.as_ref(), &args.origin, args.hub_url.as_deref()) {
        anyhow::bail!(refusal);
    }
    // cas-3c26: only the operator mints an invitation for their own machine
    // hub, and only after confirming the origin and scopes at their own
    // terminal. A hub under another HOME (a journey fixture) controls nothing
    // real and is not gated.
    let operator_hub = pairing_targets_operator_hub(
        HubRuntimePaths::default_for_user()?.root(),
        account_home().as_deref(),
    );
    if operator_hub {
        pairing_admission(
            &crate::config::operator_policy::InvocationContext::from_process(),
            &args.origin,
            &scopes,
            &mut |summary| {
                eprintln!("{summary}");
                inquire::Confirm::new("Mint this one-time pairing invitation?")
                    .with_default(false)
                    .prompt()
                    .unwrap_or(false)
            },
        )
        .map_err(anyhow::Error::msg)?;
    }
    let scopes = scopes.into_iter().collect();
    let paths = HubRuntimePaths::default_for_user()?;
    let configured_hub_url = crate::store::find_cas_root()
        .ok()
        .and_then(|cas_root| Config::load(&cas_root).ok())
        .and_then(|config| config.hub.and_then(|hub| hub.public_url));
    let prefill = PairingPrefill {
        hub_url: super::hub_reverse_pairing::pairing_prefill_hub_url(
            &paths,
            args.hub_url.as_deref(),
            configured_hub_url.as_deref(),
        )?,
        machine_label: Some(super::hub_reverse_pairing::machine_display_label()),
    };
    let invitation = auth_store()?
        .mint_pairing(&args.origin, scopes, chrono::Utc::now())?
        .with_prefill(prefill);
    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "url": invitation.url,
                "expires_at": invitation.expires_at,
                "scopes": invitation.scopes,
            })
        );
    } else {
        println!(
            "Pair Commander before {}",
            invitation.expires_at.to_rfc3339()
        );
        println!(
            "Scopes: {}",
            invitation
                .scopes
                .iter()
                .map(|scope| scope.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !invitation.scopes.contains(&Scope::PaneInput) {
            println!(
                "Read-only. To type into panes, send messages, and interrupt, re-run with:\n  cas hub pair --origin {} --scopes machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt",
                args.origin
            );
        }
        println!("{}", invitation.url);
        let code = qrcode::QrCode::new(invitation.url.as_bytes())?;
        println!(
            "{}",
            code.render::<qrcode::render::unicode::Dense1x2>()
                .quiet_zone(true)
                .build()
        );
    }
    Ok(())
}

fn manage_auth(args: &HubAuthArgs, cli: &Cli) -> Result<()> {
    let auth = auth_store()?;
    match &args.command {
        HubAuthCommands::List => {
            let devices = auth.list_devices()?;
            if cli.json {
                println!("{}", serde_json::to_string(&devices)?);
            } else if devices.is_empty() {
                println!("No paired Commander devices");
            } else {
                for device in devices {
                    println!(
                        "{}  {} / {}  {}  {}",
                        device.device_id,
                        device.operator_label,
                        device.device_label,
                        device.controller_origin,
                        if device.revoked_at.is_some() {
                            "revoked"
                        } else {
                            "active"
                        }
                    );
                }
            }
        }
        HubAuthCommands::Revoke { device_id } => {
            auth.revoke_device(device_id, chrono::Utc::now())?;
            if cli.json {
                println!("{}", serde_json::json!({"revoked":device_id}));
            } else {
                println!("Revoked Commander device {device_id}");
            }
        }
    }
    Ok(())
}

fn status(cli: &Cli) -> Result<()> {
    let probe_window_started_at = chrono::Utc::now();
    let paths = HubRuntimePaths::default_for_user()?;
    let record = match paths.read_process_record() {
        Ok(record) => record,
        Err(error) => {
            let holder = paths.lock_holders().into_iter().next();
            let service_warning =
                super::hub_service::inactive_detached_warning(&paths, None)?;
            // An installed service owns (re)starts; `cas hub start` would only
            // add an unsupervised detached hub next to it.
            let missing_remedy = if service_warning.is_some() {
                "Run `cas hub restart`."
            } else {
                "Run `cas hub start`."
            };
            let transport = hub_transport_report(&paths, None);
            if cli.json {
                let runtime_receipt = runtime_receipt(
                    &paths, None, None, &transport, probe_window_started_at,
                );
                println!(
                    "{}",
                    serde_json::json!({
                        "running": false,
                        "state": holder.as_ref().map(lock_holder_state_json).unwrap_or_else(|| serde_json::json!({
                            "kind": "missing",
                            "pid": null,
                            "age_secs": null,
                            "message": "no runtime record",
                            "remedy": missing_remedy,
                        })),
                        "record": null,
                        "binary": env!("CARGO_PKG_VERSION"),
                        "lock_holder": holder.as_ref().map(lock_holder_json),
                        "tailscale_serve": transport,
                        "service_warning": service_warning,
                        "service_status": service_status(service_warning),
                        "runtime_receipt": runtime_receipt,
                    })
                );
            } else if let Some(holder) = &holder {
                let state = lock_holder_display_state(holder);
                println!(
                    "Cassy hub: {}; no runtime record",
                    hub_state_label(state, holder.pid)
                );
                println!("  remedy: {}", hub_state_remedy(state, holder.pid));
                if let Some(warning) = service_warning {
                    println!("ERROR: {warning}");
                }
                println!("{}", render_transport_status(&transport));
            } else {
                println!("Cassy hub is not running: no runtime record");
                println!("  remedy: {missing_remedy}");
                if let Some(warning) = service_warning {
                    println!("ERROR: {warning}");
                }
            }
            let detail = holder
                .as_ref()
                .map(|holder| {
                    format!(
                        "lock holder pid {} ({}) — {}",
                        holder.pid,
                        holder.age_label(),
                        transport.message_with_remedy()
                    )
                })
                .unwrap_or_else(|| error.to_string());
            return Err(super::JsonReportedFailure(anyhow::anyhow!(
                "cas hub runtime record unavailable: {detail}"
            ))
            .into());
        }
    };
    let record_state = hub_display_state(&paths, &record);
    // A replacement can own the machine lock before publishing its record.
    // Keep the dead record as history, but report the live holder's identity
    // and phase, just as `hub service status` does (cas-ebbb).
    let holder = if record_state == HubDisplayState::Exited {
        paths.lock_holders().into_iter().next()
    } else {
        None
    };
    let state = holder.as_ref().map(lock_holder_display_state).unwrap_or(record_state);
    let pid = holder.as_ref().map(|holder| holder.pid).unwrap_or(record.pid);
    let live = state == HubDisplayState::Running;
    let service_warning = super::hub_service::inactive_detached_warning(&paths, Some(&record))?;
    let transport = hub_transport_report(&paths, Some(&record));
    // cas-0140: a failing audit writer refuses every audited request and
    // used to be visible only as a log that fell silent.
    let audit = crate::hub::audit_writer_report(paths.root(), chrono::Utc::now());
    let open_files = crate::hub::open_files::OpenFilesReport::for_process(
        pid,
        if holder.is_some() { None } else { record.nofile_limit },
    );
    if cli.json {
        let runtime_receipt = runtime_receipt(
            &paths, Some(&record), Some(state), &transport, probe_window_started_at,
        );
        println!(
            "{}",
            serde_json::json!({
                "running": live,
                "state": holder.as_ref().map(lock_holder_state_json)
                    .unwrap_or_else(|| hub_record_state_json(&record, state)),
                "record": record,
                "lock_holder": holder.as_ref().map(lock_holder_json),
                "binary": env!("CARGO_PKG_VERSION"),
                "version_warning": version_warning(state, &record.version, env!("CARGO_PKG_VERSION")),
                "tailscale_serve": transport,
                "service_warning": service_warning,
                "service_status": service_status(service_warning),
                "audit": audit,
                "open_files": open_files,
                "runtime_receipt": runtime_receipt,
            })
        );
    } else {
        if holder.is_some() {
            println!("Cassy hub: {}", hub_state_label(state, pid));
            println!("  remedy: {}", hub_state_remedy(state, pid));
        } else {
            println!(
                "{}",
                render_status(&record, state, env!("CARGO_PKG_VERSION"))
            );
        }
        if let Some(warning) = service_warning {
            println!("ERROR: {warning}");
        }
        println!("{}", render_transport_status(&transport));
        println!("{}", render_audit_status(&audit));
        println!("{}", render_open_files_status(&open_files));
    }
    status_verdict(live, service_warning, &transport, &audit)
        .map_err(|error| super::JsonReportedFailure(error).into())
}

/// Failures found after `hub status` printed its report.
fn status_verdict(
    live: bool,
    service_warning: Option<&str>,
    transport: &HubTransportReport,
    audit: &crate::hub::AuditWriterReport,
) -> Result<()> {
    if transport.is_supervised_unavailable() {
        anyhow::bail!("Tailscale Serve publication failed; see status above");
    }
    anyhow::ensure!(live, "cas hub is not ready; see status above");
    // cas-621ec: a hub serving outside its installed service has no restart
    // supervision; that is an error, not a footnote.
    if let Some(warning) = service_warning {
        anyhow::bail!("cas hub {warning}");
    }
    anyhow::ensure!(
        !transport.is_failure(),
        "Tailscale Serve check failed: {}",
        transport.message_with_remedy()
    );
    anyhow::ensure!(!audit.is_failure(), "hub audit writer is failing: {}", audit.message);
    Ok(())
}

fn runtime_receipt(
    paths: &HubRuntimePaths,
    record: Option<&HubProcessRecord>,
    state: Option<HubDisplayState>,
    transport: &HubTransportReport,
    probe_window_started_at: chrono::DateTime<chrono::Utc>,
) -> crate::hub::observation::RuntimeReceipt {
    use crate::hub::observation::{
        Observation, ObservationState, collect_runtime_receipt, requested_publication,
    };
    let hub = match state {
        Some(HubDisplayState::Running) => Observation::new(
            ObservationState::Healthy,
            "loopback_health_and_lock_ready",
            "current_status_probe",
        ),
        Some(HubDisplayState::Exited) => Observation::new(
            ObservationState::Failed,
            "hub_process_exited",
            "current_status_probe",
        ),
        Some(HubDisplayState::Unresponsive { .. }) => Observation::new(
            ObservationState::Failed,
            "hub_health_unresponsive",
            "current_status_probe",
        ),
        Some(HubDisplayState::Starting { wedged: true, .. }) => Observation::new(
            ObservationState::Failed,
            "hub_startup_wedged",
            "current_status_probe",
        ),
        Some(HubDisplayState::Starting { .. }) => Observation::new(
            ObservationState::Unknown,
            "hub_starting",
            "current_status_probe",
        ),
        Some(HubDisplayState::Stopping { .. }) => Observation::new(
            ObservationState::Unknown,
            "hub_stopping",
            "current_status_probe",
        ),
        None => Observation::new(
            ObservationState::Unknown,
            "runtime_record_unavailable",
            "current_status_probe",
        ),
    };
    let publication = if transport.is_failure() {
        Observation::new(
            ObservationState::Failed,
            "owned_serve_route_not_verified",
            "current_status_probe",
        )
    } else if record.is_some_and(|record| record.transport_warning.is_some()) {
        Observation::new(
            ObservationState::Failed,
            "serve_publication_unavailable",
            "current_status_probe",
        )
    } else if requested_publication(paths) == Some(false)
        && record.is_none_or(|r| r.tailscale_serve_target.is_none())
    {
        Observation::new(
            ObservationState::Disabled,
            "host_publication_opt_out",
            "host_config_and_current_status_probe",
        )
    } else if state == Some(HubDisplayState::Running)
        && record.is_some_and(|r| {
            tailscale_enabled(r) && r.tailscale_serve_target.is_some() && r.public_url.is_some()
        })
    {
        Observation::new(
            ObservationState::Healthy,
            "owned_serve_route_matches_live_hub",
            "current_status_probe",
        )
    } else {
        Observation::new(
            ObservationState::Unknown,
            "no_owned_publication_observed",
            "current_status_probe",
        )
    };
    collect_runtime_receipt(paths, record, hub, publication, probe_window_started_at)
}
/// The status screen's audit line (cas-0140): OK with the last row's age, or
/// FAIL with when the writer started failing and why.
fn render_audit_status(report: &crate::hub::AuditWriterReport) -> String {
    let verdict = match report.status {
        "failing" => "FAIL",
        "unknown" => "WARN",
        _ => "OK",
    };
    // cas-cfea: the healthy idle explanation ("last row Nh ago; a hub writes
    // rows only for authenticated requests") overran 80 columns on one line.
    // Keep the verdict and age on the status line and indent the explanation
    // beneath it; `--json` keeps the one-line message.
    if report.status == "ok"
        && let Some((age, why)) = report.message.split_once("; ")
    {
        return format!("Audit log: {verdict} - {age}\n  {why}");
    }
    format!("Audit log: {verdict} - {}", report.message)
}

fn render_open_files_status(report: &crate::hub::open_files::OpenFilesReport) -> String {
    let verdict = match report.status {
        "warning" => "WARN",
        "ok" => "OK",
        _ => "UNKNOWN",
    };
    format!("Open files: {verdict} - {}", report.message)
}

/// `--json` severity of the installed-service finding (cas-621ec).
fn service_status(finding: Option<&str>) -> &'static str {
    match finding {
        Some(
            super::hub_service::MANAGER_TIMEOUT_WARNING
            | super::hub_service::MANAGER_UNAVAILABLE_WARNING,
        ) => "unknown",
        Some(_) => "error",
        None => "ok",
    }
}

fn render_transport_status(report: &HubTransportReport) -> String {
    if !report.is_failure() {
        if report.is_signed_in_loopback_warning() {
            return "Tailscale Serve: WARN - Tailscale is signed in; hub remains loopback-only"
                .to_owned();
        }
        if report
            .message
            .starts_with("hub is loopback-only; Tailscale Serve publication")
        {
            let mut lines = vec!["Tailscale Serve: WARN - unavailable; hub remains loopback-only".to_owned()];
            if let Some((_, cause)) = report.message.split_once(": ") {
                let cause = cause.trim_end_matches("; publication retries automatically");
                lines.extend(crate::cloud::presence::wrap_line(&format!("Cause: {cause}"))
                    .lines().map(|line| format!("  {line}")));
            }
            return lines.join("\n");
        }
        if report
            .message
            .starts_with("hub is loopback-only; no CAS-created Tailscale Serve route")
        {
            return "Tailscale Serve: OK - loopback-only; no CAS-created route".to_owned();
        }
        let message = report
            .message
            .strip_prefix("Tailscale Serve ")
            .unwrap_or(&report.message);
        return format!("Tailscale Serve: OK - {message}");
    }

    let mut lines = if let Some(cause) = report.message.strip_prefix(
        "hub is supervised but not publishable: Tailscale Serve is unavailable: "
    ) {
        let mut lines = vec!["Tailscale Serve: FAIL - supervised hub is not publishable".to_owned()];
        lines.extend(crate::cloud::presence::wrap_line(&format!("Cause: {cause}"))
            .lines().map(|line| format!("  {line}")));
        lines
    } else if let Some(issue) = report.message.strip_prefix("Tailscale: ") {
        issue.lines().enumerate().map(|(index, line)| {
            if index == 0 { format!("Tailscale Serve: FAIL - {line}") }
            else { format!("  {line}") }
        }).collect()
    } else if report.message.starts_with("hub machine lock") {
        vec![format!(
            "Tailscale Serve: FAIL - {}",
            report.message.trim_start_matches("hub machine lock: ")
        )]
    } else if report.message.ends_with(NO_LIVE_SHIM) {
        // GH #1258: a route left behind with no live shim is missing, even
        // when it still names the recorded target.
        vec!["Tailscale Serve: FAIL - the hub owns no live Serve shim for its route".to_owned()]
    } else if report.expected_target.is_some() && report.actual_target.is_some() {
        vec!["Tailscale Serve: FAIL - route target differs from the live hub shim".to_owned()]
    } else {
        vec!["Tailscale Serve: FAIL - CAS ownership receipt is missing".to_owned()]
    };
    match (&report.expected_target, &report.actual_target) {
        (Some(expected), Some(actual)) if expected == actual => {
            lines.push(format!("  route: {expected}"));
        }
        (expected, actual) => {
            lines.extend(expected.iter().map(|expected| format!("  expected: {expected}")));
            lines.extend(actual.iter().map(|actual| format!("  actual: {actual}")));
        }
    }
    if let Some(remedy) = &report.remedy {
        lines.push(format!("  remedy: {remedy}"));
    }
    lines.join("\n")
}

fn lock_holder_json(holder: &HubLockHolder) -> serde_json::Value {
    serde_json::json!({
        "pid": holder.pid,
        "age": holder.age_label(),
        "phase": holder.phase,
        "command": holder.command,
    })
}

fn process_is_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
    }
    #[cfg(not(unix))]
    {
        pid == std::process::id()
    }
}

pub(crate) fn record_is_live(record: &HubProcessRecord) -> bool {
    if !process_is_running(record.pid) {
        return false;
    }
    let url = format!("http://{}:{}/v1/health", record.bind, record.port);
    ureq::get(&url)
        .timeout(Duration::from_millis(500))
        .call()
        .ok()
        .and_then(|response| response.into_json::<serde_json::Value>().ok())
        .is_some_and(|health| {
            health
                .get("schema_version")
                .and_then(|value| value.as_u64())
                == Some(1)
                && health.get("ready").and_then(|value| value.as_bool()) == Some(true)
        })
}

/// A startup record is durable before optional transport setup completes. A
/// lifecycle caller may treat it as ready only after the lock owner reaches
/// the running phase. Missing metadata is accepted only for records written
/// by older binaries, which had no phase marker. Current-version records fail
/// closed when the metadata is missing or being rewritten: `set_phase` updates
/// the lock file in place, and accepting a transiently empty file would expose
/// the startup record before optional transport fields (including `public_url`)
/// have been written.
fn record_is_ready(paths: &HubRuntimePaths, record: &HubProcessRecord) -> bool {
    if record.version == env!("CARGO_PKG_VERSION")
        && record.tailscale_cli.is_some()
        && record.public_url.is_none()
        && record.transport_warning.is_none()
    {
        // The startup record advertises the requested optional transport
        // before ensure() has either published it or recorded its warning.
        // Keep lifecycle callers from treating that intermediate shape as
        // ready even if they observe a phase update racing the record rename.
        return false;
    }
    if !record_is_live(record) {
        return false;
    }
    match paths.read_lock_owner() {
        Some(owner) => {
            owner.pid == record.pid
                && (owner.phase == "running"
                    || (owner.phase.is_empty() && record.version != env!("CARGO_PKG_VERSION")))
        }
        None => record.version != env!("CARGO_PKG_VERSION"),
    }
}

pub(crate) fn hub_transport_report(
    paths: &HubRuntimePaths,
    record: Option<&HubProcessRecord>,
) -> HubTransportReport {
    let manager = TailscaleServeManager::new(paths.root());
    let live = record.is_some_and(|record| record_is_ready(paths, record));
    if live && !publication_required()
        && let Some(warning) = record.and_then(|record| record.transport_warning.as_deref()) {
        return HubTransportReport::ok(format!(
            "hub is loopback-only; Tailscale Serve publication unavailable: {warning}; publication retries automatically"
        ));
    }
    let receipt = match manager.owned_receipt() {
        Ok(receipt) => receipt,
        Err(error) => return HubTransportReport::unavailable(error.to_string()),
    };
    if !live
        && let Some(record) = record
        && record.launched_by.as_deref() == Some("service")
        && let Some(warning) = &record.transport_warning
    {
        return HubTransportReport::supervised_unavailable(warning);
    }
    if let Some(holder) = paths
        .lock_holders()
        .into_iter()
        .find(|holder| !holder.is_stopping())
        && !live
    {
        return HubTransportReport::wedged_lock(
            &holder,
            receipt.is_some() || record.is_some_and(tailscale_enabled),
        );
    }
    if receipt.is_some() {
        let issue = manager.login_issue().unwrap_or_else(|error| Some(error.to_string()));
        if let Some(issue) = issue {
            return HubTransportReport::fail_with_remedy(issue, None, None,
                "Select the signed-in daemon with TAILSCALE_SOCKET, then restart.".to_owned());
        }
    }
    let Some(receipt) = receipt else {
        if record.is_some_and(|record| {
            tailscale_enabled(record) && record.transport_warning.is_none()
        }) {
            return HubTransportReport::fail(
                "the hub record advertises Tailscale Serve but its CAS ownership receipt is missing",
                record.and_then(|record| record.tailscale_serve_target.clone()),
                None,
            );
        }
        if let Some(warning) = record.and_then(|record| record.transport_warning.as_deref()) {
            return HubTransportReport::ok(format!(
                "hub is loopback-only; Tailscale Serve publication was unavailable: {warning}"
            ));
        }
        if live && manager.is_logged_in().unwrap_or(false) {
            return HubTransportReport::ok(
                "hub is loopback-only while Tailscale is signed in; run `cas hub restart --tailscale-serve` to publish the route",
            );
        }
        return HubTransportReport::ok(
            "hub is loopback-only; no CAS-created Tailscale Serve route is recorded",
        );
    };
    let handlers = match manager.serve_handlers(receipt.https_port) {
        Ok(handlers) => handlers,
        Err(error) => return HubTransportReport::unavailable(error.to_string()),
    };
    classify_tailscale_serve(record, live, Some(&receipt), &handlers)
}

/// GH #1258: how a missing-shim failure ends its message, so the status
/// headline names the missing shim rather than a target mismatch.
const NO_LIVE_SHIM: &str = "the current hub does not own a live Serve shim";

fn classify_tailscale_serve(
    record: Option<&HubProcessRecord>,
    live: bool,
    receipt: Option<&TailscaleServeReceipt>,
    handlers: &[(String, String)],
) -> HubTransportReport {
    let Some(receipt) = receipt else {
        return HubTransportReport::ok(
            "hub is loopback-only; no CAS-created Tailscale Serve route is recorded",
        );
    };
    let expected = record
        .and_then(|record| record.tailscale_serve_target.clone())
        .unwrap_or_else(|| receipt.local_target.clone());
    let actual = actual_serve_target(handlers);

    if !live
        || !record.is_some_and(tailscale_enabled)
        || record
            .and_then(|record| record.tailscale_serve_target.as_deref())
            != Some(receipt.local_target.as_str())
    {
        return HubTransportReport::fail(
            format!(
                "CAS-created Tailscale Serve route targets {}, but {NO_LIVE_SHIM}",
                actual.as_deref().unwrap_or("no handler")
            ),
            Some(expected),
            actual,
        );
    }

    let expected_handlers = vec![("/".to_owned(), expected.clone())];
    if handlers != expected_handlers {
        return HubTransportReport::fail(
            format!(
                "Tailscale Serve route target {} does not match the live hub shim {expected}",
                actual.as_deref().unwrap_or("no handler")
            ),
            Some(expected),
            actual,
        );
    }

    HubTransportReport::ok(format!(
        "Tailscale Serve route targets the live hub shim at {expected}"
    ))
}

fn actual_serve_target(handlers: &[(String, String)]) -> Option<String> {
    if handlers.len() == 1 && handlers[0].0 == "/" {
        return Some(handlers[0].1.clone());
    }
    (!handlers.is_empty()).then(|| {
        handlers
            .iter()
            .map(|(path, target)| format!("{path} -> {target}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

struct HubApplicationHost;

static HUB_APPLICATION_HOST: HubApplicationHost = HubApplicationHost;

/// Install this application as the hub's operations and bridge host.
/// Loading the library already did on Linux and macOS.
pub(crate) fn install_hub_application_host() {
    use crate::hub::factory_hooks;
    factory_hooks::install_ops_host(&HUB_APPLICATION_HOST);
    factory_hooks::install_bridge_host(&HUB_APPLICATION_HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod hub_host_load_time_install {
    // The loader calls this before `main` and before any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_hub_application_host();
    }
}

impl HubOpsHooks for HubApplicationHost {
    fn run_fleet_operation(
        &self,
        cas_dir: PathBuf,
        session: String,
        operation: FleetOperation,
        expected: Value,
        attribution: MessageAttribution,
    ) -> HostFuture<'static, Result<Value, FleetOperationError>> {
        Box::pin(async move {
            run_fleet_operation(cas_dir, session, operation, expected, attribution)
                .await
                .map_err(|error| match error {
                    fleet::OperationError::Stale(current) => FleetOperationError::Stale(current),
                    fleet::OperationError::NotFound(detail) => {
                        FleetOperationError::NotFound(detail)
                    }
                    fleet::OperationError::Invalid(detail) => FleetOperationError::Invalid(detail),
                    fleet::OperationError::Failed(detail) => FleetOperationError::Failed(detail),
                })
        })
    }

    fn enqueue_supervisor_receipt(
        &self,
        cas_dir: &Path,
        session: &str,
        text: &str,
        summary: &str,
        in_reply_to: Option<i64>,
        attribution: &MessageAttribution,
    ) -> Result<cas_store::EnqueueOutcome> {
        fleet::enqueue_commander_message(
            cas_dir,
            session,
            "supervisor",
            text,
            Some(summary),
            false,
            in_reply_to,
            attribution,
        )
    }

    #[cfg(test)]
    fn request_merge_text(
        &self,
        task_id: &str,
        title: &str,
        branch: Option<&str>,
        tip: Option<&str>,
    ) -> String {
        fleet::request_merge_text(task_id, title, branch, tip)
    }

    #[cfg(test)]
    fn pinned_epic(&self, session: &str) -> Option<String> {
        fleet::pinned_epic(session)
    }
}

impl HubBridgeHooks for HubApplicationHost {
    fn session_project_root(&self, name: &str) -> Result<PathBuf> {
        let session = session::resolve_session_by_name(name)?;
        session::cas_root_for_session_with_fallback(&session, None)
    }

    fn session_status(&self, name: &str) -> Result<Value> {
        let session = session::resolve_session_by_name(name)?;
        let root = session::cas_root_for_session_with_fallback(&session, None)?;
        let status = session::build_status_json(&session, &root, 20)?;
        Ok(serde_json::to_value(status)?)
    }
}

/// Run one operation through the shared facade, checking `expected` first.
/// Store work runs on a blocking thread; worker operations then await the
/// same `CasService` body their MCP action runs.
async fn run_fleet_operation(
    cas_dir: PathBuf,
    session: String,
    operation: FleetOperation,
    expected: serde_json::Value,
    attribution: MessageAttribution,
) -> Result<Value, fleet::OperationError> {
    use crate::ops::fleet::{self, OperationError, WorkerExpected, WorkerOperation};
    let (kind, worker, operation) = match operation {
        FleetOperation::SpawnWorkers { count, task_id } => {
            if !(1..=4).contains(&count) {
                return Err(OperationError::Invalid(
                    "count must be between 1 and 4".to_string(),
                ));
            }
            (
                "spawn_workers",
                None,
                WorkerOperation::Spawn { count, task_id },
            )
        }
        FleetOperation::SetWorkerHold { worker, hold } => (
            "set_worker_hold",
            Some(worker.clone()),
            WorkerOperation::Hold { worker, hold },
        ),
        FleetOperation::RecycleWorker { worker } => (
            "recycle_worker",
            Some(worker.clone()),
            WorkerOperation::Recycle { worker },
        ),
        FleetOperation::ShutdownWorkers { workers, force } => {
            let [worker] = <[String; 1]>::try_from(workers).map_err(|_| {
                OperationError::Invalid(
                    "shutdown_workers stops exactly one worker per operation".to_string(),
                )
            })?;
            (
                "shutdown_workers",
                Some(worker.clone()),
                WorkerOperation::Shutdown { worker, force },
            )
        }
        // O5 runs the supervisor's async task_update on the hub's runtime.
        FleetOperation::AssignTask { task_id, assignee } => {
            return run_assign_task(
                &cas_dir,
                &task_id,
                assignee.as_deref(),
                expected,
                &attribution,
            )
            .await;
        }
        other => {
            return tokio::task::spawn_blocking(move || {
                run_store_operation(&cas_dir, &session, other, expected, &attribution)
            })
            .await
            .unwrap_or_else(|error| Err(OperationError::Failed(error.to_string())));
        }
    };
    if let Some(worker) = worker {
        let expected: WorkerExpected = serde_json::from_value(expected).map_err(|error| {
            OperationError::Invalid(format!(
                "expected must name the worker and the generation you saw: {error}"
            ))
        })?;
        let (dir, name) = (cas_dir.clone(), session.clone());
        tokio::task::spawn_blocking(move || {
            fleet::check_worker_generation(&dir, &name, &worker, &expected)
        })
        .await
        .unwrap_or_else(|error| Err(OperationError::Failed(error.to_string())))?;
    }
    let detail = fleet::run_worker_operation(&cas_dir, &session, operation).await?;
    Ok(serde_json::json!({"kind": kind, "detail": detail}))
}

/// O1 and O2: operations that only touch the session's stores.
fn run_store_operation(
    cas_dir: &Path,
    session: &str,
    operation: FleetOperation,
    expected: serde_json::Value,
    attribution: &MessageAttribution,
) -> Result<Value, fleet::OperationError> {
    use crate::ops::fleet::{self, FocusEpic, OperationError};
    match operation {
        FleetOperation::RequestMerge { task_id } => {
            let expected: fleet::RequestMergeExpected = serde_json::from_value(expected)
                .map_err(|error| {
                    OperationError::Invalid(format!(
                        "expected must name the task's status and tip: {error}"
                    ))
                })?;
            let notification_id =
                fleet::request_merge(cas_dir, session, &task_id, &expected, attribution)?;
            Ok(serde_json::json!({
                "kind": "request_merge",
                "task_id": task_id,
                "notification_id": notification_id,
            }))
        }
        FleetOperation::FocusEpic { epic_id, clear } => {
            #[derive(Deserialize)]
            struct Expected {
                epic_id: Option<String>,
            }
            let expected: Expected = serde_json::from_value(expected).map_err(|error| {
                OperationError::Invalid(format!(
                    "expected must name the epic the session is focused on (or null): {error}"
                ))
            })?;
            let current = fleet::pinned_epic(session);
            if current != expected.epic_id {
                return Err(OperationError::Stale(
                    serde_json::json!({"epic_id": current}),
                ));
            }
            let request = match (clear, epic_id.as_deref().map(str::trim)) {
                (true, _) => FocusEpic::Clear,
                (false, Some(epic_id)) if !epic_id.is_empty() => FocusEpic::Pin {
                    epic_id,
                    delivery_mode: None,
                },
                _ => {
                    return Err(OperationError::Invalid(
                        "focus_epic needs an epic_id or clear=true".to_string(),
                    ));
                }
            };
            let cas_root = cas_dir;
            let text = fleet::focus_epic(cas_root, session, request)?;
            let now = fleet::pinned_epic(session);
            Ok(serde_json::json!({
                "kind": "focus_epic",
                "epic_id": now,
                "prior_epic_id": current,
                "detail": text,
                // S3 (cas-31f0): Undo sends this as a new operation.
                "inverse": fleet::focus_epic_inverse(current.as_deref(), now.as_deref()),
            }))
        }
        FleetOperation::BestowCrown => fleet::bestow_crown(cas_dir, session),
        worker => Err(OperationError::Failed(format!(
            "{} is a worker operation, not a store operation",
            worker.action()
        ))),
    }
}

/// O5 (S3, cas-31f0): the precondition names the task's `updated_at` and
/// assignee as the operator saw them.
async fn run_assign_task(
    cas_dir: &Path,
    task_id: &str,
    assignee: Option<&str>,
    expected: serde_json::Value,
    attribution: &MessageAttribution,
) -> Result<Value, fleet::OperationError> {
    use crate::ops::fleet::{self, OperationError};
    let expected: fleet::AssignTaskExpected = serde_json::from_value(expected).map_err(|error| {
        OperationError::Invalid(format!(
            "expected must name the task's updated_at and current assignee (or null): {error}"
        ))
    })?;
    fleet::assign_task(cas_dir, task_id, assignee, &expected, attribution).await
}
