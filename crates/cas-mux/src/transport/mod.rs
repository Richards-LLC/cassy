//! How a pane reaches its harness.
//!
//! The factory submits turns, cancels them and prepares launches through
//! [`HarnessTransport`], so it does not know whether the harness is a terminal
//! UI ([`PtyTransport`]) or an Agent Client Protocol server ([`AcpTransport`]).
//! Both run in a pane, and both leave the harness's own transcript where
//! Cassy reads it, so Commander's mirror, liveness, the workspace guards,
//! recording and daemon handoff are the same code for either one.
//!
//! An ACP pane runs `cas factory acp-host`, which owns the server's stdio. What
//! differs between ACP harnesses is one [`AcpAdapter`] each, in [`adapter`].

mod agy;
mod opencode;

use std::path::Path;

pub use cas_types::harness_transport::{HarnessConfig, TransportKind};

use crate::harness::{PASTE_END, PASTE_START, SupervisorCli};
use crate::pty::PtyConfig;
use crate::{Error, Result};

pub trait HarnessTransport: Send + Sync {
    fn kind(&self) -> TransportKind;

    /// Settle what the harness reads outside its launch, before the launch is built.
    fn prepare_workdir(&self, cli: SupervisorCli, cwd: &Path, config_dir: Option<&str>) -> Result<()>;

    /// Turn a finished terminal launch into this transport's own.
    fn prepare(&self, cli: SupervisorCli, config: &mut PtyConfig) -> Result<()>;

    /// The bytes that put a prompt in the composer, without the submitting CR.
    fn prompt_bytes(&self, cli: SupervisorCli, text: &str) -> Vec<u8>;

    /// The same for one of the harness's own slash commands.
    fn command_bytes(&self, cli: SupervisorCli, line: &str) -> Vec<u8>;

    /// The same for the operator's own `!` line.
    fn shell_bytes(&self, cli: SupervisorCli, command: &str) -> Vec<u8>;

    /// Keys that cancel the running turn, each sent a short gap after the last.
    fn cancel_keys(&self, cli: SupervisorCli) -> Vec<&'static [u8]>;
}

pub struct PtyTransport;

impl HarnessTransport for PtyTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Pty
    }

    fn prepare_workdir(&self, cli: SupervisorCli, cwd: &Path, config_dir: Option<&str>) -> Result<()> {
        cli.backend().prepare_workdir(cwd, config_dir)
    }

    fn prepare(&self, _cli: SupervisorCli, _config: &mut PtyConfig) -> Result<()> {
        Ok(())
    }

    fn prompt_bytes(&self, cli: SupervisorCli, text: &str) -> Vec<u8> {
        crate::harness::injection_payload_bytes(cli, text)
    }

    fn command_bytes(&self, cli: SupervisorCli, line: &str) -> Vec<u8> {
        self.prompt_bytes(cli, line)
    }

    fn shell_bytes(&self, cli: SupervisorCli, command: &str) -> Vec<u8> {
        crate::harness::shell_payload_bytes(cli, command)
    }

    fn cancel_keys(&self, cli: SupervisorCli) -> Vec<&'static [u8]> {
        let backend = cli.backend();
        std::iter::once(backend.turn_cancel_bytes())
            .chain(backend.turn_cancel_follow_up().iter().copied())
            .collect()
    }
}

/// The pane host reads a pasted block as a prompt, whatever it says, a typed `/`
/// or `!` line as a command, and Ctrl+C or a lone Esc as cancel.
pub struct AcpTransport;

/// Ctrl+U: what goes in next never joins an older draft.
const CLEAR_DRAFT: &[u8] = b"\x15";

/// Text that cannot end its paste early.
fn pasted(text: &str) -> Vec<u8> {
    [PASTE_START, text.replace('\x1b', "").as_bytes(), PASTE_END].concat()
}

impl HarnessTransport for AcpTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Acp
    }

    /// [`AcpAdapter::launch`] prepares a folder of the agent's own instead.
    fn prepare_workdir(&self, _cli: SupervisorCli, _cwd: &Path, _config_dir: Option<&str>) -> Result<()> {
        Ok(())
    }

    fn prepare(&self, cli: SupervisorCli, config: &mut PtyConfig) -> Result<()> {
        let adapter = adapter(cli)
            .ok_or_else(|| Error::pty(format!("{} has no ACP adapter", cli.display_name())))?;
        // A worker may run under `nice`; keep that wrapper.
        let command = config.effective_command().to_string();
        let arguments = if config.command == command {
            std::mem::take(&mut config.args)
        } else {
            let at = config.args.iter().position(|arg| *arg == command)
                .ok_or_else(|| Error::pty(format!("the {command} launch does not name its command")))?;
            let arguments = config.args.split_off(at + 1);
            config.args.pop();
            arguments
        };
        let launch = adapter.launch(config, arguments)
            .map_err(|error| Error::pty(format!("refusing to launch {command} over ACP: {error}")))?;
        let mut host: Vec<String> = ["factory", "acp-host", "--harness", adapter.cli().backend().name()].map(String::from).to_vec();
        for (flag, value) in [("--model", launch.model), ("--effort", launch.effort), ("--prompt", launch.prompt)] {
            host.extend(value.into_iter().flat_map(|value| [flag.to_string(), value]));
        }
        host.push("--".into());
        host.push(command.clone());
        host.extend(launch.server_args);
        if config.command == command {
            config.command = "cas".into();
        } else {
            config.args.push("cas".into());
        }
        config.args.extend(host);
        Ok(())
    }

    fn prompt_bytes(&self, _cli: SupervisorCli, text: &str) -> Vec<u8> {
        [CLEAR_DRAFT, &pasted(text)].concat()
    }

    fn command_bytes(&self, _cli: SupervisorCli, line: &str) -> Vec<u8> {
        [CLEAR_DRAFT, line.replace(char::is_control, " ").as_bytes()].concat()
    }

    fn shell_bytes(&self, _cli: SupervisorCli, command: &str) -> Vec<u8> {
        [CLEAR_DRAFT, b"!", &pasted(command)].concat()
    }

    fn cancel_keys(&self, _cli: SupervisorCli) -> Vec<&'static [u8]> {
        // Ctrl+C: unlike Esc, it never starts a longer sequence.
        vec![b"\x03"]
    }
}

pub fn of_kind(kind: TransportKind) -> &'static dyn HarnessTransport {
    match kind {
        TransportKind::Pty => &PtyTransport,
        TransportKind::Acp => &AcpTransport,
    }
}

/// The transport `harness.<name>.transport` chooses for a new agent.
pub fn configured(cas_root: Option<&Path>, cli: SupervisorCli) -> Result<&'static dyn HarnessTransport> {
    #[derive(serde::Deserialize)]
    struct Document {
        #[serde(default)]
        harness: HarnessConfig,
    }
    let harness = cli.backend().name();
    let default = of_kind(TransportKind::default_for(harness));
    let Some(root) = cas_root else { return Ok(default) };
    let contents = match std::fs::read_to_string(root.join("config.toml")) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(default),
        Err(error) => return Err(error.into()),
    };
    let document: Document = toml::from_str(&contents)
        .map_err(|_| Error::pty("invalid [harness.<name>] configuration; transport is pty or acp"))?;
    document.harness.transport(harness).map(of_kind).map_err(Error::pty)
}

/// What an ACP server is started with.
pub struct AcpLaunch {
    /// Arguments after the harness command.
    pub server_args: Vec<String>,
    /// Model the host selects once the session is open.
    pub model: Option<String>,
    /// Effort to apply to the account model once the server names it.
    pub effort: Option<String>,
    /// First prompt, sent as soon as the session is open.
    pub prompt: Option<String>,
}

/// Everything about one ACP harness that the shared client does not know.
pub trait AcpAdapter: Sync {
    fn cli(&self) -> SupervisorCli;

    /// Convert the terminal launch's arguments and environment.
    fn launch(&self, config: &mut PtyConfig, arguments: Vec<String>) -> std::result::Result<AcpLaunch, String>;

    /// Native commands known before the first available_commands_update.
    fn startup_commands(&self) -> &'static [&'static str];

    /// Resolve an effort-only launch against the server's default model.
    fn default_model_with_effort(&self, _opened: &serde_json::Value, effort: &str) -> std::result::Result<String, String> {
        Err(format!("{} cannot select effort {effort} over ACP", self.cli().display_name()))
    }

    /// Whether the server takes a second prompt while one is running.
    fn prompts_during_turn(&self) -> bool;

    /// The input for the `cas hook PreToolUse` that judges a permission request.
    fn guard_input(&self, session: &str, cwd: &Path, tool_call: &serde_json::Value) -> serde_json::Value;

    /// The refusal in that guard's answer: `Ok(None)` allows the call.
    fn guard_refusal(&self, answer: &serde_json::Value) -> std::result::Result<Option<String>, String>;

    /// Called with every session the server opens, before its first prompt.
    fn session_opened(&self, _session: &str) -> std::io::Result<()> {
        Ok(())
    }

    /// Called with a finished `!` line and when it finished.
    fn shell_finished(&self, _at: &str, _command: &str, _output: &str) -> std::io::Result<()> {
        Ok(())
    }

    /// The composer's rows, in the shape Cassy's screen readers know from this harness.
    fn composer(&self, supervisor: bool, draft: &str, busy: bool, width: usize) -> Vec<String>;
}

/// The ACP registry. A new harness is one adapter here and one name in
/// [`cas_types::harness_transport::ACP_HARNESSES`].
pub fn adapter(cli: SupervisorCli) -> Option<&'static dyn AcpAdapter> {
    match cli {
        SupervisorCli::Agy => Some(&agy::AgyAcp),
        SupervisorCli::OpenCode => Some(&opencode::OpenCodeAcp),
        SupervisorCli::Claude | SupervisorCli::Codex | SupervisorCli::Grok => None,
    }
}

fn env<'a>(config: &'a PtyConfig, name: &str) -> Option<&'a str> {
    config.env.iter().rev().find_map(|(key, value)| (key == name).then_some(value.as_str()))
}

#[cfg(test)]
mod tests;
