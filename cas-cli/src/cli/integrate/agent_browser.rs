//! Project-local installation and guarded shell entry point for agent-browser.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

use super::fs::read_capped;
use super::lock::IntegrateLock;
use crate::bounded_process::{Command, Deadline, run_command};

const VERSION: &str = "0.45.0";
const SETUP: &str = "cas integrate agent-browser init";
const SETTINGS: &str = "settings.json";
const POLICY: &str = "policy.json";
const DEFAULT_SETTINGS: &str =
    "{\"allowedDomains\":[\"localhost\",\"127.0.0.1\"],\"maxOutput\":4000}\n";
const DEFAULT_POLICY: &str =
    "{\"default\":\"deny\",\"allow\":[\"launch\",\"navigate\",\"snapshot\",\"click\",\"close\"]}\n";

#[derive(Debug, Subcommand)]
pub enum BrowserAction {
    /// Install the pinned CLI and Chrome for Testing in .cas/agent-browser.
    Init,
    /// Check the local CLI, Chrome executable, and project policy.
    Verify,
    /// Drive the project's headless browser.
    Run {
        #[command(subcommand)]
        command: BrowserCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum BrowserCommand {
    /// Open an HTTP or HTTPS URL on an allowed domain.
    Open { url: url::Url },
    /// Read a bounded accessibility snapshot.
    Snapshot {
        /// Show interactive elements only.
        #[arg(short, long)]
        interactive: bool,
    },
    /// Click an element reference from the latest snapshot.
    Click { reference: String },
    /// Close the project's browser session.
    Close,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    allowed_domains: Vec<String>,
    max_output: usize,
    /// An explicitly selected Chrome on hosts with a system sandbox profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chrome_executable: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    default: String,
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::cli) struct BrowserStatus {
    version: &'static str,
    settings: Settings,
    policy: Policy,
    chrome: PathBuf,
}

impl BrowserStatus {
    pub(in crate::cli) fn summary(&self) -> String {
        format!(
            "agent-browser {} with Chrome at {}. Domains {}. Default action {}. Allowed actions {}. Denied actions {}. Page output limit {} characters.",
            self.version,
            self.chrome.display(),
            self.settings.allowed_domains.join(", "),
            self.policy.default,
            self.policy.allow.join(", "),
            if self.policy.deny.is_empty() {
                "none".to_owned()
            } else {
                self.policy.deny.join(", ")
            },
            self.settings.max_output,
        )
    }
}

struct ProjectBrowser {
    dir: PathBuf,
}

pub(super) fn execute(action: &BrowserAction, json: bool) -> Result<()> {
    let cas_root = crate::store::find_cas_root_ignoring_env(&std::env::current_dir()?)
        .context("Run 'cas init' in this project first")?;
    let project = ProjectBrowser::new(&cas_root);
    let status = match action {
        BrowserAction::Init => project.init(&cas_root),
        BrowserAction::Verify => project.verify(),
        BrowserAction::Run { command } => return project.run(command),
    }?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!("{}", status.summary());
    }
    Ok(())
}

pub(in crate::cli) fn verify(cas_root: &Path) -> Result<BrowserStatus> {
    ProjectBrowser::new(cas_root).verify()
}

impl ProjectBrowser {
    fn new(cas_root: &Path) -> Self {
        Self {
            dir: cas_root.join("agent-browser"),
        }
    }

    fn init(&self, cas_root: &Path) -> Result<BrowserStatus> {
        ensure!(
            cas_root.symlink_metadata()?.is_dir(),
            "Cassy's project data directory must be a real directory"
        );
        let _lock =
            IntegrateLock::acquire(cas_root.parent().context("Project directory missing")?)?;
        for dir in [
            self.dir.clone(),
            self.dir.join("home"),
            self.dir.join("home/.agent-browser"),
            self.dir.join("home/.agent-browser/browsers"),
            self.dir.join("run"),
            self.dir.join("node_modules"),
        ] {
            ensure_directory(&dir)?;
        }
        for (file, contents) in [(SETTINGS, DEFAULT_SETTINGS), (POLICY, DEFAULT_POLICY)] {
            let path = self.dir.join(file);
            if path
                .symlink_metadata()
                .is_err_and(|err| err.kind() == ErrorKind::NotFound)
            {
                let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
                tmp.write_all(contents.as_bytes())?;
                tmp.persist_noclobber(&path)
                    .with_context(|| format!("Creating {}", path.display()))?;
            }
        }
        let (settings, _) = self.configuration()?;
        if self.check_cli().is_err() {
            let installed = self
                .command("npm")
                .args([
                    "install",
                    "--global=false",
                    "--ignore-scripts",
                    "--include=optional",
                    "--no-audit",
                    "--no-fund",
                    "--no-save",
                    "--no-package-lock",
                    "--registry=https://registry.npmjs.org",
                ])
                .arg("--prefix")
                .arg(&self.dir)
                .arg("--cache")
                .arg(self.dir.join("home/npm-cache"))
                .arg(format!("agent-browser@{VERSION}"))
                .output()
                .context("Install Node.js 22+ and npm, then run setup again")?;
            ensure!(
                installed.status.success(),
                "npm could not install agent-browser {VERSION}. {}",
                String::from_utf8_lossy(&installed.stderr).trim(),
            );
            self.check_cli()?;
        }
        if settings.chrome_executable.is_none() && self.chrome(&settings).is_err() {
            let installed = self.browser()?.arg("install").output()?;
            ensure!(
                installed.status.success(),
                "agent-browser could not install Chrome for Testing. {}",
                String::from_utf8_lossy(&installed.stderr).trim(),
            );
        }
        self.verify()
    }

    fn configuration(&self) -> Result<(Settings, Policy)> {
        for path in [&self.dir, &self.dir.join("home"), &self.dir.join("run")] {
            ensure!(
                path.symlink_metadata().is_ok_and(|meta| meta.is_dir()),
                "Project agent-browser is missing or its directories are invalid. Run '{SETUP}'"
            );
        }
        let settings_path = self.dir.join(SETTINGS);
        let settings: Settings = serde_json::from_str(&read_capped(&settings_path)?)
            .with_context(|| format!("Reading {}", settings_path.display()))?;
        ensure!(
            !settings.allowed_domains.is_empty()
                && settings
                    .allowed_domains
                    .iter()
                    .all(|domain| valid_domain(domain)),
            "{} needs at least one hostname, IPv4 address, or *.domain pattern",
            settings_path.display()
        );
        ensure!(
            (1..=32_000).contains(&settings.max_output),
            "{} needs maxOutput between 1 and 32000",
            settings_path.display()
        );
        let policy_path = self.dir.join(POLICY);
        let policy: Policy = serde_json::from_str(&read_capped(&policy_path)?)
            .with_context(|| format!("Reading {}", policy_path.display()))?;
        ensure!(
            policy.default == "deny"
                && policy.allow.iter().any(|action| action == "close")
                && !policy.deny.iter().any(|action| action == "close"),
            "{} needs a default-deny policy that allows close",
            policy_path.display()
        );
        Ok((settings, policy))
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .current_dir(&self.dir)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.join("home"))
            // A relative socket path works even in deeply nested checkouts.
            .env("AGENT_BROWSER_SOCKET_DIR", "./run")
            .env("AGENT_BROWSER_NO_VERSION_CHECK", "1")
            .stdin(Stdio::null());
        command
    }

    fn browser(&self) -> Result<Command> {
        let modules = self.dir.join("node_modules");
        let entry = modules.join(".bin/agent-browser");
        let binary = entry
            .canonicalize()
            .with_context(|| format!("Project agent-browser is missing. Run '{SETUP}'"))?;
        ensure!(
            binary.starts_with(&modules) && binary.is_file(),
            "Project agent-browser executable must be inside {}",
            modules.display()
        );
        Ok(self.command(binary))
    }

    fn check_cli(&self) -> Result<()> {
        let version = version_output(self.browser()?)?;
        ensure!(
            version == format!("agent-browser {VERSION}"),
            "Expected project agent-browser {VERSION}, found {version:?}. Run '{SETUP}'"
        );
        Ok(())
    }

    fn chrome(&self, settings: &Settings) -> Result<PathBuf> {
        if let Some(path) = &settings.chrome_executable {
            ensure!(
                path.is_absolute() && path.is_file(),
                "chromeExecutable must name an existing absolute Chrome executable"
            );
            return Ok(path.canonicalize()?);
        }
        let cache = self.dir.join("home/.agent-browser/browsers");
        let chrome = if cfg!(target_os = "macos") {
            "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
        } else {
            "chrome"
        };
        let missing = || anyhow!("Project Chrome for Testing is missing. Run '{SETUP}'");
        let path = fs::read_dir(&cache)
            .map_err(|_| missing())?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("chrome-"))
            .filter_map(|entry| entry.path().join(chrome).canonicalize().ok())
            .filter(|path| path.starts_with(&cache) && path.is_file())
            .max()
            .ok_or_else(missing)?;
        Ok(path)
    }

    fn verify(&self) -> Result<BrowserStatus> {
        let (settings, policy) = self.configuration()?;
        self.check_cli()?;
        let chrome = self.chrome(&settings)?;
        let chrome_version =
            version_output(self.command(&chrome)).context("Checking the Chrome executable")?;
        ensure!(
            chrome_version.contains("Chrome") || chrome_version.starts_with("Chromium"),
            "Chrome executable returned an unexpected version {chrome_version:?}"
        );
        Ok(BrowserStatus {
            version: VERSION,
            settings,
            policy,
            chrome,
        })
    }

    fn run(&self, action: &BrowserCommand) -> Result<()> {
        let (settings, _) = self.configuration()?;
        let chrome = self.chrome(&settings)?;
        self.check_cli()?;
        let mut command = self.browser()?;
        // Explicit config disables upstream's auto-discovered project preferences.
        let mut config = tempfile::NamedTempFile::new_in(&self.dir)?;
        config.write_all(b"{\"headed\":false}")?;
        command
            .arg("--config")
            .arg(config.path())
            .arg("--allowed-domains")
            .arg(settings.allowed_domains.join(","))
            .arg("--action-policy")
            .arg(self.dir.join(POLICY))
            .arg("--max-output")
            .arg(settings.max_output.to_string())
            .arg("--content-boundaries")
            .arg("--executable-path")
            .arg(chrome);
        match action {
            BrowserCommand::Open { url } => {
                ensure!(
                    matches!(url.scheme(), "http" | "https"),
                    "Use an HTTP or HTTPS URL"
                );
                command.args(["open", url.as_str()]);
            }
            BrowserCommand::Snapshot { interactive } => {
                command.arg("snapshot");
                if *interactive {
                    command.arg("-i");
                }
            }
            BrowserCommand::Click { reference } => {
                ensure!(
                    reference.strip_prefix("@e").is_some_and(
                        |num| !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
                    ),
                    "Use an element reference such as @e1 from the latest snapshot"
                );
                command.args(["click", reference]);
            }
            BrowserCommand::Close => {
                command.arg("close");
            }
        }
        let output = command.output().context("Running project agent-browser")?;
        // Upstream bounds page content. Also bound diagnostics and framing,
        // including URLs echoed on navigation errors.
        write_bounded_output(&output, settings.max_output + 512)?;
        ensure!(
            output.status.success(),
            "agent-browser exited with {}",
            output.status
        );
        Ok(())
    }
}

fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists && path.symlink_metadata()?.is_dir() => {
            Ok(())
        }
        Err(err) => Err(err).with_context(|| format!("Creating directory {}", path.display())),
    }
}

fn valid_domain(pattern: &str) -> bool {
    let host = pattern.strip_prefix("*.").unwrap_or(pattern);
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && url::Host::parse(host).is_ok()
}

fn version_output(mut command: Command) -> Result<String> {
    let timeout = Duration::from_secs(5);
    let output = run_command(command.arg("--version"), Deadline::after(timeout), timeout)
        .map_err(|err| anyhow!("Could not check executable version ({err:?}). Run '{SETUP}'"))?;
    ensure!(
        output.status.success(),
        "Executable version check failed. Run '{SETUP}'"
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn write_bounded_output(output: &Output, budget: usize) -> Result<()> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut remaining = budget;
    for (message, stream) in [
        (
            stdout.as_ref(),
            &mut std::io::stdout().lock() as &mut dyn Write,
        ),
        (
            stderr.as_ref(),
            &mut std::io::stderr().lock() as &mut dyn Write,
        ),
    ] {
        let end = message
            .char_indices()
            .nth(remaining)
            .map_or(message.len(), |(end, _)| end);
        stream.write_all(message[..end].as_bytes())?;
        remaining -= message[..end].chars().count();
        if end < message.len() {
            writeln!(stream, "\n[agent-browser output truncated]")?;
            break;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn setup_preserves_project_configuration_and_requires_the_local_cli() {
        let root = tempfile::tempdir().unwrap();
        let cas_root = root.path().join(".cas");
        let project = ProjectBrowser::new(&cas_root);
        let bin = project.dir.join("node_modules/.bin");
        fs::create_dir_all(&bin).unwrap();
        for dir in ["home", "run"] {
            fs::create_dir(project.dir.join(dir)).unwrap();
        }
        let cli_path = bin.join("agent-browser");
        let chrome_path = project.dir.join("chrome");
        for (path, version) in [
            (&cli_path, format!("agent-browser {VERSION}")),
            (&chrome_path, "Google Chrome 159".to_owned()),
        ] {
            fs::write(path, format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let settings_path = project.dir.join(SETTINGS);
        let settings = serde_json::json!({
            "allowedDomains": ["example.test"],
            "maxOutput": 256,
            "chromeExecutable": chrome_path,
        })
        .to_string();
        fs::write(&settings_path, &settings).unwrap();
        let policy_path = project.dir.join(POLICY);
        let policy = r#"{"default":"deny","allow":["close","navigate"]}"#;
        fs::write(&policy_path, policy).unwrap();

        let status = project.init(&cas_root).unwrap();
        assert_eq!(status.settings.max_output, 256);
        assert_eq!(fs::read_to_string(settings_path).unwrap(), settings);
        assert_eq!(fs::read_to_string(policy_path).unwrap(), policy);

        fs::remove_file(cli_path).unwrap();
        let error = project.verify().err().unwrap();
        assert!(format!("{error:#}").contains(SETUP));
    }
}
