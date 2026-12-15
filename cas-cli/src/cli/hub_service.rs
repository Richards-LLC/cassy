//! User-level persistence for the Commander hub.
//!
//! This module deliberately supervises the existing `cas hub serve` entry
//! point. The hub itself retains ownership of `process.json`, `hub.lock`,
//! identity, auth state, and Tailscale Serve receipts; a unit/plist contains
//! only an absolute executable path and non-secret listener arguments.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::{Cli, hub::HubServiceCommands};
use crate::hub::{
    DEFAULT_HUB_PORT, HubLockHolder, HubLockOwner, HubProcessRecord, HubRuntimePaths,
};

use crate::hub::observation::{LAUNCHD_LABEL, LAUNCHD_TEST_LABEL_ENV, launchd_label};
const LAUNCHD_TEST_PORT_ENV: &str = "CAS_HUB_SERVICE_PORT";
const LAUNCHD_CLI_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin";
const SYSTEMD_UNIT: &str = "cas-hub.service";
const SYSTEMCTL_PATH_ENV: &str = "CAS_HUB_SYSTEMCTL";
const LAUNCHCTL_PATH_ENV: &str = "CAS_HUB_LAUNCHCTL";
const MANAGER_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const MANAGER_TIMEOUT_WARNING: &str =
    "service manager unknown (timed out). Retry: cas hub status";
pub(super) const MANAGER_UNAVAILABLE_WARNING: &str =
    "service manager unknown (unavailable). Retry: cas hub status";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManagerProbe {
    Observed(bool),
    TimedOut,
    Unavailable,
}

impl ManagerProbe {
    fn observed(self) -> Option<bool> {
        match self {
            Self::Observed(active) => Some(active),
            Self::TimedOut | Self::Unavailable => None,
        }
    }

    fn warning(self) -> Option<&'static str> {
        match self {
            Self::Observed(_) => None,
            Self::TimedOut => Some(MANAGER_TIMEOUT_WARNING),
            Self::Unavailable => Some(MANAGER_UNAVAILABLE_WARNING),
        }
    }

    fn require_observed(self) -> Result<bool> {
        self.observed().ok_or_else(|| {
            anyhow::anyhow!(
                "{}; refusing to change hub service ownership",
                self.warning().unwrap_or(MANAGER_UNAVAILABLE_WARNING)
            )
        })
    }
}
/// Signals that systemd classes as a clean exit, and so never restarts under
/// `Restart=on-failure`, but that are never a deliberate stop of the hub.
/// SIGTERM is left out on purpose: `systemctl stop` and `cas hub stop` both
/// deliver it and both mean "stay stopped". A hub killed by SIGPIPE on
/// soundwave (2026-09-26) sat dead for hours because of this gap (cas-621ec).
const SYSTEMD_FORCE_RESTART_SIGNALS: &str = "SIGHUP SIGINT SIGPIPE";
/// Open-file limit for the supervised hub. launchd's default soft limit of
/// 256 let Commander bursts exhaust it (EMFILE on accept, cas-6cc6).
const HUB_FILE_LIMIT: u64 = 8192;
// Both findings below point at `cas hub restart`: it stops a detached hub if
// one is running and (re)starts the installed service.
pub(crate) const INACTIVE_DETACHED_HUB_WARNING: &str = "service installed but inactive, detached hub running without restart supervision. Fix: run `cas hub restart` to hand the hub back to the service";
pub(crate) const INACTIVE_SERVICE_NO_HUB_ERROR: &str = "service installed but inactive, and no hub is running. Fix: run `cas hub restart` to start the hub under the service";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServicePlatform {
    Launchd,
    Systemd,
    ManualLinux,
    Unsupported,
}

#[derive(Debug, Serialize)]
struct ServiceReport {
    platform: &'static str,
    supervision: &'static str,
    installed: bool,
    enabled: Option<bool>,
    active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manager_warning: Option<&'static str>,
    unit_path: Option<String>,
    log_path: Option<String>,
    hub_running: bool,
    hub_state: &'static str,
    launch_readiness: Vec<LaunchReadiness>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct LaunchReadiness {
    cli: &'static str,
    profile: String,
    ready: bool,
    detail: String,
    #[serde(skip)]
    summary: String,
    #[serde(skip)]
    profile_path: Option<PathBuf>,
    #[serde(skip)]
    repair: Option<String>,
    #[serde(skip)]
    cause: Option<String>,
}

impl ServiceReport {
    fn after_start(mut self) -> Self {
        if !self.hub_running {
            self.hub_state = "starting";
        }
        self
    }
}

fn launch_readiness() -> Vec<LaunchReadiness> {
    use cas_mux::SupervisorCli;
    crate::hub::launch_env::readiness()
        .into_iter()
        .map(|(cli, result)| {
            let provider = match cli {
                "claude" => SupervisorCli::Claude,
                "codex" => SupervisorCli::Codex,
                _ => SupervisorCli::Grok,
            };
            let profile = crate::hub::launch_env::default_profile_name(provider)
                .unwrap_or_else(|_| "unknown".into());
            match result {
                Ok(path) => LaunchReadiness {
                    cli,
                    profile,
                    ready: true,
                    detail: path.display().to_string(),
                    summary: String::new(),
                    profile_path: None,
                    repair: None,
                    cause: None,
                },
                Err(error) => {
                    use crate::hub::launch_env::LaunchError;
                    let detail = error.to_string();
                    let (summary, profile_path, repair, cause) = match error {
                        LaunchError::MissingBinary { cli } => (
                            "CLI missing".to_owned(),
                            None,
                            Some(install_cli_command(cli).to_owned()),
                            None,
                        ),
                        LaunchError::ProfileMissing { cli, path } => (
                            "profile missing".to_owned(),
                            Some(path),
                            Some(format!("cas {cli} login {profile}")),
                            None,
                        ),
                        LaunchError::NotLoggedIn { cli, profile } => (
                            "profile not logged in".to_owned(),
                            None,
                            Some(format!("cas {cli} login {profile}")),
                            None,
                        ),
                        LaunchError::IncompatibleBinary { minimum_version, detail } => (
                            "version too old".to_owned(),
                            None,
                            Some(format!("update Claude Code (≥ {minimum_version})")),
                            Some(detail),
                        ),
                        LaunchError::UnprobeableBinary { detail } => (
                            "version check failed".to_owned(),
                            None,
                            Some("repair Claude Code installation".to_owned()),
                            Some(detail),
                        ),
                        LaunchError::ProbeFailed { detail, .. } =>
                            ("launch check failed".to_owned(), None, None, Some(detail)),
                    };
                    LaunchReadiness {
                        cli,
                        profile,
                        ready: false,
                        detail,
                        summary,
                        profile_path,
                        repair,
                        cause,
                    }
                }
            }
        })
        .collect()
}

fn install_cli_command(cli: &str) -> &'static str {
    match cli {
        "claude" => "npm install -g @anthropic-ai/claude-code",
        "codex" => "npm install -g @openai/codex",
        "grok" => "curl -fsSL https://x.ai/cli/install.sh | bash",
        _ => "Install the CLI and add it to PATH",
    }
}

fn readiness_path(path: &Path, full: bool, width: usize) -> (String, bool) {
    let display = if full {
        path.display().to_string()
    } else {
        crate::cli::update::findings::home_relative(path)
    };
    let available = width.saturating_sub("    path: ".len()).max(1);
    if full || display_cells(&display) <= available {
        return (display, false);
    }

    let ellipsis = if crate::ui::components::formatter::locale_is_utf8() {
        "…"
    } else {
        "..."
    };
    let suffix = trailing_path_cells(&display, available.saturating_sub(display_cells(ellipsis) + 1));
    (format!("{ellipsis}/{suffix}"), true)
}

fn display_cells(value: &str) -> usize {
    value
        .chars()
        .map(|character| if character.is_ascii() { 1 } else { 2 })
        .sum()
}

fn fit_cause(cause: &str, width: usize) -> String {
    let mut result = String::new();
    for character in cause.chars() {
        if display_cells(&result) + display_cells(&character.to_string()) > width.saturating_sub(1) {
            result.push('…');
            return result;
        }
        result.push(character);
    }
    result
}

fn trailing_path_cells(value: &str, limit: usize) -> String {
    let mut suffix = Vec::new();
    let mut cells = 0;
    for character in value.chars().rev() {
        let width = if character.is_ascii() { 1 } else { 2 };
        if cells + width > limit {
            break;
        }
        cells += width;
        suffix.push(character);
    }
    suffix.reverse();
    suffix.into_iter().collect::<String>().trim_start_matches('/').to_owned()
}

fn capture_launch_profiles(cli: &Cli) -> Result<()> {
    use cas_mux::SupervisorCli;
    let home = home_dir()?;
    let root = crate::store::known_repos::host_cas_dir();
    let mut config = crate::config::Config::load(&root)?;
    let profiles = config
        .hub
        .get_or_insert_with(Default::default)
        .launch_profiles
        .get_or_insert_with(Default::default);
    let mut recorded = Vec::new();
    for (cli, key, slot) in [
        (
            SupervisorCli::Claude,
            "CLAUDE_CONFIG_DIR",
            &mut profiles.claude,
        ),
        (SupervisorCli::Codex, "CODEX_HOME", &mut profiles.codex),
    ] {
        if slot.is_some() {
            continue;
        }
        if let Some(dir) = std::env::var_os(key) {
            if let Some(name) = crate::hub::launch_env::captured_profile(
                slot.as_deref(),
                cli,
                &home,
                Path::new(&dir),
            ) {
                recorded.push(format!("Hub launch profile recorded: {key} → {name}"));
                *slot = Some(name);
            }
        }
    }
    if !recorded.is_empty() {
        config.save(&root)?;
        if !cli.json {
            for line in recorded {
                eprintln!("{line}");
            }
        }
    }
    Ok(())
}

fn capture_launch_profiles_warning(result: Result<()>) -> Option<String> {
    result
        .err()
        .map(|error| format!("Hub launch profile not recorded: {error:#}"))
}

/// Profile capture never writes to stdout: `cas update --json` reserves it for JSON.
fn capture_launch_profiles_best_effort(cli: &Cli) {
    if let Some(warning) = capture_launch_profiles_warning(capture_launch_profiles(cli)) {
        tracing::warn!("{warning}");
        eprintln!("{warning}");
    }
}

pub(super) fn manage_service(
    command: &HubServiceCommands,
    cli: &Cli,
    tailscale_serve: bool,
    tailscale_port: u16,
) -> Result<()> {
    let platform = native_platform();
    match command {
        HubServiceCommands::Install(args) => {
            install(platform, cli, tailscale_serve, tailscale_port, args.dry_run)
        }
        HubServiceCommands::Status => status(platform, cli, false),
        HubServiceCommands::Uninstall => uninstall(platform, cli),
    }
}

fn native_platform() -> ServicePlatform {
    #[cfg(target_os = "macos")]
    {
        ServicePlatform::Launchd
    }
    #[cfg(target_os = "linux")]
    {
        match probe_manager("systemctl", ["--user", "--version"]) {
            // A timeout is not evidence that systemd is absent. Diagnostic
            // callers must retain the unknown outcome of the actual probe.
            ManagerProbe::Observed(true) | ManagerProbe::TimedOut => ServicePlatform::Systemd,
            ManagerProbe::Observed(false) | ManagerProbe::Unavailable => {
                ServicePlatform::ManualLinux
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        ServicePlatform::Unsupported
    }
}

fn install(
    platform: ServicePlatform,
    cli: &Cli,
    tailscale_serve: bool,
    tailscale_port: u16,
    dry_run: bool,
) -> Result<()> {
    let paths = HubRuntimePaths::default_for_user()?;
    if !dry_run {
        capture_launch_profiles_best_effort(cli);
    }
    match platform {
        ServicePlatform::Launchd => {
            let path = launchd_path()?;
            let binary = service_binary(dry_run)?;
            let definition =
                launchd_plist(&binary, &paths.log_path(), tailscale_serve, tailscale_port);
            if dry_run {
                return print_dry_run(
                    cli,
                    platform,
                    &path,
                    &definition,
                    &launchd_preview_actions(&path),
                );
            }
            crate::hub::ensure_private_dir(paths.root())?;
            write_service_file(&path, &definition)?;
            let domain = launchd_domain()?;
            // bootstrap is idempotent only after the previous service has been
            // removed from the bootstrap namespace.
            let _ = Command::new("launchctl")
                .args(launchd_bootout_args(&domain, &path))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            launchd_load(&domain, &path)?;
            status(platform, cli, true)
        }
        ServicePlatform::Systemd => {
            let path = systemd_path()?;
            let binary = service_binary(dry_run)?;
            let definition = systemd_unit(&binary, tailscale_serve, tailscale_port);
            if dry_run {
                return print_dry_run(
                    cli,
                    platform,
                    &path,
                    &definition,
                    &systemd_preview_actions(),
                );
            }
            crate::hub::ensure_private_dir(paths.root())?;
            write_service_file(&path, &definition)?;
            // A user service only survives logout/reboot when lingering is
            // enabled. Do this before activation so a partial install never
            // advertises reboot persistence that it does not have.
            let user = current_user()?;
            run_manager("loginctl", ["enable-linger", &user], None)?;
            run_manager("systemctl", ["--user", "daemon-reload"], None)?;
            run_manager(
                "systemctl",
                ["--user", "enable", "--now", SYSTEMD_UNIT],
                None,
            )?;
            status(platform, cli, true)
        }
        ServicePlatform::ManualLinux => print_report(
            cli,
            report(
                ServicePlatform::ManualLinux,
                false,
                None,
                None,
                Some(manual_linux_instructions()),
            )?,
        ),
        ServicePlatform::Unsupported => {
            anyhow::bail!("hub service management is supported on macOS and Linux only")
        }
    }
}

/// Restart a hub that is owned by a user-level service manager without racing
/// its KeepAlive/restart policy. Returns `true` when the manager handled the
/// restart, leaving normal stop/start lifecycle code for manually launched
/// hubs.
pub(super) fn restart_supervised(
    cli: &Cli,
    tailscale_serve: bool,
    tailscale_port: u16,
) -> Result<bool> {
    match native_platform() {
        ServicePlatform::Launchd => {
            let path = launchd_path()?;
            if !path.is_file() {
                return Ok(false);
            }
            let domain = launchd_domain()?;
            let active = probe_manager(
                "launchctl",
                ["print", &format!("{domain}/{}", launchd_label())],
            )
            .require_observed()?;
            capture_launch_profiles_best_effort(cli);
            let definition = fs::read_to_string(&path)?;
            let rewritten =
                rewrite_launchd_publication_flags(&definition, tailscale_serve, tailscale_port)?;
            let paths = HubRuntimePaths::default_for_user()?;
            stop_detached_hub_if_present(cli, &paths, active)?;
            let previous_pid = paths.read_process_record().ok().map(|record| record.pid);
            // update may already have rewritten the file. Always reload the
            // job so launchd cannot keep cached ProgramArguments from before it.
            if active {
                run_manager_vec("launchctl", &launchd_bootout_args(&domain, &path))?;
            }
            if rewritten != definition {
                write_service_file(&path, &rewritten)?;
            }
            launchd_load(&domain, &path)?;
            wait_for_supervised_hub(previous_pid, tailscale_serve)?;
            Ok(true)
        }
        ServicePlatform::Systemd => {
            let path = systemd_path()?;
            if !path.is_file() {
                return Ok(false);
            }
            let active = probe_manager(
                "systemctl",
                ["--user", "is-active", "--quiet", SYSTEMD_UNIT],
            )
            .require_observed()?;
            capture_launch_profiles_best_effort(cli);
            repair_systemd_publication_flags(&path, tailscale_serve, tailscale_port)?;
            refresh_systemd_unit(&path)?;
            let paths = HubRuntimePaths::default_for_user()?;
            stop_detached_hub_if_present(cli, &paths, active)?;
            let previous_pid = paths.read_process_record().ok().map(|record| record.pid);
            run_manager("systemctl", ["--user", "restart", SYSTEMD_UNIT], None)?;
            wait_for_supervised_hub(previous_pid, tailscale_serve)?;
            Ok(true)
        }
        ServicePlatform::ManualLinux => {
            if systemd_path()?.is_file() {
                anyhow::bail!(
                    "cas hub service is installed but the systemd user manager is unavailable; refusing to launch a detached hub"
                );
            }
            Ok(false)
        }
        ServicePlatform::Unsupported => Ok(false),
    }
}

fn stop_detached_hub_if_present(
    cli: &Cli,
    paths: &HubRuntimePaths,
    manager_active: bool,
) -> Result<()> {
    let holders = paths.lock_holders();
    if holders.is_empty() {
        if let Ok(record) = paths.read_process_record()
            && (!manager_active || record.launched_by.as_deref() != Some("service"))
            && super::hub::record_is_live(&record)
        {
            super::hub::stop_for_service(cli, false)?;
        }
        if !manager_active {
            ensure!(
                std::net::TcpListener::bind(("127.0.0.1", service_port())).is_ok(),
                "hub service port {} is occupied after detached hub takeover; refusing to bootstrap a KeepAlive service. Run `cas hub status --json`, then `cas hub stop --force` and retry `cas hub restart`",
                service_port()
            );
        }
        return Ok(());
    }
    let record = paths.read_process_record().ok();
    let record_live = record.as_ref().is_some_and(super::hub::record_is_live);
    let decision = if holders.len() == 1 {
        detached_hub_takeover(record.as_ref(), &holders[0], manager_active)
    } else {
        DetachedTakeover::Refuse
    };
    match decision {
        DetachedTakeover::Stop => {
            super::hub::stop_for_service(cli, !record_live)?;
            ensure!(
                paths.lock_holders().is_empty(),
                "detached hub still holds the hub lock; refusing to start a supervised hub"
            );
        }
        DetachedTakeover::Refuse => anyhow::bail!(
            "cannot transfer hub ownership to the service; lock holders: {}. Run `cas hub status --json` to inspect them, then `cas hub stop --force` and retry `cas hub restart`",
            describe_holders(&holders)
        ),
        DetachedTakeover::None => {}
    }
    Ok(())
}

fn rewrite_launchd_publication_flags(
    definition: &str,
    enabled: bool,
    tailscale_port: u16,
) -> Result<String> {
    let key = "<key>ProgramArguments</key>";
    let key_start = definition
        .find(key)
        .context("launchd plist has no ProgramArguments")?;
    let array_start = definition[key_start + key.len()..]
        .find("<array>")
        .map(|offset| key_start + key.len() + offset + "<array>".len())
        .context("launchd plist has no ProgramArguments array")?;
    let array_end = definition[array_start..]
        .find("</array>")
        .map(|offset| array_start + offset)
        .context("launchd plist has an unclosed ProgramArguments array")?;
    let mut args = Vec::new();
    let mut remaining = definition[array_start..array_end].trim();
    while !remaining.is_empty() {
        let content = remaining
            .strip_prefix("<string>")
            .context("launchd ProgramArguments contains a non-string element")?;
        let end = content
            .find("</string>")
            .context("unclosed launchd argument")?;
        args.push(quick_xml::escape::unescape(&content[..end])?.into_owned());
        remaining = content[end + "</string>".len()..].trim_start();
    }
    ensure!(
        args.first()
            .is_some_and(|binary| Path::new(binary).is_absolute()),
        "launchd ProgramArguments must start with an absolute binary path"
    );
    let mut rewritten_args = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--tailscale-serve" || arg == "--no-tailscale-serve" {
            continue;
        }
        if arg == "--tailscale-serve-port" {
            ensure!(
                iter.next().is_some(),
                "launchd plist has a missing Tailscale port"
            );
            continue;
        }
        rewritten_args.push(arg);
    }
    if enabled {
        rewritten_args.extend([
            "--tailscale-serve".to_owned(),
            "--tailscale-serve-port".to_owned(),
            tailscale_port.to_string(),
        ]);
    } else {
        rewritten_args.push("--no-tailscale-serve".to_owned());
    }
    let array = rewritten_args
        .iter()
        .map(|arg| format!("\n    <string>{}</string>", xml_escape(arg)))
        .collect::<String>();
    let rewritten = format!(
        "{}{}\n  {}",
        &definition[..array_start],
        array,
        &definition[array_end..]
    );
    ensure_launchd_file_limits(&ensure_launchd_cli_environment(&rewritten)?)
}

fn launchd_tailscale_environment() -> [(&'static str, Option<std::ffi::OsString>); 3] {
    [
        ("TAILSCALE_BE_CLI", Some("1".into())),
        ("TAILSCALE", std::env::var_os("TAILSCALE").filter(|value| !value.is_empty())),
        ("TAILSCALE_SOCKET", std::env::var_os("TAILSCALE_SOCKET")),
    ]
}

fn ensure_launchd_cli_environment(definition: &str) -> Result<String> {
    if let Some(key_start) = definition.find("<key>EnvironmentVariables</key>") {
        let after_key = key_start + "<key>EnvironmentVariables</key>".len();
        let value_start = definition.len() - definition[after_key..].trim_start().len();
        if definition[value_start..].starts_with("<dict/>") {
            return ensure_launchd_cli_environment(&format!(
                "{}<dict>\n    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n    <key>TERM</key>\n    <string>dumb</string>\n  </dict>{}",
                &definition[..value_start],
                &definition[value_start + "<dict/>".len()..]
            ));
        }
        ensure!(
            definition[value_start..].starts_with("<dict>"),
            "launchd EnvironmentVariables has no dict"
        );
        let dict_start = value_start + "<dict>".len();
        let dict_end = definition[dict_start..]
            .find("</dict>")
            .map(|offset| dict_start + offset)
            .context("launchd EnvironmentVariables has an unclosed dict")?;
        let has_path = definition[dict_start..dict_end].contains("<key>PATH</key>");
        let has_term = definition[dict_start..dict_end].contains("<key>TERM</key>");
        let insert_at = definition[..dict_end]
            .rfind('\n')
            .map_or(dict_end, |newline| newline + 1);
        let mut additions = String::new();
        if !has_path {
            additions.push_str(&format!(
                "    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n"
            ));
        }
        if !has_term {
            additions.push_str("    <key>TERM</key>\n    <string>dumb</string>\n");
        }
        for (key, value) in launchd_tailscale_environment() {
            let Some(value) = value else { continue };
            let escaped = xml_escape(&value.to_string_lossy());
            let key_tag = format!("<key>{key}</key>");
            if let Some(offset) = definition[dict_start..dict_end].find(&key_tag) {
                let after_key = dict_start + offset + key_tag.len();
                let string_start = definition.len() - definition[after_key..].trim_start().len();
                let value_start = string_start + "<string>".len();
                ensure!(definition[string_start..].starts_with("<string>"),
                    "launchd {key} must be a string");
                let value_end = definition[value_start..dict_end].find("</string>")
                    .map(|offset| value_start + offset).context("unclosed launchd environment string")?;
                if definition[value_start..value_end] != escaped {
                    let mut updated = definition.to_owned();
                    updated.replace_range(value_start..value_end, &escaped);
                    return ensure_launchd_cli_environment(&updated);
                }
            } else {
                additions.push_str(&format!("    <key>{key}</key>\n    <string>{escaped}</string>\n"));
            }
        }
        if additions.is_empty() {
            return Ok(definition.to_owned());
        }
        return Ok(format!(
            "{}{}{}",
            &definition[..insert_at],
            additions,
            &definition[insert_at..]
        ));
    }
    ensure!(
        definition.contains("  <key>StandardOutPath</key>"),
        "launchd plist has no StandardOutPath after ProgramArguments"
    );
    ensure_launchd_cli_environment(&definition.replacen(
        "  <key>StandardOutPath</key>",
        &format!(
            "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n    <key>TERM</key>\n    <string>dumb</string>\n  </dict>\n  <key>StandardOutPath</key>"
        ),
        1,
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum DetachedTakeover {
    None,
    Stop,
    Refuse,
}

fn detached_hub_takeover(
    record: Option<&HubProcessRecord>,
    holder: &HubLockHolder,
    manager_active: bool,
) -> DetachedTakeover {
    let matching_record = record.filter(|record| record.pid == holder.pid);
    let recognized_command = holder.command.as_deref().is_some_and(|command| {
        command.contains("cas hub serve") || command.contains("/cas hub serve")
    });
    if matching_record.is_some_and(|record| record.launched_by.as_deref() == Some("service"))
        && manager_active
    {
        return DetachedTakeover::None;
    }
    if matching_record.is_none() && !recognized_command {
        return DetachedTakeover::Refuse;
    }
    DetachedTakeover::Stop
}

fn describe_holders(holders: &[HubLockHolder]) -> String {
    holders
        .iter()
        .map(|holder| {
            format!(
                "pid {} (phase {}, age {}, command {})",
                holder.pid,
                holder.phase.as_deref().unwrap_or("unknown"),
                holder.age_label(),
                holder.command.as_deref().unwrap_or("unknown")
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Preserve quoted tokens verbatim: decoding/re-escaping would also change
/// systemd specifiers, environment expansions and quoted executable paths.
fn systemd_argument_tokens(command: &str) -> Result<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut escaped = false;
    for (offset, byte) in command.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if byte.is_ascii_whitespace() && quote.is_none() {
            if let Some(start) = start.take() {
                tokens.push(&command[start..offset]);
            }
            continue;
        }
        start.get_or_insert(offset);
        if byte == b'\\' {
            escaped = true;
        } else if Some(byte) == quote {
            quote = None;
        } else if quote.is_none() && matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
        }
    }
    ensure!(
        quote.is_none() && !escaped,
        "hub service ExecStart has an incomplete quote or escape"
    );
    if let Some(start) = start {
        tokens.push(&command[start..]);
    }
    Ok(tokens)
}

/// Amend only publication arguments; preserve the executable, listener,
/// environment and operator unit customizations, including quoted values.
fn rewrite_systemd_publication_flags(
    definition: &str,
    enabled: bool,
    tailscale_port: u16,
) -> Result<String> {
    let mut found = false;
    let mut lines = Vec::new();
    for line in definition.lines() {
        let Some(command) = line.strip_prefix("ExecStart=") else {
            lines.push(line.to_owned());
            continue;
        };
        let mut args = Vec::new();
        let tokens = systemd_argument_tokens(command)?;
        let mut iter = tokens.into_iter();
        while let Some(arg) = iter.next() {
            if matches!(arg, "--tailscale-serve" | "--no-tailscale-serve") {
                continue;
            }
            if arg == "--tailscale-serve-port" {
                ensure!(
                    iter.next().is_some(),
                    "systemd unit has a missing Tailscale port"
                );
                continue;
            }
            args.push(arg.to_owned());
        }
        ensure!(!args.is_empty(), "systemd ExecStart is empty");
        if enabled {
            args.extend([
                "--tailscale-serve".to_owned(),
                "--tailscale-serve-port".to_owned(),
                tailscale_port.to_string(),
            ]);
        } else {
            args.push("--no-tailscale-serve".to_owned());
        }
        lines.push(format!("ExecStart={}", args.join(" ")));
        found = true;
    }
    ensure!(found, "installed hub service has no ExecStart");
    let mut rewritten = lines.join("\n");
    if definition.ends_with('\n') {
        rewritten.push('\n');
    }
    Ok(rewritten)
}

fn repair_systemd_publication_flags(
    path: &Path,
    enabled: bool,
    tailscale_port: u16,
) -> Result<bool> {
    let definition = fs::read_to_string(path)?;
    let rewritten = rewrite_systemd_publication_flags(&definition, enabled, tailscale_port)?;
    if rewritten == definition {
        return Ok(false);
    }
    write_service_file(path, &rewritten)?;
    run_manager("systemctl", ["--user", "daemon-reload"], None)?;
    Ok(true)
}

fn service_https_port(definition: &str) -> u16 {
    let normalized = definition
        .replace("<string>", " ")
        .replace("</string>", " ");
    let mut args = normalized.split_whitespace();
    while let Some(arg) = args.next() {
        if arg == "--tailscale-serve-port" {
            return args
                .next()
                .and_then(|port| port.parse().ok())
                .unwrap_or(443);
        }
    }
    443
}

/// Bring an installed unit's restart policy up to the current template
/// (cas-621ec) without touching anything else in it: binary, ports,
/// publication flags and any operator edits survive. It also adds the hub's
/// `LimitNOFILE` (cas-6cc6) and resource reservations (cas-93356) when absent.
/// Explicit operator values survive. Returns `None` when the unit already
/// carries these policies, or has no `[Service]` section to amend.
fn upgrade_systemd_restart_policy(definition: &str) -> Option<String> {
    let desired = format!("RestartForceExitStatus={SYSTEMD_FORCE_RESTART_SIGNALS}");
    let has_policy = definition.lines().any(|line| line.trim() == desired);
    // An operator's own LimitNOFILE is kept; only its absence is stale (cas-6cc6).
    let has_limit = definition
        .lines()
        .any(|line| line.trim_start().starts_with("LimitNOFILE="));
    // Older Cassy units hid stderr from journalctl. Keep operator-selected
    // destinations; only replace the exact setting our template generated.
    let legacy_stderr = "StandardError=append:%h/.cas/hub/hub.log";
    let has_legacy_stderr = definition.lines().any(|line| line.trim() == legacy_stderr);
    let missing_resources = ["CPUWeight=1000", "MemoryLow=1G"]
        .into_iter()
        .filter(|setting| {
            let key = format!("{}=", setting.split_once('=').expect("resource setting").0);
            !definition.lines().any(|line| line.trim_start().starts_with(&key))
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if has_policy && has_limit && missing_resources.is_empty() && !has_legacy_stderr {
        return None;
    }
    let mut lines = Vec::new();
    let mut inserted = has_policy;
    for line in definition.lines() {
        // Replace, rather than duplicate, a stale force-restart list.
        if !has_policy && line.trim_start().starts_with("RestartForceExitStatus=") {
            continue;
        }
        lines.push(if line.trim() == legacy_stderr {
            "StandardError=journal".to_owned()
        } else {
            line.to_owned()
        });
        if !inserted && line.trim_start().starts_with("Restart=") {
            lines.push(desired.clone());
            inserted = true;
        }
    }
    if !inserted {
        let service = lines.iter().position(|line| line.trim() == "[Service]")?;
        lines.insert(service + 1, desired.clone());
        lines.insert(service + 1, "Restart=on-failure".to_owned());
    }
    if !has_limit {
        // Before resource reservations and logs, as in the template, so
        // operator lines after RestartSec stay adjacent.
        let at = lines
            .iter()
            .position(|line| {
                ["CPUWeight=", "MemoryLow=", "StandardOutput="]
                    .iter()
                    .any(|key| line.trim_start().starts_with(*key))
            })
            .or_else(|| {
                lines
                    .iter()
                    .position(|line| line.trim() == desired)
                    .map(|index| index + 1)
            })?;
        lines.insert(at, format!("LimitNOFILE={HUB_FILE_LIMIT}"));
    }
    if !missing_resources.is_empty() {
        let at = lines
            .iter()
            .position(|line| line.trim_start().starts_with("StandardOutput="))
            .or_else(|| {
                lines.iter().position(|line| line.starts_with("LimitNOFILE=")).map(|at| at + 1)
            })?;
        lines.splice(at..at, missing_resources);
    }
    let mut upgraded = lines.join("\n");
    if definition.ends_with('\n') {
        upgraded.push('\n');
    }
    Some(upgraded)
}

/// Rewrite an installed systemd unit whose service policy predates the
/// current template. `daemon-reload` applies the new policy to the running
/// service without restarting it. Returns whether the unit changed.
fn refresh_systemd_unit(path: &Path) -> Result<bool> {
    let Some(upgraded) = upgrade_systemd_restart_policy(&fs::read_to_string(path)?) else {
        return Ok(false);
    };
    write_service_file(path, &upgraded)?;
    run_manager("systemctl", ["--user", "daemon-reload"], None)?;
    Ok(true)
}

/// Refresh publication policy even when the old process was loopback-only.
/// Return true when a manager reload/restart is needed before early verification.
pub(crate) fn refresh_installed_service(tailscale_serve: bool) -> Result<bool> {
    let platform = native_platform();
    let path = match platform {
        ServicePlatform::Launchd => launchd_path()?,
        ServicePlatform::Systemd => systemd_path()?,
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => return Ok(false),
    };
    refresh_installed_service_at(platform, &path, tailscale_serve, &std::env::current_exe()?)
}

fn refresh_installed_service_at(
    platform: ServicePlatform,
    path: &Path,
    tailscale_serve: bool,
    installed_binary: &Path,
) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let definition = fs::read_to_string(path)?;
    require_installed_service_binary(platform, &definition, installed_binary)?;
    match platform {
        ServicePlatform::Systemd => {
            let port = service_https_port(&fs::read_to_string(path)?);
            let publication_changed =
                repair_systemd_publication_flags(path, tailscale_serve, port)?;
            Ok(refresh_systemd_unit(path)? || publication_changed)
        }
        ServicePlatform::Launchd => {
            let definition = fs::read_to_string(path)?;
            let rewritten = rewrite_launchd_publication_flags(
                &definition,
                tailscale_serve,
                service_https_port(&definition),
            )?;
            if rewritten == definition {
                return Ok(false);
            }
            write_service_file(path, &rewritten)?;
            Ok(true)
        }
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => Ok(false),
    }
}

/// A hotfix pin written by `scripts/hub-pin.sh`.
#[derive(Debug, serde::Deserialize)]
struct HubPinReceipt {
    slot: PathBuf,
}

/// Move a hotfixed hub onto the release this update just installed (cas-93356).
/// Runs before the drift check, which would otherwise refuse the pinned bytes.
/// Returns true when the pin moved, so the hub must restart even at an equal
/// version: a hotfix and a release can share one. Only the exact managed path
/// with a matching receipt moves; any other symlink is still binary drift.
pub(crate) fn advance_managed_hub_pin() -> Result<bool> {
    if native_platform() != ServicePlatform::Systemd {
        return Ok(false);
    }
    let home = dirs::home_dir().context("cannot resolve home directory")?;
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("cassy");
    let installed = super::update::strip_deleted_suffix(std::env::current_exe()?);
    advance_managed_hub_pin_at(
        &home.join(".local/lib/cassy/hub/current"),
        &state,
        &installed,
    )
}

fn advance_managed_hub_pin_at(current: &Path, state: &Path, installed: &Path) -> Result<bool> {
    advance_managed_hub_pin_after_check(current, state, installed, || {})
}

/// `before_lock` is where another pin operation can finish; tests use it to do so.
fn advance_managed_hub_pin_after_check(
    current: &Path,
    state: &Path,
    installed: &Path,
    before_lock: impl FnOnce(),
) -> Result<bool> {
    let receipt_path = state.join("hub-pin.json");
    let pin_is_current = || -> Result<bool> {
        let Ok(receipt) = fs::read_to_string(&receipt_path) else {
            return Ok(false);
        };
        let receipt: HubPinReceipt =
            serde_json::from_str(&receipt).context("hub pin receipt is unreadable")?;
        Ok(fs::read_link(current).ok().as_deref() == Some(receipt.slot.as_path()))
    };
    if !pin_is_current()? {
        return Ok(false);
    }
    before_lock();
    // The same lock `hub-pin.sh` takes around activate and rollback.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("hub-pin.lock"))
        .context("open hub pin lock")?;
    fs2::FileExt::try_lock_exclusive(&lock).context("another hub pin operation is running")?;
    if !pin_is_current()? {
        return Ok(false);
    }
    let parent = current.parent().context("hub pin path has no parent")?;
    let temporary = parent.join(format!(".current.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    std::os::unix::fs::symlink(installed, &temporary).context("create hub pin link")?;
    fs::rename(&temporary, current).context("advance hub pin")?;
    fs::remove_file(&receipt_path).context("clear hub pin receipt")?;
    Ok(true)
}

/// A service restart reuses the manager's executable, not the updating CLI.
/// Refuse before rewriting or reloading anything when those executables differ.
fn require_installed_service_binary(
    platform: ServicePlatform,
    definition: &str,
    installed_binary: &Path,
) -> Result<()> {
    let configured = match platform {
        ServicePlatform::Launchd => {
            let argument = definition
                .split_once("<key>ProgramArguments</key>")
                .and_then(|(_, tail)| tail.split_once("<array>"))
                .and_then(|(_, tail)| tail.trim_start().strip_prefix("<string>"))
                .and_then(|tail| tail.split_once("</string>"))
                .map(|(binary, _)| binary)
                .context("launchd plist has no ProgramArguments[0]")?;
            PathBuf::from(quick_xml::escape::unescape(argument)?.as_ref())
        }
        ServicePlatform::Systemd => {
            let command = definition
                .lines()
                .find_map(|line| line.trim_start().strip_prefix("ExecStart="))
                .context("systemd unit has no ExecStart")?;
            let args = shell_words::split(command).context("cannot parse systemd ExecStart")?;
            PathBuf::from(args.first().context("systemd ExecStart has no binary")?)
        }
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => return Ok(()),
    };
    // Linux can run this comparison in the pre-swap image. /proc/self/exe
    // then names the old inode as "<install path> (deleted)".
    let stable_binary = (platform == ServicePlatform::Systemd)
        .then(|| super::update::strip_deleted_suffix(installed_binary.to_owned()));
    let installed_binary = stable_binary.as_deref().unwrap_or(installed_binary);
    let resolved_configured = fs::canonicalize(&configured).unwrap_or_else(|_| configured.clone());
    let resolved_installed =
        fs::canonicalize(installed_binary).unwrap_or_else(|_| installed_binary.to_owned());
    ensure!(
        configured.is_absolute() && resolved_configured == resolved_installed,
        "hub service binary drift; refusing to restart\n  configured: {}\n  installed: {}\n  Fix: cas hub service install",
        configured.display(),
        installed_binary.display()
    );
    Ok(())
}

pub(super) fn installed_https_port() -> Result<Option<u16>> {
    let path = match native_platform() {
        ServicePlatform::Launchd => launchd_path()?,
        ServicePlatform::Systemd | ServicePlatform::ManualLinux => systemd_path()?,
        ServicePlatform::Unsupported => return Ok(None),
    };
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(service_https_port(&fs::read_to_string(path)?)))
}

pub(super) fn installed_service_exists() -> Result<bool> {
    match native_platform() {
        ServicePlatform::Launchd => Ok(launchd_path()?.is_file()),
        ServicePlatform::Systemd | ServicePlatform::ManualLinux => Ok(systemd_path()?.is_file()),
        ServicePlatform::Unsupported => Ok(false),
    }
}

/// One end-state budget shared by launchd unload, process exit and Serve teardown.
pub(super) fn stop_deadline() -> crate::bounded_process::Deadline {
    crate::bounded_process::Deadline::after(Duration::from_secs(15))
}

/// Unload before signaling a launchd-owned hub: KeepAlive must no longer
/// own a restart while the ordinary stop path waits for process teardown.
/// Keep the plist so an explicit restart can bootstrap it again.
pub(super) fn stop_supervised(deadline: crate::bounded_process::Deadline) -> Result<()> {
    if native_platform() != ServicePlatform::Launchd || !launchd_path()?.is_file() {
        return Ok(());
    }
    let target = format!("{}/{}", launchd_domain()?, launchd_label());
    if !probe_manager_with_timeout("launchctl", ["print", &target], deadline.remaining()).require_observed()? {
        return Ok(());
    }
    let mut command = manager_command("launchctl");
    command.args(["bootout", &target]);
    let output = crate::bounded_process::run_command(
        &mut command, deadline, deadline.remaining(),
    ).map_err(|_| anyhow::anyhow!("launchctl bootout did not complete; refusing to race hub supervision"))?;
    ensure!(output.status.success(), "launchctl refused to unload the Cassy hub service");
    wait_for_manager_unload(deadline, |remaining| {
        probe_manager_with_timeout("launchctl", ["print", &target], remaining)
    })
}

fn wait_for_manager_unload(
    deadline: crate::bounded_process::Deadline,
    mut probe: impl FnMut(Duration) -> ManagerProbe,
) -> Result<()> {
    loop {
        let remaining = deadline.remaining();
        ensure!(!remaining.is_zero(), "Cassy hub service is still loaded after launchctl bootout");
        if !probe(remaining).require_observed()? {
            return Ok(());
        }
        // A successful bootout can precede removal from launchd's namespace.
        std::thread::sleep(Duration::from_millis(25).min(deadline.remaining()));
    }
}

#[cfg(test)]
fn systemd_service_binary(path: &Path) -> Result<PathBuf> {
    let command = fs::read_to_string(path)?
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .and_then(|line| line.split_whitespace().next())
        .filter(|binary| !binary.is_empty())
        .map(PathBuf::from)
        .context("installed cas hub service has no ExecStart binary")?;
    ensure!(
        command.is_absolute(),
        "installed cas hub service ExecStart must use an absolute binary path"
    );
    Ok(command)
}

/// Return the operator-facing error used by `cas hub status` and `cas doctor`
/// when an installed service is inactive: bypassed by a detached hub, or with
/// no hub running at all. Both messages name the fix command.
pub(super) fn inactive_detached_warning(
    paths: &HubRuntimePaths,
    record: Option<&HubProcessRecord>,
) -> Result<Option<&'static str>> {
    inactive_detached_warning_on(native_platform(), paths, record)
}

fn inactive_detached_warning_on(
    platform: ServicePlatform,
    paths: &HubRuntimePaths,
    record: Option<&HubProcessRecord>,
) -> Result<Option<&'static str>> {
    let (installed, active) = match platform {
        ServicePlatform::Launchd => {
            let path = launchd_path()?;
            let domain = launchd_domain()?;
            (
                path.is_file(),
                probe_manager(
                    "launchctl",
                    ["print", &format!("{domain}/{}", launchd_label())],
                ),
            )
        }
        ServicePlatform::Systemd => {
            let path = systemd_path()?;
            (
                path.is_file(),
                probe_manager(
                    "systemctl",
                    ["--user", "is-active", "--quiet", SYSTEMD_UNIT],
                ),
            )
        }
        ServicePlatform::ManualLinux => {
            let installed = systemd_path()?.is_file();
            // Manual supervision without an installed systemd unit remains
            // supported. An installed unit needs an observable manager.
            if !installed {
                return Ok(None);
            }
            (installed, ManagerProbe::Unavailable)
        }
        ServicePlatform::Unsupported => return Ok(None),
    };
    // A detached hub needs no service manager when no service is installed.
    if !installed {
        return Ok(None);
    }
    // A hung diagnostic cannot establish either service health or inactivity.
    if let Some(warning) = active.warning() {
        return Ok(Some(warning));
    }
    let hub_live = match record {
        Some(record) => {
            super::hub::record_is_live(record)
                && paths
                    .read_lock_owner()
                    .is_some_and(|owner| lock_owner_is_active(&owner) && owner.pid == record.pid)
        }
        None => paths
            .lock_holders()
            .into_iter()
            .any(|holder| holder.phase.as_deref() != Some("stopping")),
    };
    Ok(inactive_detached_warning_for(
        installed,
        active.observed(),
        hub_live,
        record.and_then(|record| record.launched_by.as_deref()),
    ))
}

fn lock_owner_is_active(owner: &HubLockOwner) -> bool {
    owner.phase != "stopping"
}

pub(crate) fn doctor_warning() -> Result<Option<String>> {
    let paths = HubRuntimePaths::default_for_user()?;
    let record = paths.read_process_record().ok();
    Ok(inactive_detached_warning(&paths, record.as_ref())?.map(str::to_owned))
}

pub(crate) fn inactive_detached_warning_for(
    installed: bool,
    active: Option<bool>,
    hub_live: bool,
    launched_by: Option<&str>,
) -> Option<&'static str> {
    if !installed || active != Some(false) {
        return None;
    }
    if !hub_live {
        // cas-621ec: an installed service that is not running leaves nothing
        // to restart the hub on the next crash or reboot, so it is reported
        // even when no detached hub is covering for it.
        return Some(INACTIVE_SERVICE_NO_HUB_ERROR);
    }
    (launched_by != Some("service")).then_some(INACTIVE_DETACHED_HUB_WARNING)
}

#[cfg(test)]
fn service_file_requests_tailscale(path: &Path) -> Result<bool> {
    Ok(fs::read_to_string(path)?.contains("--tailscale-serve"))
}

fn wait_for_supervised_hub(previous_pid: Option<u32>, tailscale_serve: bool) -> Result<()> {
    let paths = HubRuntimePaths::default_for_user()?;
    // Publication can make six bounded CLI calls before the hub writes its
    // ready record. Match the detached Serve startup budget.
    let timeout = if tailscale_serve { 65 } else { 10 };
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Ok(record) = paths.read_process_record()
            && previous_pid != Some(record.pid)
            && super::hub::record_is_live(&record)
            && paths
                .read_lock_owner()
                .is_some_and(|owner| owner.pid == record.pid && owner.phase == "running")
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "supervised cas hub did not become ready after {timeout}.0s; inspect `cas hub service status` and `{}`",
                paths.log_path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn status(platform: ServicePlatform, cli: &Cli, just_started: bool) -> Result<()> {
    let finish = |report: ServiceReport| {
        print_report(
            cli,
            if just_started {
                report.after_start()
            } else {
                report
            },
        )
    };
    match platform {
        ServicePlatform::Launchd => {
            let path = launchd_path()?;
            let installed = path.exists();
            let active = Some(
                launchd_domain()
                    .map(|domain| {
                        probe_manager(
                            "launchctl",
                            ["print", &format!("{domain}/{}", launchd_label())],
                        )
                    })
                    .unwrap_or(ManagerProbe::Unavailable),
            );
            finish(report(platform, installed, active, Some(path), None)?)
        }
        ServicePlatform::Systemd => {
            let path = systemd_path()?;
            let installed = path.exists();
            let active = Some(probe_manager(
                "systemctl",
                ["--user", "is-active", "--quiet", SYSTEMD_UNIT],
            ));
            finish(report(platform, installed, active, Some(path), None)?)
        }
        ServicePlatform::ManualLinux => print_report(
            cli,
            report(
                platform,
                false,
                None,
                None,
                Some(manual_linux_instructions()),
            )?,
        ),
        ServicePlatform::Unsupported => {
            anyhow::bail!("hub service management is supported on macOS and Linux only")
        }
    }
}

fn uninstall(platform: ServicePlatform, cli: &Cli) -> Result<()> {
    match platform {
        ServicePlatform::Launchd => {
            let path = launchd_path()?;
            if path.exists() {
                let domain = launchd_domain()?;
                // A stale/unloaded agent is already absent; do not turn that
                // benign state into a failed uninstall.
                let _ = Command::new("launchctl")
                    .args(["bootout", &domain])
                    .arg(&path)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                fs::remove_file(&path).context("remove Cassy launchd agent")?;
            }
            print_report(cli, report(platform, false, Some(ManagerProbe::Observed(false)), Some(path), None)?)
        }
        ServicePlatform::Systemd => {
            let path = systemd_path()?;
            if path.exists() {
                let _ = manager_command("systemctl")
                    .args(["--user", "disable", "--now", SYSTEMD_UNIT])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                fs::remove_file(&path).context("remove Cassy systemd unit")?;
                run_manager("systemctl", ["--user", "daemon-reload"], None)?;
            }
            print_report(cli, report(platform, false, Some(ManagerProbe::Observed(false)), Some(path), None)?)
        }
        ServicePlatform::ManualLinux => print_report(
            cli,
            report(
                platform,
                false,
                None,
                None,
                Some(manual_linux_instructions()),
            )?,
        ),
        ServicePlatform::Unsupported => {
            anyhow::bail!("hub service management is supported on macOS and Linux only")
        }
    }
}

fn report(
    platform: ServicePlatform,
    installed: bool,
    active: Option<ManagerProbe>,
    path: Option<PathBuf>,
    instructions: Option<&'static str>,
) -> Result<ServiceReport> {
    let paths = HubRuntimePaths::default_for_user()?;
    use super::hub::HubDisplayState;
    let display_state = paths
        .read_process_record()
        .ok()
        .map(|record| super::hub::hub_display_state(&paths, &record))
        .filter(|state| *state != HubDisplayState::Exited)
        .or_else(|| paths.lock_holders().first().map(super::hub::lock_holder_display_state))
        .unwrap_or(HubDisplayState::Exited);
    let hub_running = display_state == HubDisplayState::Running;
    let hub_state = match display_state {
        HubDisplayState::Running => "running",
        HubDisplayState::Starting { .. } => "starting",
        HubDisplayState::Stopping { .. } => "stopping",
        HubDisplayState::Unresponsive { .. } => "unresponsive",
        HubDisplayState::Exited => "not_running",
    };
    let (platform_name, supervision) = match platform {
        ServicePlatform::Launchd => ("macos", "launchd"),
        ServicePlatform::Systemd => ("linux", "systemd-user"),
        ServicePlatform::ManualLinux => ("linux", "manual"),
        ServicePlatform::Unsupported => ("unsupported", "none"),
    };
    let enabled = match platform {
        ServicePlatform::Launchd => Some(ManagerProbe::Observed(installed)),
        ServicePlatform::Systemd => Some(probe_manager(
            "systemctl",
            ["--user", "is-enabled", "--quiet", SYSTEMD_UNIT],
        )),
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => None,
    };
    let manager_warning =
        if active == Some(ManagerProbe::TimedOut) || enabled == Some(ManagerProbe::TimedOut) {
            Some(MANAGER_TIMEOUT_WARNING)
        } else {
            active
                .and_then(ManagerProbe::warning)
                .or_else(|| enabled.and_then(ManagerProbe::warning))
        };
    Ok(ServiceReport {
        platform: platform_name,
        supervision,
        installed,
        enabled: enabled.and_then(ManagerProbe::observed),
        active: active.and_then(ManagerProbe::observed),
        manager_warning,
        unit_path: path.map(|path| path.display().to_string()),
        log_path: Some(paths.log_path().display().to_string()),
        hub_running,
        hub_state,
        launch_readiness: launch_readiness(),
        instructions,
    })
}

fn print_report(cli: &Cli, report: ServiceReport) -> Result<()> {
    if cli.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        let terminal_width = usize::from(crate::ui::components::formatter::terminal_width());
        let terminal_width = if terminal_width < 40 {
            80
        } else {
            terminal_width
        };
        let mut paths_shortened = false;
        let launch_issues = report
            .launch_readiness
            .iter()
            .filter(|readiness| !readiness.ready)
            .count();
        let launch_summary = match launch_issues {
            0 => "launches ready".to_owned(),
            1 => "1 launch issue".to_owned(),
            count => format!("{count} launch issues"),
        };
        match report.supervision {
            "manual" => println!(
                "Hub service: manual; hub {}; {launch_summary}",
                report.hub_state.replace('_', " ")
            ),
            manager => {
                let manager = if manager == "systemd-user" {
                    "systemd"
                } else {
                    manager
                };
                println!(
                    "Hub service ({manager}): {}; hub {}; {launch_summary}",
                    if report.installed {
                        "installed"
                    } else {
                        "not installed"
                    },
                    report.hub_state.replace('_', " ")
                );
            }
        }

        let first_repair = report
            .launch_readiness
            .iter()
            .position(|readiness| readiness.repair.is_some());
        if let Some(repair) = first_repair
            .and_then(|index| report.launch_readiness[index].repair.as_deref())
        {
            println!("  Fix: {repair}");
        } else if launch_issues == 0 {
            println!("  Launch readiness: healthy");
        }

        for (index, readiness) in report.launch_readiness.iter().enumerate() {
            if readiness.ready {
                println!("  {} launch: ready", readiness.cli);
                continue;
            }
            println!(
                "  {} launch: unavailable ({})",
                readiness.cli, readiness.summary
            );
            if let Some(cause) = &readiness.cause {
                let suffix = "; details: --json";
                let available = terminal_width.saturating_sub("    Cause: ".len() + suffix.len());
                let cause = cause.lines().next().unwrap_or(cause);
                let cause = fit_cause(cause, available);
                println!("    Cause: {cause}{suffix}");
            }
            if let Some(path) = &readiness.profile_path {
                let (path, shortened) = readiness_path(path, cli.full, terminal_width);
                paths_shortened |= shortened;
                println!("    path: {path}");
            }
            if Some(index) != first_repair
                && let Some(repair) = &readiness.repair
            {
                println!("    Fix: {repair}");
            }
        }
        if report.supervision == "manual" {
            for line in manual_linux_reboot_lines() {
                println!("{line}");
            }
        } else {
            println!(
                "  Supervision: {}; {}; {}",
                report.supervision,
                match report.enabled {
                    Some(true) => "enabled",
                    Some(false) => "disabled",
                    None => "enablement unknown",
                },
                match report.active {
                    Some(true) => "active",
                    Some(false) => "inactive",
                    None => "activity unknown",
                }
            );
        }
        if let Some(warning) = report.manager_warning {
            println!("  Warning: {warning}");
        }
        if let Some(log_path) = report.log_path {
            let (log_path, shortened) =
                readiness_path(Path::new(&log_path), cli.full, terminal_width);
            paths_shortened |= shortened;
            println!("  Logs: {log_path}");
        }
        if paths_shortened {
            println!("  Full paths: cas hub service status --full or --json");
        }
    }
    Ok(())
}

fn launchd_path() -> Result<PathBuf> {
    validate_launchd_test_label()?;
    Ok(home_dir()?
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", launchd_label())))
}

fn validate_launchd_test_label() -> Result<()> {
    if let Ok(label) = std::env::var(LAUNCHD_TEST_LABEL_ENV) {
        ensure!(
            !label.is_empty()
                && label != LAUNCHD_LABEL
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte)),
            "{LAUNCHD_TEST_LABEL_ENV} must be a distinct launchd label using letters, digits, dots, or hyphens"
        );
        ensure!(
            std::env::var(LAUNCHD_TEST_PORT_ENV)
                .ok()
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0 && port != DEFAULT_HUB_PORT),
            "{LAUNCHD_TEST_PORT_ENV} must be a non-default TCP port when using an isolated launchd label"
        );
    }
    Ok(())
}

fn service_port() -> u16 {
    if std::env::var_os(LAUNCHD_TEST_LABEL_ENV).is_some() {
        std::env::var(LAUNCHD_TEST_PORT_ENV)
            .ok()
            .and_then(|port| port.parse().ok())
            // Linux fixture services allocate when they bind, avoiding a
            // sampled port's close/rebind race. launchd still requires a fixed
            // non-default port, enforced by validate_launchd_test_label.
            .filter(|port| cfg!(target_os = "linux") || *port != 0)
            .unwrap_or(DEFAULT_HUB_PORT)
    } else {
        DEFAULT_HUB_PORT
    }
}

fn systemd_path() -> Result<PathBuf> {
    Ok(home_dir()?.join(".config/systemd/user").join(SYSTEMD_UNIT))
}

fn home_dir() -> Result<PathBuf> {
    dirs::home_dir().context("cannot determine home directory")
}

fn current_user() -> Result<String> {
    std::env::var("USER").context("cannot determine current user for systemd lingering")
}

fn launchd_domain() -> Result<String> {
    #[cfg(unix)]
    {
        Ok(format!("gui/{}", unsafe { libc::geteuid() }))
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("cannot determine launchd user domain")
    }
}

fn service_binary(dry_run: bool) -> Result<PathBuf> {
    let binary = std::env::current_exe().context("cannot resolve the running cas binary")?;
    ensure!(
        binary.is_absolute(),
        "Cassy service requires an absolute installed binary path"
    );
    if !dry_run {
        ensure!(
            !binary.components().any(|part| part.as_os_str() == ".cas")
                || !binary.to_string_lossy().contains("/.cas/worktrees/"),
            "refusing to install a hub service from a disposable Cassy worktree; install a released cas binary first"
        );
    }
    Ok(binary)
}

fn write_service_file(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("service definition has no parent directory")?;
    fs::create_dir_all(parent).context("create service definition directory")?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .context("create private service definition")?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temporary, path).context("install service definition")?;
    Ok(())
}

fn run_manager<const N: usize>(
    command: &str,
    args: [&str; N],
    trailing_path: Option<&Path>,
) -> Result<()> {
    let mut child = manager_command(command);
    child.args(args);
    child.stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(path) = trailing_path {
        child.arg(path);
    }
    let status = child.status().with_context(|| format!("run {command}"))?;
    ensure!(
        status.success(),
        "{command} refused the Cassy hub service operation"
    );
    Ok(())
}

fn run_manager_vec(command: &str, args: &[String]) -> Result<()> {
    let status = manager_command(command)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("run {command}"))?;
    ensure!(
        status.success(),
        "{command} refused the Cassy hub service operation"
    );
    Ok(())
}

/// Read-only manager diagnostics have the same finite child deadline as the
/// runtime receipt collector. Mutating manager operations retain their own
/// lifecycle semantics; an unknown diagnostic is never an inactive service.
fn probe_manager<const N: usize>(command: &str, args: [&str; N]) -> ManagerProbe {
    probe_manager_with_timeout(command, args, MANAGER_PROBE_TIMEOUT)
}

fn probe_manager_with_timeout<const N: usize>(command: &str, args: [&str; N], timeout: Duration) -> ManagerProbe {
    if timeout.is_zero() {
        return ManagerProbe::TimedOut;
    }
    let deadline = Instant::now() + MANAGER_PROBE_TIMEOUT.min(timeout);
    let Ok(mut child) = manager_command(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return ManagerProbe::Unavailable;
    };
    loop {
        let outcome = match child.try_wait() {
            Ok(Some(status)) => return ManagerProbe::Observed(status.success()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Ok(None) => ManagerProbe::TimedOut,
            Err(_) => ManagerProbe::Unavailable,
        };
        // Only the child we created is killed. Reaping happens off the
        // diagnostic deadline, including children stuck in kernel I/O.
        let _ = child.kill();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return outcome;
    }
}

fn manager_command(command: &str) -> Command {
    let override_env = match command {
        "systemctl" => SYSTEMCTL_PATH_ENV,
        "launchctl" => LAUNCHCTL_PATH_ENV,
        _ => return Command::new(command),
    };
    Command::new(std::env::var_os(override_env).unwrap_or_else(|| command.into()))
}

fn launchd_bootout_args(domain: &str, path: &Path) -> Vec<String> {
    vec!["bootout".into(), domain.into(), path.display().to_string()]
}

fn launchd_bootstrap_args(domain: &str, path: &Path) -> Vec<String> {
    vec![
        "bootstrap".into(),
        domain.into(),
        path.display().to_string(),
    ]
}

/// Load the job. `bootstrap` already starts it (RunAtLoad), so there is no
/// `kickstart -k` after it: that killed the fresh job 31 ms in and launchd held
/// the relaunch for its default 10 s ThrottleInterval (cas-17f8).
fn launchd_load(domain: &str, path: &Path) -> Result<()> {
    run_manager_vec("launchctl", &launchd_bootstrap_args(domain, path))
}

fn launchd_preview_actions(path: &Path) -> Vec<String> {
    vec![
        format!(
            "launchctl bootout gui/$UID {} (ignore if absent)",
            path.display()
        ),
        format!("launchctl bootstrap gui/$UID {}", path.display()),
    ]
}

fn systemd_preview_actions() -> Vec<String> {
    vec![
        "loginctl enable-linger $USER".into(),
        "systemctl --user daemon-reload".into(),
        format!("systemctl --user enable --now {SYSTEMD_UNIT}"),
    ]
}

fn human_dry_run(
    platform: ServicePlatform,
    path: &Path,
    definition: &str,
    actions: &[String],
    full: bool,
    utf8: bool,
) -> String {
    let (supervision, action_summary) = match platform {
        ServicePlatform::Launchd => ("launchd", "bootout (if present), bootstrap via launchctl"),
        ServicePlatform::Systemd => (
            "systemd-user",
            "enable lingering, reload, enable service via systemctl",
        ),
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => {
            ("none", "no manager steps")
        }
    };
    let dash = if utf8 { "—" } else { "-" };
    let header = format!(
        "Cassy hub service ({supervision}) dry run {dash} no files or manager state changed."
    );
    if !full {
        return format!(
            "{header}\nWould write: {}\nWould run: {action_summary}\nFull definition: cas hub service install --dry-run --full\n",
            service_file_display_path(platform, path)
        );
    }
    let actions = actions
        .iter()
        .map(|action| format!("  {action}\n"))
        .collect::<String>();
    format!(
        "{header}\nWould write: {}\nWould run:\n{actions}\nService definition:\n{definition}\n",
        path.display()
    )
}

fn service_file_display_path(platform: ServicePlatform, path: &Path) -> String {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "service file".into());
    match platform {
        ServicePlatform::Launchd => format!("~/Library/LaunchAgents/{file_name}"),
        ServicePlatform::Systemd => format!("~/.config/systemd/user/{file_name}"),
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => path.display().to_string(),
    }
}

fn print_dry_run(
    cli: &Cli,
    platform: ServicePlatform,
    path: &Path,
    definition: &str,
    actions: &[String],
) -> Result<()> {
    let (platform_name, supervision) = match platform {
        ServicePlatform::Launchd => ("macos", "launchd"),
        ServicePlatform::Systemd => ("linux", "systemd-user"),
        ServicePlatform::ManualLinux | ServicePlatform::Unsupported => ("unsupported", "none"),
    };
    if cli.json {
        println!(
            "{}",
            serde_json::json!({
                "dry_run": true,
                "platform": platform_name,
                "supervision": supervision,
                "unit_path": path.display().to_string(),
                "log_path": HubRuntimePaths::default_for_user()?.log_path().display().to_string(),
                "actions": actions,
                "definition": definition,
            })
        );
    } else {
        print!(
            "{}",
            human_dry_run(
                platform,
                path,
                definition,
                actions,
                cli.full,
                crate::ui::components::locale_is_utf8(),
            )
        );
    }
    Ok(())
}

fn launchd_plist(
    binary: &Path,
    log_path: &Path,
    tailscale_serve: bool,
    tailscale_port: u16,
) -> String {
    let label = launchd_label();
    let isolated_home = if label != LAUNCHD_LABEL {
        format!(
            "    <key>HOME</key>\n    <string>{}</string>\n",
            xml_escape(&std::env::var("HOME").unwrap_or_default())
        )
    } else {
        String::new()
    };
    let args = service_args(binary, tailscale_serve, tailscale_port)
        .into_iter()
        .map(|arg| format!("    <string>{}</string>", xml_escape(&arg)))
        .collect::<Vec<_>>()
        .join("\n");
    let tailscale_override = launchd_tailscale_environment()
        .into_iter().filter_map(|(key, value)| value.map(|value| {
            format!(
                "    <key>{key}</key>\n    <string>{}</string>\n",
                xml_escape(&value.to_string_lossy())
            )
        })).collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
{file_limits}  <key>EnvironmentVariables</key>
  <dict>
{isolated_home}    <key>PATH</key>
    <string>{LAUNCHD_CLI_PATH}</string>
    <key>TERM</key>
    <string>dumb</string>
{tailscale_override}  </dict>
  <key>StandardOutPath</key>
  <string>{log_path}</string>
  <key>StandardErrorPath</key>
  <string>{log_path}</string>
</dict>
</plist>
"#,
        log_path = xml_escape(&log_path.display().to_string()),
        file_limits = ["SoftResourceLimits", "HardResourceLimits"]
            .map(|key| launchd_file_limit_block(key, HUB_FILE_LIMIT))
            .concat(),
    )
}

fn launchd_file_limit_block(key: &str, limit: u64) -> String {
    format!(
        "  <key>{key}</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>{limit}</integer>\n  </dict>\n"
    )
}

/// Give an installed plist that predates cas-6cc6 the hub's file limits. An
/// existing `NumberOfFiles` (an operator's own value) is left alone.
fn ensure_launchd_file_limits(definition: &str) -> Result<String> {
    let mut definition = definition.to_owned();
    let mut limit = HUB_FILE_LIMIT;
    for key in ["SoftResourceLimits", "HardResourceLimits"] {
        let marker = format!("<key>{key}</key>");
        let Some(key_start) = definition.find(&marker) else {
            // Insert on its own line before EnvironmentVariables, whatever the
            // file's indentation (plutil writes tabs).
            let anchor = definition
                .find("<key>EnvironmentVariables</key>")
                .context("launchd plist has no EnvironmentVariables to place file limits before")?;
            let line_start = definition[..anchor]
                .rfind('\n')
                .map_or(0, |newline| newline + 1);
            definition.insert_str(line_start, &launchd_file_limit_block(key, limit));
            continue;
        };
        let after_key = key_start + marker.len();
        let value_start = definition.len() - definition[after_key..].trim_start().len();
        if definition[value_start..].starts_with("<dict/>") {
            definition.replace_range(
                value_start..value_start + "<dict/>".len(),
                &format!(
                    "<dict>\n    <key>NumberOfFiles</key>\n    <integer>{limit}</integer>\n  </dict>"
                ),
            );
            continue;
        }
        ensure!(
            definition[value_start..].starts_with("<dict>"),
            "launchd {key} has no dict"
        );
        let dict_start = value_start + "<dict>".len();
        let dict_end = definition[dict_start..]
            .find("</dict>")
            .map(|offset| dict_start + offset)
            .with_context(|| format!("launchd {key} has an unclosed dict"))?;
        if let Some((_, value)) =
            definition[dict_start..dict_end].split_once("<key>NumberOfFiles</key>")
        {
            if key == "SoftResourceLimits" {
                let value = value
                    .trim_start()
                    .strip_prefix("<integer>")
                    .and_then(|value| value.split_once("</integer>"))
                    .context("launchd SoftResourceLimits NumberOfFiles has no integer")?
                    .0;
                // A missing hard limit must permit the operator's soft limit.
                limit = limit.max(
                    value
                        .trim()
                        .parse::<u64>()
                        .context("invalid launchd SoftResourceLimits NumberOfFiles")?,
                );
            }
        } else {
            // Only consider newlines inside this dict: an inline closing tag
            // must not place NumberOfFiles before the opening tag.
            let insert_at = definition[dict_start..dict_end]
                .rfind('\n')
                .map_or(dict_end, |newline| dict_start + newline + 1);
            let prefix = if insert_at == dict_end { "\n" } else { "" };
            definition.insert_str(
                insert_at,
                &format!("{prefix}    <key>NumberOfFiles</key>\n    <integer>{limit}</integer>\n"),
            );
        }
    }
    Ok(definition)
}

fn systemd_unit(binary: &Path, tailscale_serve: bool, tailscale_port: u16) -> String {
    let command = service_args(binary, tailscale_serve, tailscale_port)
        .into_iter()
        .map(|arg| systemd_escape(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "[Unit]\nDescription=Cassy Commander hub\nAfter=network-online.target tailscaled.service\nWants=network-online.target\n\n[Service]\nType=simple\nExecStart={command}\nRestart=on-failure\nRestartForceExitStatus={SYSTEMD_FORCE_RESTART_SIGNALS}\nRestartSec=3\nLimitNOFILE={HUB_FILE_LIMIT}\nCPUWeight=1000\nMemoryLow=1G\nStandardOutput=append:%h/.cas/hub/hub.log\nStandardError=journal\n\n[Install]\nWantedBy=default.target\n"
    )
}

fn service_args(binary: &Path, tailscale_serve: bool, tailscale_port: u16) -> Vec<String> {
    let mut args = vec![
        binary.display().to_string(),
        "hub".into(),
        "serve".into(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--port".into(),
        service_port().to_string(),
        "--launched-by".into(),
        "service".into(),
    ];
    if tailscale_serve {
        args.extend([
            "--tailscale-serve".into(),
            "--tailscale-serve-port".into(),
            tailscale_port.to_string(),
        ]);
    } else {
        args.push("--no-tailscale-serve".into());
    }
    args
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn systemd_escape(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".into();
    }
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-=:".contains(&byte))
    {
        value.into()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn manual_linux_instructions() -> &'static str {
    "systemd --user is unavailable; run `cas hub start --tailscale-serve` from your distribution's rc script after networking and Tailscale, and use `cas hub status` to verify it. Cassy cannot supervise reboot startup on this host."
}

fn manual_linux_reboot_lines() -> [&'static str; 3] {
    [
        "  Reboot: rc script after networking and Tailscale",
        "  Run: cas hub start --tailscale-serve",
        "  Verify: cas hub status",
    ]
}

#[cfg(test)]
mod tests;
