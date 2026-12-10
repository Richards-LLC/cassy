//! Commander exposes semantic supervisor commands, never caller-supplied PTY text.
//! The one exception is `Shell`: the operator's own `!` line (cas-4039).
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SupervisorCommand {
    Compact,
    Clear,
    Model,
    Usage,
    #[serde(rename = "mcp")]
    ReloadCassy,
    Exit,
    Finish,
    Standby,
    /// `! <command>`: the harness's own shell mode, typed as the operator would.
    Shell,
}

/// Longest `!` line Commander will type, in bytes.
const SHELL_INPUT_MAX: usize = 4096;

/// The text after `!`. One plain line, trimmed, never printed by `Debug`: it is
/// typed into the pane and appears in no log, audit row or receipt.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ShellInput(String);

impl ShellInput {
    pub fn as_str(&self) -> &str { &self.0 }
}

impl TryFrom<String> for ShellInput {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() { return Err("A ! command needs text after the !.".into()); }
        if text.len() > SHELL_INPUT_MAX { return Err(format!("A ! command is at most {SHELL_INPUT_MAX} bytes.")); }
        // Escape would end the bracketed paste the pane frames the line in.
        if text.chars().any(|ch| ch.is_control() && ch != '\t') { return Err("A ! command is one line of plain text.".into()); }
        Ok(Self(text.to_owned()))
    }
}

impl std::fmt::Debug for ShellInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ShellInput(<redacted>)") }
}

impl SupervisorCommand {
    pub fn needs_confirmation(self) -> bool {
        matches!(self, Self::Clear | Self::Exit | Self::Finish | Self::Standby)
    }

    /// Resolves from the daemon-owned pane's harness, never a client hint.
    pub fn mapping(self, harness: cas_mux::SupervisorCli) -> Option<&'static str> {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
        match (harness, self) {
            (Claude | Codex, Self::Compact) => Some("/compact"),
            (Claude | Codex | Grok | Agy, Self::Clear) => Some("/clear"),
            (Claude | Codex, Self::Model) => Some("/model"),
            (Claude, Self::Usage) => Some("/usage"),
            // Healthy-server reconnect verified in Claude Code 2.1.311, 2.1.316
            // and 2.1.318. The managed
            // Claude integration names this MCP server `cas` (config_gen).
            (Claude, Self::ReloadCassy) => Some("/mcp reconnect cas"),
            (Codex, Self::Usage) => Some("/status"),
            (Claude | Codex, Self::Exit) => Some("/exit"),
            (Claude, Self::Finish) => Some("/finish"),
            // The native $skill picker consumes Enter; the supported spoken
            // invocation goes through the normal prompt path without a picker.
            (Codex, Self::Finish) => Some("finish"),
            // Same skill-invocation split as Finish: /standby runs the finish
            // flow by reference, then parks the session (cas-94a0).
            (Claude, Self::Standby) => Some("/standby"),
            (Codex, Self::Standby) => Some("standby"),
            _ => None,
        }
    }
}

/// Fixed navigation for a native command's own chooser, never a general keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorCommandKey { Previous, Next, Select, Cancel }

impl SupervisorCommandKey {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Previous => b"\x1b[A",
            Self::Next => b"\x1b[B",
            Self::Select => b"\r",
            Self::Cancel => b"\x1b",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SupervisorCommandPhase { Queued, Submitted, Observed, Refused, Unconfirmed, Cancelled }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SupervisorCommandReceipt {
    pub device_id: String,
    pub client_ref: String,
    pub command: SupervisorCommand,
    pub phase: SupervisorCommandPhase,
    pub detail: String,
    /// Native harness output, redacted and bounded. A chooser is not a model change.
    pub output: String,
    pub interactive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorCommandRequest {
    Run { command: SupervisorCommand, confirmed: bool },
    /// `Run` for `Shell`, which alone carries the operator's text.
    Shell { input: ShellInput },
    Status,
    /// Cancel queued work or release chooser tracking without writing to the PTY.
    Cancel,
    Step { key: SupervisorCommandKey },
}
