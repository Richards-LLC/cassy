//! Lifecycle-safe Tailscale Serve integration for Commander.
//!
//! Design-port of the command/status shape in pingdotgg/t3code's
//! `packages/tailscale/src/tailscale.ts` (MIT). Cassy keeps its own ownership
//! receipt and never resets or replaces an unrelated Serve configuration.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bounded_process::{self, BoundedCommandError, Deadline};

#[cfg(test)]
fn private_tempdir() -> tempfile::TempDir {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("temporary directory must be canonicalizable");
    tempfile::tempdir_in(parent).expect("canonical temporary fixture directory")
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
// A successful ensure uses four CLI commands for a free port, or six when it
// first removes an owned stale route. The launcher must allow that complete
// bounded sequence before declaring a still-starting hub dead.
const MAX_SUCCESSFUL_ENSURE_COMMANDS: u32 = 6;
const RECEIPT_FILE: &str = "tailscale-serve.json";
const TEARDOWN_RECEIPT_FILE: &str = "tailscale-serve-teardown.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TailscaleServeReceipt {
    pub schema_version: u32,
    pub public_url: String,
    pub local_target: String,
    pub https_port: u16,
    pub created_by_cas: bool,
    /// CLI selected when the mapping was created. Empty means a legacy
    /// receipt did not record this diagnostic-only detail.
    #[serde(default)]
    pub executable: String,
    /// Explicit daemon selection survives later CLI invocations and stops.
    #[serde(default)]
    pub socket: Option<String>,
    pub status_before: Value,
    pub status_after: Value,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct TailscaleTeardownReceipt {
    schema_version: u32,
    public_url: String,
    local_target: String,
    https_port: u16,
    #[serde(default)]
    socket: Option<String>,
    status_before: Value,
    status_after: Value,
    recorded_at: String,
}

/// Auto transport cannot publish until the operator installs or signs in.
/// This is distinct from a daemon outage, which service managers retry.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct PublicationUnavailable(String);

#[derive(Debug, Clone)]
pub struct TailscaleServeManager {
    executable: OsString,
    state_dir: PathBuf,
    socket: Option<OsString>,
    deadline: Option<Deadline>,
    cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl TailscaleServeManager {
    pub(crate) fn successful_ensure_budget() -> Duration {
        COMMAND_TIMEOUT * MAX_SUCCESSFUL_ENSURE_COMMANDS
    }

    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        let mut manager = Self::with_executable(state_dir, tailscale_executable());
        // Even an explicitly empty environment value chooses the CLI default.
        // Never turn the diagnostic executable receipt into execution authority.
        if env::var_os("TAILSCALE_SOCKET").is_none() {
            let socket = match manager.owned_receipt().ok().flatten() {
                Some(receipt) => receipt.socket,
                None => manager.last_teardown().and_then(|receipt| receipt.socket),
            };
            manager.socket = socket.filter(|socket| !socket.is_empty()).map(OsString::from);
        }
        manager
    }

    pub fn with_executable(state_dir: impl AsRef<Path>, executable: impl AsRef<OsStr>) -> Self {
        Self {
            executable: executable.as_ref().to_owned(),
            state_dir: state_dir.as_ref().to_path_buf(),
            socket: env::var_os("TAILSCALE_SOCKET").filter(|socket| !socket.is_empty()),
            deadline: None,
            cancelled: None,
        }
    }

    pub fn executable_display(&self) -> String {
        self.executable.to_string_lossy().into_owned()
    }

    pub(crate) fn socket(&self) -> Option<&OsStr> {
        self.socket.as_deref()
    }

    pub(crate) fn with_cancellation(mut self, cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    pub(crate) fn within_deadline(mut self, deadline: Deadline) -> Self {
        self.deadline = Some(deadline);
        self
    }

    fn last_teardown(&self) -> Option<TailscaleTeardownReceipt> {
        let bytes = fs::read(self.state_dir.join(TEARDOWN_RECEIPT_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub(crate) fn last_https_port(&self) -> Option<u16> {
        self.last_teardown().map(|receipt| receipt.https_port).filter(|port| *port != 0)
    }

    pub(crate) fn cli_available(&self) -> bool {
        Path::new(&self.executable).is_file()
            || self.executable.to_str().and_then(executable_on_path).is_some()
    }

    /// Service startup races the local Tailscale daemon after login. All
    /// attempts share the existing startup deadline, including CLI commands.
    pub(crate) async fn ensure_for_service(
        &self,
        local_port: u16,
        https_port: u16,
        prior_target: Option<(u16, String)>,
    ) -> Result<TailscaleServeReceipt> {
        let mut manager = self.clone();
        let deadline = Deadline::after(Self::successful_ensure_budget());
        manager.deadline = Some(deadline);
        let mut delays = [1, 2, 4].into_iter();
        loop {
            match manager.ensure_with_prior_target(local_port, https_port, prior_target.clone()) {
                Ok(receipt) => return Ok(receipt),
                Err(error) => {
                    if error.is::<PublicationUnavailable>() { return Err(error); }
                    let Some(delay) = delays.next().map(Duration::from_secs)
                        .filter(|delay| deadline.remaining() > *delay)
                    else { return Err(error); };
                    tracing::warn!(%error, ?delay, "retrying Tailscale Serve service startup");
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    pub fn ensure(&self, local_port: u16, https_port: u16) -> Result<TailscaleServeReceipt> {
        self.ensure_with_prior_target(local_port, https_port, None)
    }

    /// `prior_target` is captured before a replacement hub writes its new
    /// process.json. That write otherwise erases the dead hub's shim evidence.
    pub fn ensure_with_prior_target(
        &self,
        local_port: u16,
        https_port: u16,
        prior_target: Option<(u16, String)>,
    ) -> Result<TailscaleServeReceipt> {
        let local_target = format!("http://127.0.0.1:{local_port}");
        if !self.cli_available() {
            return Err(PublicationUnavailable(tailscale_unavailable_message()).into());
        }
        let status = self.status()?;
        if let Some(issue) = self.login_issue_for(&status) {
            if matches!(status.get("BackendState").and_then(Value::as_str),
                Some("NeedsLogin" | "NeedsMachineAuth")) {
                return Err(PublicationUnavailable(format!(
                    "{issue}\nSign in to the selected daemon."
                )).into());
            }
            anyhow::bail!("{issue}");
        }
        let dns_name = status
            .get("Self")
            .and_then(|value| value.get("DNSName"))
            .and_then(Value::as_str)
            .map(|name| name.trim_end_matches('.'))
            .filter(|name| valid_dns_name(name))
            .context("tailscale is not logged in or has no MagicDNS name")?;
        let public_url = if https_port == 443 {
            format!("https://{dns_name}/")
        } else {
            format!("https://{dns_name}:{https_port}/")
        };
        let before = self.serve_status()?;
        let handlers = handlers_on_port(&before, https_port);
        let dead_own_mapping = || {
            self.dead_recorded_mapping(https_port, &handlers).is_some()
                || dead_known_target(prior_target.as_ref(), https_port, &handlers)
                || self.dead_torn_down_mapping(https_port, &handlers)
        };
        let created_by_cas = if handlers.is_empty() {
            true
        } else {
            if handlers == vec![("/".to_owned(), local_target.clone())] {
                false
            } else if let Some(previous) = self.owned_receipt()? {
                // A fresh hub gets a fresh ephemeral shim port. If the old
                // process died before its cleanup ran, remove only the exact
                // unchanged mapping described by Cassy's receipt before
                // publishing the new shim. Any changed mapping remains owned
                // by its operator and is never overwritten.
                anyhow::ensure!(
                    (previous.https_port == https_port
                        && handlers == vec![("/".to_owned(), previous.local_target.clone())])
                        || dead_own_mapping(),
                    "{}", self.mapping_conflict(https_port)
                );
                self.run(&[
                    "serve".into(),
                    format!("--https={https_port}"),
                    "off".into(),
                ])?;
                anyhow::ensure!(
                    handlers_on_port(&self.serve_status()?, https_port).is_empty(),
                    "tailscale Serve did not remove the stale Cassy mapping"
                );
                remove_receipt_if_present(&self.state_dir.join(RECEIPT_FILE))?;
                true
            } else if dead_own_mapping() {
                self.run(&[
                    "serve".into(),
                    format!("--https={https_port}"),
                    "off".into(),
                ])?;
                anyhow::ensure!(
                    handlers_on_port(&self.serve_status()?, https_port).is_empty(),
                    "tailscale Serve did not remove the stale Cassy mapping"
                );
                true
            } else {
                anyhow::bail!(
                    "{}", self.mapping_conflict(https_port)
                )
            }
        };
        if created_by_cas {
            self.publish_with_receipt(&public_url, &local_target, https_port, &before)?;
        }
        let finish = || -> Result<TailscaleServeReceipt> {
            let after = self.serve_status()?;
            anyhow::ensure!(
                handlers_on_port(&after, https_port)
                    == vec![("/".to_owned(), local_target.clone())],
                "tailscale Serve did not install the requested Cassy proxy"
            );
            let receipt = TailscaleServeReceipt {
                schema_version: 1,
                public_url,
                local_target: local_target.clone(),
                https_port,
                created_by_cas,
                executable: self.executable_display(),
                socket: self.socket.as_ref().map(|socket| socket.to_string_lossy().into_owned()),
                status_before: before,
                status_after: after,
                recorded_at: chrono::Utc::now().to_rfc3339(),
            };
            if created_by_cas {
                write_private_json(&self.state_dir.join(RECEIPT_FILE), &receipt)?;
            }
            Ok(receipt)
        };
        match finish() {
            Ok(receipt) => Ok(receipt),
            Err(error) if created_by_cas => {
                match self.rollback_created(https_port, &local_target) {
                    Ok(()) => Err(error.context("Tailscale Serve setup rolled back")),
                    Err(rollback) => Err(error.context(format!(
                        "Tailscale Serve setup failed and rollback was refused: {rollback}"
                    ))),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Persist ownership before the external command can install the route.
    /// A forced kill after `serve --bg` then leaves enough evidence for stop
    /// or the next start to remove the exact route.
    fn publish_with_receipt(
        &self,
        public_url: &str,
        local_target: &str,
        https_port: u16,
        before: &Value,
    ) -> Result<()> {
        let pending = TailscaleServeReceipt {
            schema_version: 1,
            public_url: public_url.to_owned(),
            local_target: local_target.to_owned(),
            https_port,
            created_by_cas: true,
            executable: self.executable_display(),
            socket: self.socket.as_ref().map(|socket| socket.to_string_lossy().into_owned()),
            status_before: before.clone(),
            status_after: Value::Null,
            recorded_at: chrono::Utc::now().to_rfc3339(),
        };
        write_private_json(&self.state_dir.join(RECEIPT_FILE), &pending)?;
        if let Err(error) = self.run(&[
            "serve".into(),
            "--bg".into(),
            "--yes".into(),
            format!("--https={https_port}"),
            local_target.to_owned(),
        ]) {
            // The command may have installed the route before returning an
            // error. Keep the receipt if so; the next lifecycle call owns it.
            if self.serve_status().is_ok_and(|status| {
                handlers_on_port(&status, https_port)
                    != vec![("/".to_owned(), local_target.to_owned())]
            }) {
                remove_receipt_if_present(&self.state_dir.join(RECEIPT_FILE))?;
            }
            return Err(error);
        }
        Ok(())
    }

    fn dead_recorded_mapping(
        &self,
        https_port: u16,
        handlers: &[(String, String)],
    ) -> Option<String> {
        let record = match super::HubRuntimePaths::new(&self.state_dir).read_process_record() {
            Ok(record) => record,
            Err(_) => return None,
        };
        let Some(target) = record.tailscale_serve_target else {
            return None;
        };
        if record.tailscale_serve_port == Some(https_port)
            && handlers == [("/".to_owned(), target.clone())]
            && dead_loopback_target(&target)
        {
            Some(target)
        } else {
            None
        }
    }

    /// A stop that ran while Tailscale reported no Serve config removes the
    /// receipt and process record, then the mapping reappears once Tailscale
    /// is back up. The teardown receipt is the remaining proof Cassy made it.
    fn dead_torn_down_mapping(&self, https_port: u16, handlers: &[(String, String)]) -> bool {
        self.last_teardown().is_some_and(|teardown| {
            dead_known_target(Some(&(teardown.https_port, teardown.local_target)), https_port, handlers)
        })
    }

    fn rollback_created(&self, https_port: u16, local_target: &str) -> Result<()> {
        let current = self.serve_status()?;
        let handlers = handlers_on_port(&current, https_port);
        if handlers.is_empty() {
            remove_receipt_if_present(&self.state_dir.join(RECEIPT_FILE))?;
            return Ok(());
        }
        anyhow::ensure!(
            handlers == vec![("/".to_owned(), local_target.to_owned())],
            "Tailscale Serve mapping changed during setup; leaving it untouched"
        );
        self.run(&[
            "serve".into(),
            format!("--https={https_port}"),
            "off".into(),
        ])?;
        anyhow::ensure!(
            handlers_on_port(&self.serve_status()?, https_port).is_empty(),
            "Tailscale Serve rollback did not remove the Cassy mapping"
        );
        remove_receipt_if_present(&self.state_dir.join(RECEIPT_FILE))?;
        Ok(())
    }

    /// Disable only a mapping Cassy created and only while it is still unchanged.
    pub fn disable_owned(&self) -> Result<Option<TailscaleServeReceipt>> {
        let path = self.state_dir.join(RECEIPT_FILE);
        let owned = self.owned_receipt()?;
        let record = super::HubRuntimePaths::new(&self.state_dir)
            .read_process_record()
            .ok();
        let https_port = owned
            .as_ref()
            .map(|receipt| receipt.https_port)
            .or_else(|| {
                record
                    .as_ref()
                    .and_then(|record| record.tailscale_serve_port)
            });
        let Some(https_port) = https_port else {
            return Ok(None);
        };
        let before = self.serve_status()?;
        let handlers = handlers_on_port(&before, https_port);
        // A dead loopback service may belong to the operator. Only an exact
        // receipt or process target proves this mapping was published by Cassy.
        let recorded = self.dead_recorded_mapping(https_port, &handlers);
        let mut receipt = match owned.or_else(|| {
            recorded.as_ref().map(|target| TailscaleServeReceipt {
                schema_version: 1,
                public_url: record
                    .as_ref()
                    .and_then(|record| record.public_url.clone())
                    .unwrap_or_else(|| format!("HTTPS port {https_port}")),
                local_target: target.clone(),
                https_port,
                created_by_cas: true,
                executable: self.executable_display(),
                socket: self.socket.as_ref().map(|socket| socket.to_string_lossy().into_owned()),
                status_before: Value::Null,
                status_after: before.clone(),
                recorded_at: chrono::Utc::now().to_rfc3339(),
            })
        }) {
            Some(receipt) => receipt,
            None => return Ok(None),
        };
        if handlers.is_empty() {
            self.write_teardown(&receipt, before.clone(), before)?;
            remove_receipt_if_present(&path)?;
            return Ok(None);
        }
        if handlers != vec![("/".to_owned(), receipt.local_target.clone())] {
            if let Some(target) = recorded {
                receipt.local_target = target;
            }
        }
        anyhow::ensure!(
            handlers == vec![("/".to_owned(), receipt.local_target.clone())],
            "Tailscale Serve mapping changed since Cassy created it; leaving it untouched"
        );
        self.run(&[
            "serve".into(),
            format!("--https={}", receipt.https_port),
            "off".into(),
        ])?;
        let after = self.serve_status()?;
        anyhow::ensure!(
            handlers_on_port(&after, receipt.https_port).is_empty(),
            "tailscale Serve did not remove the Cassy mapping"
        );
        self.write_teardown(&receipt, before, after)?;
        remove_receipt_if_present(&path)?;
        Ok(Some(receipt))
    }

    fn write_teardown(&self, receipt: &TailscaleServeReceipt, before: Value, after: Value) -> Result<()> {
        let teardown = TailscaleTeardownReceipt {
            schema_version: 1,
            public_url: receipt.public_url.clone(),
            local_target: receipt.local_target.clone(),
            https_port: receipt.https_port,
            socket: self.socket.as_ref().map(|socket| socket.to_string_lossy().into_owned()),
            status_before: before,
            status_after: after,
            recorded_at: chrono::Utc::now().to_rfc3339(),
        };
        write_private_json(&self.state_dir.join(TEARDOWN_RECEIPT_FILE), &teardown)
    }

    /// Load Cassy's current ownership receipt, if there is one.
    pub fn owned_receipt(&self) -> Result<Option<TailscaleServeReceipt>> {
        let path = self.state_dir.join(RECEIPT_FILE);
        let receipt: TailscaleServeReceipt = match fs::read(path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("invalid Cassy Tailscale receipt")?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        anyhow::ensure!(
            receipt.created_by_cas,
            "Cassy does not own this Tailscale mapping"
        );
        Ok(Some(receipt))
    }

    /// Check whether the exact mapping recorded in an ownership receipt is gone.
    pub fn mapping_is_absent(&self, receipt: &TailscaleServeReceipt) -> Result<bool> {
        Ok(handlers_on_port(&self.serve_status()?, receipt.https_port).is_empty())
    }

    /// Read the handlers currently published on one HTTPS port without
    /// changing the user's Tailscale configuration.
    pub fn serve_handlers(&self, https_port: u16) -> Result<Vec<(String, String)>> {
        Ok(handlers_on_port(&self.serve_status()?, https_port))
    }

    fn mapping_conflict(&self, https_port: u16) -> String {
        let mut cli = shell_words::quote(&self.executable_display()).into_owned();
        if let Some(socket) = &self.socket {
            cli.push(' ');
            cli.push_str(&shell_words::quote(&format!("--socket={}", socket.to_string_lossy())));
        }
        format!(
            "tailscale Serve HTTPS port {https_port} is already owned by another mapping\n\
             Inspect: {cli} serve status\n\
             Only if safe to remove: {cli} serve --https={https_port} off\n\
             Then run `cas hub restart --tailscale-serve`."
        )
    }

    fn status(&self) -> Result<Value> {
        self.run_json(&["status".into(), "--json".into()])
    }

    /// Return whether Tailscale reports a signed-in local node.
    ///
    /// This uses the same bounded `status --json` probe as Serve setup, so a
    /// missing or wedged CLI cannot make doctor hang.
    pub fn is_logged_in(&self) -> Result<bool> {
        Ok(self.login_issue()?.is_none())
    }

    pub(crate) fn socket_display(&self) -> String {
        self.socket.as_ref().map(|socket| socket.to_string_lossy().into_owned())
            .unwrap_or_else(|| "CLI default".to_owned())
    }

    pub(crate) fn login_issue(&self) -> Result<Option<String>> {
        let status = self.status().map_err(|error| anyhow::anyhow!(
            "Tailscale: probe failed\nCLI: {}\nSocket: {}\nCause: {error}",
            self.executable_display(), self.socket_display()))?;
        Ok(self.login_issue_for(&status))
    }

    fn login_issue_for(&self, status: &Value) -> Option<String> {
        let dns_available = status
            .get("Self")
            .and_then(|value| value.get("DNSName"))
            .and_then(Value::as_str)
            .is_some_and(|name| valid_dns_name(name.trim_end_matches('.')));
        let cause = match status.get("BackendState").and_then(Value::as_str) {
            Some(state) if state != "Running" => match state {
                "Stopped" => "Stopped",
                "NeedsLogin" => "NeedsLogin",
                "NeedsMachineAuth" => "NeedsMachineAuth",
                _ => "not running",
            },
            _ if !dns_available => "no MagicDNS name",
            _ => return None,
        };
        Some(format!("Tailscale: {cause}\nCLI: {}\nSocket: {}",
            self.executable_display(), self.socket_display()))
    }

    fn serve_status(&self) -> Result<Value> {
        self.run_json(&["serve".into(), "status".into(), "--json".into()])
    }

    fn run_json(&self, args: &[String]) -> Result<Value> {
        let output = self.run(args)?;
        anyhow::ensure!(!String::from_utf8_lossy(&output).contains("Tailscale GUI failed to start"),
            "Tailscale entered GUI mode; TAILSCALE_BE_CLI=1 is required for CLI commands");
        serde_json::from_slice(&output).context("tailscale returned invalid status JSON")
    }

    fn run(&self, args: &[String]) -> Result<Vec<u8>> {
        let mut command = tailscale_command_with_term(&self.executable, env::var_os("TERM"));
        if let Some(socket) = &self.socket {
            command.arg(format!("--socket={}", socket.to_string_lossy()));
        }
        command.args(args);
        let output = bounded_process::run_command_cancellable(
            &mut command,
            self.deadline.unwrap_or_else(|| Deadline::after(COMMAND_TIMEOUT)),
            COMMAND_TIMEOUT,
            Stdio::null(),
            self.cancelled.as_deref(),
        )
        .map_err(|error| match error {
            BoundedCommandError::TimedOut => anyhow::anyhow!("tailscale command timed out"),
            BoundedCommandError::Io => anyhow::anyhow!(tailscale_unavailable_message()),
        })?;
        anyhow::ensure!(
            output.status.success(),
            "tailscale command refused ({})",
            classify_stderr(&output.stderr)
        );
        Ok(output.stdout)
    }
}

pub(super) fn tailscale_command(executable: &OsStr) -> Command {
    let mut command = tailscale_command_with_term(executable, env::var_os("TERM"));
    if let Some(socket) = env::var_os("TAILSCALE_SOCKET").filter(|socket| !socket.is_empty()) {
        command.arg(format!("--socket={}", socket.to_string_lossy()));
    }
    command
}

fn tailscale_command_with_term(executable: &OsStr, term: Option<OsString>) -> Command {
    let mut command = Command::new(executable);
    command.env("TAILSCALE_BE_CLI", "1");
    if term.is_none() {
        command.env("TERM", "dumb");
    }
    command
}

pub(super) fn tailscale_executable() -> OsString {
    // `TAILSCALE` is an operator-controlled escape hatch for service
    // environments whose PATH does not contain the CLI. Do not discover the
    // macOS app by running `version`: that binary can start the menubar
    // application's AppKit event loop when the GUI is closed.
    if let Some(path) = env::var_os("TAILSCALE").filter(|path| !path.is_empty()) {
        return path;
    }
    if cfg!(windows) {
        return OsString::from("tailscale.exe");
    }
    select_tailscale_executable(executable_on_path("tailscale"))
}

fn select_tailscale_executable(path_cli: Option<PathBuf>) -> OsString {
    select_tailscale_executable_with_app(
        path_cli,
        macos_homebrew_tailscale_executable(),
        macos_tailscale_app_executable(),
    )
}

fn select_tailscale_executable_with_app(
    path_cli: Option<PathBuf>,
    homebrew_cli: Option<PathBuf>,
    macos_app_cli: Option<PathBuf>,
) -> OsString {
    if let Some(path) = path_cli {
        return path.into_os_string();
    }
    if let Some(path) = homebrew_cli {
        return path.into_os_string();
    }
    if let Some(path) = macos_app_cli {
        // Invoke the real app-bundle path. A symlink to this binary makes the
        // Swift bundle check report an unknown bundle identifier.
        return path.into_os_string();
    }
    OsString::from("tailscale")
}

#[cfg(target_os = "macos")]
fn macos_homebrew_tailscale_executable() -> Option<PathBuf> {
    ["/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"]
        .into_iter()
        .map(PathBuf::from)
        .find(|candidate| candidate.is_file())
}

#[cfg(not(target_os = "macos"))]
fn macos_homebrew_tailscale_executable() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn macos_tailscale_app_executable() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from(MACOS_TAILSCALE_APP_CLI)];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications/Tailscale.app/Contents/MacOS/Tailscale"));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

#[cfg(not(target_os = "macos"))]
fn macos_tailscale_app_executable() -> Option<PathBuf> {
    None
}

const MACOS_TAILSCALE_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

#[cfg(target_os = "macos")]
fn tailscale_unavailable_message() -> String {
    let user_app = dirs::home_dir()
        .map(|home| {
            home.join("Applications/Tailscale.app/Contents/MacOS/Tailscale")
                .display()
                .to_string()
        })
        .unwrap_or_else(|| "~/Applications/Tailscale.app/Contents/MacOS/Tailscale".to_owned());
    format!(
        "tailscale CLI is unavailable; looked for `tailscale` on PATH, `/opt/homebrew/bin/tailscale`, `/usr/local/bin/tailscale`, `{MACOS_TAILSCALE_APP_CLI}`, and `{user_app}`; install Tailscale and sign in first"
    )
}

#[cfg(not(target_os = "macos"))]
fn tailscale_unavailable_message() -> String {
    "tailscale CLI is unavailable; looked for `tailscale` on PATH; install Tailscale and sign in first".to_owned()
}

fn executable_on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

fn valid_dns_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

fn dead_loopback_target(target: &str) -> bool {
    let Some(port) = target
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
    else {
        return false;
    };
    if port == 0 {
        return false;
    }
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&address, Duration::from_millis(100))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
}

fn dead_known_target(
    known: Option<&(u16, String)>,
    https_port: u16,
    handlers: &[(String, String)],
) -> bool {
    known.is_some_and(|(port, target)| {
        *port == https_port
            && handlers == [("/".to_owned(), target.clone())]
            && dead_loopback_target(target)
    })
}

fn classify_stderr(stderr: &[u8]) -> &'static str {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if text.contains("not logged in") || text.contains("logged out") {
        "not-logged-in"
    } else if text.contains("permission denied") || text.contains("access denied") {
        "permission-denied"
    } else if text.contains("serve is not enabled") {
        "serve-not-enabled"
    } else {
        "unknown"
    }
}

fn handlers_on_port(status: &Value, port: u16) -> Vec<(String, String)> {
    let mut handlers = Vec::new();
    collect_web_handlers(status, port, &mut handlers);
    handlers.sort();
    handlers.dedup();
    handlers
}

fn collect_web_handlers(value: &Value, port: u16, output: &mut Vec<(String, String)>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::Object(web)) = object.get("Web") {
                for (host_port, entry) in web {
                    if host_port.rsplit_once(':').and_then(|(_, p)| p.parse().ok()) != Some(port) {
                        continue;
                    }
                    let Some(Value::Object(handlers)) = entry.get("Handlers") else {
                        continue;
                    };
                    for (path, handler) in handlers {
                        if let Some(proxy) = handler.get("Proxy").and_then(Value::as_str) {
                            output.push((path.clone(), proxy.trim_end_matches('/').to_owned()));
                        } else {
                            output.push((path.clone(), "<non-proxy>".to_owned()));
                        }
                    }
                }
            }
            for child in object.values() {
                collect_web_handlers(child, port, output);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_web_handlers(child, port, output);
            }
        }
        _ => {}
    }
}

fn write_private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("Tailscale receipt has no parent")?;
    super::ensure_private_dir(parent)?;
    let temporary = parent.join(format!(".tailscale-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn remove_receipt_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn stateful_mock(temp: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let binary = temp.join("tailscale");
        let state = temp.join("serve-state");
        let calls = temp.join("calls");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'status --json') printf '%s' '{{\"Self\":{{\"DNSName\":\"node.tail.ts.net.\"}}}}' ;;\n'serve status --json') if [ -f '{}' ]; then target=$(/bin/cat '{}'); printf '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"%s\"}}}}}}}}}}' \"$target\"; else printf '%s' '{{}}'; fi ;;\n'serve --bg --yes --https=443 '*) printf '%s' \"$5\" > '{}' ;;\n'serve --https=443 off') rm -f '{}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display(),
            state.display(),
            state.display(),
            state.display(),
            state.display()
        );
        crate::test_paths::warm_stub(&binary, &script);
        (binary, state, calls)
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_publication_has_receipt_for_stop_and_next_start() {
        let temp = private_tempdir();
        let (binary, state, calls) = stateful_mock(temp.path());
        let manager = TailscaleServeManager::with_executable(temp.path().join("hub"), &binary);
        let before = manager.serve_status().unwrap();
        manager
            .publish_with_receipt(
                "https://node.tail.ts.net/",
                "http://127.0.0.1:4173",
                443,
                &before,
            )
            .unwrap();
        // Simulate SIGKILL before ensure's finish() updates the receipt.
        let pending = manager.owned_receipt().unwrap().unwrap();
        assert!(pending.status_after.is_null());
        assert!(manager.disable_owned().unwrap().is_some());
        assert!(!state.exists());
        assert!(!manager.state_dir.join(RECEIPT_FILE).exists());

        manager
            .publish_with_receipt(
                "https://node.tail.ts.net/",
                "http://127.0.0.1:4173",
                443,
                &before,
            )
            .unwrap();
        let next = manager.ensure(4174, 443).unwrap();
        assert_eq!(next.local_target, "http://127.0.0.1:4174");
        assert_eq!(fs::read_to_string(&state).unwrap(), next.local_target);
        assert_eq!(
            fs::read_to_string(calls)
                .unwrap()
                .matches("serve --https=443 off")
                .count(),
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn dead_recorded_shim_replaces_stale_receipt_but_operator_route_is_preserved() {
        let temp = private_tempdir();
        let (binary, state, calls) = stateful_mock(temp.path());
        let hub = temp.path().join("hub");
        let manager = TailscaleServeManager::with_executable(&hub, &binary);
        let old = manager.ensure(4173, 443).unwrap();
        let dead_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let target = format!("http://127.0.0.1:{dead_port}");
        let mut record: super::super::HubProcessRecord = serde_json::from_value(serde_json::json!({
            "pid": 999999, "bind": "127.0.0.1", "port": 4173, "version": "test", "started_at": "test",
            "tailscale_serve_port": 443, "tailscale_serve_target": target
        })).unwrap();
        crate::hub::HubRuntimePaths::new(&hub)
            .write_process_record(&record)
            .unwrap();
        fs::write(&state, &target).unwrap();
        assert_ne!(old.local_target, target, "old receipt and new shim differ");
        assert_eq!(manager.owned_receipt().unwrap().unwrap(), old);
        assert_eq!(
            manager.disable_owned().unwrap().unwrap().local_target,
            target
        );
        assert!(!state.exists());

        // Legacy kill after publication but before receipt: process.json is
        // the remaining evidence and the next start can reclaim its dead shim.
        fs::write(&state, &target).unwrap();
        let next = manager.ensure(4174, 443).unwrap();
        assert_eq!(next.local_target, "http://127.0.0.1:4174");
        assert_eq!(fs::read_to_string(&state).unwrap(), next.local_target);
        assert!(manager.disable_owned().unwrap().is_some());

        fs::write(&state, "http://127.0.0.1:9999").unwrap();
        record.tailscale_serve_target = Some(old.local_target);
        crate::hub::HubRuntimePaths::new(&hub)
            .write_process_record(&record)
            .unwrap();
        assert!(
            manager
                .ensure(4175, 443)
                .unwrap_err()
                .to_string()
                .contains("already owned")
        );
        assert_eq!(fs::read_to_string(&state).unwrap(), "http://127.0.0.1:9999");
        assert_eq!(
            fs::read_to_string(calls)
                .unwrap()
                .matches("serve --https=443 off")
                .count(),
            3
        );
    }

    #[cfg(unix)]
    #[test]
    fn recorded_live_shim_is_not_reclaimed() {
        let temp = private_tempdir();
        let (binary, state, calls) = stateful_mock(temp.path());
        let hub = temp.path().join("hub");
        let manager = TailscaleServeManager::with_executable(&hub, &binary);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let record: super::super::HubProcessRecord = serde_json::from_value(serde_json::json!({
            "pid": 999999, "bind": "127.0.0.1", "port": 4173, "version": "test", "started_at": "test",
            "tailscale_serve_port": 443, "tailscale_serve_target": target
        })).unwrap();
        crate::hub::HubRuntimePaths::new(&hub)
            .write_process_record(&record)
            .unwrap();
        fs::write(&state, &target).unwrap();
        let error = manager.ensure(4174, 443).unwrap_err().to_string();

        assert!(manager.disable_owned().unwrap().is_none());
        assert_eq!(fs::read_to_string(&state).unwrap(), target);
        assert!(
            !fs::read_to_string(calls)
                .unwrap()
                .contains("serve --https=443 off")
        );
    }

    /// Replays a hub stop while Tailscale reported no Serve config: the stop
    /// drops the receipt, then `tailscale up` brings the old shim mapping back.
    #[cfg(unix)]
    fn shim_orphaned_by_stopped_teardown(
        temp: &Path,
        shim_port: u16,
    ) -> (TailscaleServeManager, PathBuf, PathBuf, String) {
        let (binary, state, calls) = stateful_mock(temp);
        let manager = TailscaleServeManager::with_executable(temp.join("hub"), &binary);
        let target = manager.ensure(shim_port, 443).unwrap().local_target;
        let parked = temp.join("serve-state-while-stopped");
        fs::rename(&state, &parked).unwrap();
        assert!(manager.disable_owned().unwrap().is_none());
        fs::rename(&parked, &state).unwrap();
        assert!(manager.owned_receipt().unwrap().is_none());
        (manager, state, calls, target)
    }

    #[cfg(unix)]
    fn dead_loopback_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[cfg(unix)]
    #[test]
    fn own_dead_shim_left_by_stopped_teardown_is_replaced() {
        let temp = private_tempdir();
        let (manager, state, _calls, _old) =
            shim_orphaned_by_stopped_teardown(temp.path(), dead_loopback_port());

        let next = manager.ensure(4174, 443).unwrap();

        assert!(next.created_by_cas);
        assert_eq!(fs::read_to_string(&state).unwrap(), "http://127.0.0.1:4174");
        assert_eq!(manager.owned_receipt().unwrap().unwrap(), next);
    }

    #[cfg(unix)]
    #[test]
    fn own_live_shim_left_by_stopped_teardown_is_refused() {
        let temp = private_tempdir();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (manager, state, calls, old) = shim_orphaned_by_stopped_teardown(
            temp.path(),
            listener.local_addr().unwrap().port(),
        );

        let error = manager.ensure(4174, 443).unwrap_err().to_string();

        assert!(error.contains("already owned"), "{error}");
        assert_eq!(fs::read_to_string(&state).unwrap(), old);
        assert!(!fs::read_to_string(calls).unwrap().contains("serve --https=443 off"));
    }

    #[cfg(unix)]
    #[test]
    fn foreign_dead_route_after_stopped_teardown_is_refused() {
        let temp = private_tempdir();
        let (manager, state, calls, old) =
            shim_orphaned_by_stopped_teardown(temp.path(), dead_loopback_port());
        let foreign = std::iter::repeat_with(|| format!("http://127.0.0.1:{}", dead_loopback_port()))
            .find(|target| *target != old)
            .unwrap();
        fs::write(&state, &foreign).unwrap();

        let error = manager.ensure(4174, 443).unwrap_err().to_string();

        assert!(error.contains("already owned"), "{error}");
        assert_eq!(fs::read_to_string(&state).unwrap(), foreign);
        assert!(!fs::read_to_string(calls).unwrap().contains("serve --https=443 off"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_start_preserves_stopped_foreign_route() {
        for has_process_record in [false, true] {
            let temp = private_tempdir();
            let (binary, state, _calls) = stateful_mock(temp.path());
            let hub = temp.path().join("hub");
            let manager = TailscaleServeManager::with_executable(&hub, &binary);
            let old = manager.ensure(4173, 443).unwrap();
            let dead_port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let foreign = format!("http://127.0.0.1:{dead_port}");
            if has_process_record {
                let record: super::super::HubProcessRecord =
                    serde_json::from_value(serde_json::json!({
                        "pid": 999999, "bind": "127.0.0.1", "port": 4173,
                        "version": "test", "started_at": "test",
                        "tailscale_serve_port": 443, "tailscale_serve_target": old.local_target
                    })).unwrap();
                crate::hub::HubRuntimePaths::new(&hub)
                    .write_process_record(&record)
                    .unwrap();
            }
            fs::write(&state, &foreign).unwrap();
            // Service publication fails before Serve inspection. Its cleanup
            // must not mistake a stopped operator service for a newer hub shim.
            let script = fs::read_to_string(&binary).unwrap();
            let failing = script.replace(
                "case \"$*\" in",
                "if [ \"$*\" = 'status --json' ]; then exit 9; fi\ncase \"$*\" in",
            );
            crate::test_paths::warm_stub(&binary, &failing);
            assert!(manager.ensure(4174, 443).is_err());
            let error = manager.disable_owned().unwrap_err().to_string();

            assert_eq!(fs::read_to_string(&state).unwrap(), foreign);
            assert_eq!(manager.owned_receipt().unwrap().unwrap(), old);

            // Once Tailscale responds again, startup must preserve it too.
            crate::test_paths::warm_stub(&binary, &script);
            let error = manager.ensure(4174, 443).unwrap_err().to_string();

            assert_eq!(fs::read_to_string(&state).unwrap(), foreign);
        }
    }

    #[test]
    fn parses_only_handlers_on_requested_https_port() {
        let status = serde_json::json!({
            "Web": {
                "host.tail.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:4173"}}},
                "host.tail.ts.net:8443": {"Handlers": {"/other": {"Proxy": "http://127.0.0.1:9000"}}}
            }
        });
        assert_eq!(
            handlers_on_port(&status, 443),
            vec![("/".into(), "http://127.0.0.1:4173".into())]
        );
    }

    #[test]
    fn path_cli_is_used_when_available() {
        let path_cli = PathBuf::from("/operator/tailscale");
        let selected = select_tailscale_executable(Some(path_cli.clone()));
        assert_eq!(selected, path_cli.into_os_string());
    }

    #[test]
    fn no_cli_keeps_existing_unavailable_command() {
        assert_eq!(
            select_tailscale_executable_with_app(None, None, None),
            OsString::from("tailscale")
        );
    }

    #[test]
    fn child_command_sets_term_only_when_missing() {
        let command = tailscale_command_with_term(OsStr::new("tailscale"), None);
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new("TERM"))
                .unwrap()
                .1,
            Some(OsStr::new("dumb"))
        );
        let command = tailscale_command_with_term(
            OsStr::new("tailscale"),
            Some(OsString::from("xterm-256color")),
        );
        assert!(command.get_envs().all(|(key, _)| key != OsStr::new("TERM")));
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("TAILSCALE_SOCKET", "/operator/selected.socket");
        let command = tailscale_command(OsStr::new("tailscale"));
        assert_eq!(command.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--socket=/operator/selected.socket")]);
    }

    #[test]
    fn homebrew_cli_precedes_app_bundle_when_path_has_no_cli() {
        let brew = PathBuf::from("/opt/homebrew/bin/tailscale");
        let app = PathBuf::from(MACOS_TAILSCALE_APP_CLI);
        assert_eq!(
            select_tailscale_executable_with_app(None, Some(brew.clone()), Some(app)),
            brew.into_os_string()
        );
    }

    #[test]
    fn macos_app_cli_is_used_when_path_cli_is_missing() {
        let app_cli = PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        assert_eq!(
            select_tailscale_executable_with_app(None, None, Some(app_cli.clone())),
            app_cli.into_os_string()
        );
    }

    #[test]
    fn path_cli_wins_over_macos_app_cli() {
        let path_cli = PathBuf::from("/opt/homebrew/bin/tailscale");
        let other_cli = PathBuf::from("/usr/local/bin/tailscale");
        let app_cli = PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        assert_eq!(
            select_tailscale_executable_with_app(
                Some(path_cli.clone()),
                Some(other_cli),
                Some(app_cli)
            ),
            path_cli.into_os_string()
        );
    }

    #[test]
    fn absent_tailscale_has_clear_sanitized_refusal() {
        let temp = private_tempdir();
        let manager = TailscaleServeManager::with_executable(
            temp.path().join("hub"),
            temp.path().join("definitely-not-installed"),
        );
        let error = manager.ensure(4173, 443).unwrap_err().to_string();

        assert!(!error.contains(temp.path().to_string_lossy().as_ref()));
    }

    #[cfg(unix)]
    #[test]
    fn gui_launcher_output_has_actionable_cli_error() {
        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        crate::test_paths::warm_stub(&binary,
            "#!/bin/sh\nprintf '%s' 'The Tailscale GUI failed to start: private details'\n");
        let manager = TailscaleServeManager::with_executable(temp.path().join("hub"), &binary);
        let error = manager.ensure(4173, 443).unwrap_err().to_string();
        assert!(error.contains("GUI") && error.contains("TAILSCALE_BE_CLI"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn mocked_binary_proves_idempotent_setup_and_owned_teardown() {

        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        let calls = temp.path().join("calls");
        let state = temp.path().join("serve-state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'status --json') printf '%s' '{{\"Self\":{{\"DNSName\":\"node.tail.ts.net.\"}}}}' ;;\n'serve status --json') if [ -f '{}' ]; then printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:4173\"}}}}}}}}}}'; else printf '%s' '{{}}'; fi ;;\n'serve --bg --yes --https=443 http://127.0.0.1:4173') touch '{}' ;;\n'serve --https=443 off') rm -f '{}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display(),
            state.display(),
            state.display(),
            state.display()
        );
        crate::test_paths::warm_stub(&binary, &script);
        let manager = TailscaleServeManager::with_executable(temp.path().join("hub"), &binary);

        let first = manager.ensure(4173, 443).unwrap();
        assert!(first.created_by_cas);
        let second = manager.ensure(4173, 443).unwrap();
        assert!(!second.created_by_cas);
        assert_eq!(first.public_url, "https://node.tail.ts.net/");
        assert!(manager.disable_owned().unwrap().is_some());
        assert!(manager.is_logged_in().unwrap());

        let calls = fs::read_to_string(calls).unwrap();
        assert_eq!(calls.matches("serve --bg").count(), 1);
        assert_eq!(calls.matches("serve --https=443 off").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn legacy_v2_60_receipt_is_owned_and_tears_down_with_current_code() {

        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        let calls = temp.path().join("calls");
        let state = temp.path().join("serve-state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'serve status --json') if [ -f '{}' ]; then printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:4173\"}}}}}}}}}}'; else printf '%s' '{{}}'; fi ;;\n'serve --https=443 off') rm -f '{}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display(),
            state.display(),
            state.display(),
        );
        crate::test_paths::warm_stub(&binary, &script);
        fs::write(&state, "owned").unwrap();

        let hub = temp.path().join("hub");
        crate::hub::ensure_private_dir(&hub).unwrap();
        fs::write(
            hub.join(RECEIPT_FILE),
            include_str!("fixtures/tailscale-serve-v2.60.0.json"),
        )
        .unwrap();
        let manager = TailscaleServeManager::with_executable(&hub, &binary);

        let legacy = manager.owned_receipt().unwrap().unwrap();
        assert!(legacy.socket.is_none(), "legacy receipts use the CLI default socket");
        assert!(legacy.executable.is_empty(), "legacy CLI is unknown");
        assert_eq!(
            serde_json::to_value(&legacy).unwrap()["executable"],
            "",
            "current serialization preserves the explicit legacy default"
        );

        assert_eq!(manager.disable_owned().unwrap(), Some(legacy));
        assert!(!hub.join(RECEIPT_FILE).exists());
        assert!(!state.exists());
        assert!(
            fs::read_to_string(calls)
                .unwrap()
                .contains("serve --https=443 off")
        );

        let teardown: TailscaleTeardownReceipt =
            serde_json::from_slice(&fs::read(hub.join(TEARDOWN_RECEIPT_FILE)).unwrap()).unwrap();
        assert_eq!(teardown.local_target, "http://127.0.0.1:4173");
        assert_eq!(teardown.https_port, 443);
        assert!(teardown.status_after.as_object().unwrap().is_empty());
        assert_eq!(
            serde_json::to_value(&teardown).unwrap()["executable"],
            Value::Null,
            "teardown receipts retain their v2.60.0 shape"
        );
    }

    #[test]
    fn legacy_v2_60_teardown_receipt_shape_still_parses() {
        let receipt: TailscaleTeardownReceipt = serde_json::from_str(include_str!(
            "fixtures/tailscale-serve-teardown-v2.60.0.json"
        ))
        .unwrap();
        assert!(receipt.socket.is_none(), "legacy teardown uses the CLI default socket");
        assert_eq!(receipt.local_target, "http://127.0.0.1:4173");
        assert_eq!(receipt.https_port, 443);
        assert!(receipt.status_after.as_object().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn mocked_binary_refuses_unrelated_mapping_without_mutation() {

        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        let calls = temp.path().join("calls");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'status --json') printf '%s' '{{\"Self\":{{\"DNSName\":\"node.tail.ts.net.\"}}}}' ;;\n'serve status --json') printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:9999\"}}}}}}}}}}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display()
        );
        crate::test_paths::warm_stub(&binary, &script);
        let manager = TailscaleServeManager::with_executable(temp.path().join("hub"), &binary);

        let error = manager.ensure(4173, 443).unwrap_err().to_string();

        assert!(!fs::read_to_string(calls).unwrap().contains("serve --bg"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_post_creation_verification_rolls_back_without_receipt() {

        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        let calls = temp.path().join("calls");
        let count = temp.path().join("status-count");
        let state = temp.path().join("serve-state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'status --json') printf '%s' '{{\"Self\":{{\"DNSName\":\"node.tail.ts.net.\"}}}}' ;;\n'serve status --json') n=0; [ -f '{}' ] && n=$(/bin/cat '{}'); n=$((n+1)); printf '%s' \"$n\" > '{}'; case \"$n\" in 1|2|4) printf '%s' '{{}}' ;; 3) printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:4173\"}}}}}}}}}}' ;; esac ;;\n'serve --bg --yes --https=443 http://127.0.0.1:4173') touch '{}' ;;\n'serve --https=443 off') rm -f '{}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display(),
            count.display(),
            count.display(),
            count.display(),
            state.display(),
            state.display(),
        );
        crate::test_paths::warm_stub(&binary, &script);
        let hub = temp.path().join("hub");
        let manager = TailscaleServeManager::with_executable(&hub, &binary);

        let error = manager.ensure(4173, 443).unwrap_err().to_string();

        let calls = fs::read_to_string(calls).unwrap();
        assert_eq!(calls.matches("serve --bg").count(), 1);
        assert_eq!(calls.matches("serve --https=443 off").count(), 1);
        assert!(!state.exists());
        assert!(!hub.join(RECEIPT_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn owned_teardown_refuses_externally_altered_mapping_and_keeps_receipt() {

        let temp = private_tempdir();
        let binary = temp.path().join("tailscale");
        let calls = temp.path().join("calls");
        let state = temp.path().join("serve-state");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n'status --json') printf '%s' '{{\"Self\":{{\"DNSName\":\"node.tail.ts.net.\"}}}}' ;;\n'serve status --json') if [ -f '{}' ]; then if grep -q 9999 '{}'; then printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://192.0.2.1:9999\"}}}}}}}}}}'; else printf '%s' '{{\"Web\":{{\"node.tail.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:4173\"}}}}}}}}}}'; fi; else printf '%s' '{{}}'; fi ;;\n'serve --bg --yes --https=443 http://127.0.0.1:4173') printf '%s' 4173 > '{}' ;;\n'serve --https=443 off') rm -f '{}' ;;\n*) exit 9 ;;\nesac\n",
            calls.display(),
            state.display(),
            state.display(),
            state.display(),
            state.display(),
        );
        crate::test_paths::warm_stub(&binary, &script);
        let hub = temp.path().join("hub");
        let manager = TailscaleServeManager::with_executable(&hub, &binary);

        assert!(manager.ensure(4173, 443).unwrap().created_by_cas);
        fs::write(&state, "9999").unwrap();
        assert_eq!(
            handlers_on_port(&manager.serve_status().unwrap(), 443),
            vec![("/".into(), "http://192.0.2.1:9999".into())],
            "the mock must expose the external mapping before teardown checks it"
        );
        let error = manager.disable_owned().unwrap_err().to_string();

        assert!(hub.join(RECEIPT_FILE).exists());
        fs::remove_file(&state).unwrap();
        assert!(manager.disable_owned().unwrap().is_none());
        assert!(!hub.join(RECEIPT_FILE).exists());
        assert!(
            !fs::read_to_string(calls)
                .unwrap()
                .contains("serve --https=443 off")
        );
    }
}
