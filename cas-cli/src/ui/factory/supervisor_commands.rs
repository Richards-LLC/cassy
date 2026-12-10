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

/// A reasoning level a harness accepts after its model. Closed, so no free text is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ModelEffort { Minimal, Low, Medium, High, Xhigh, Max, Ultra }

impl ModelEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }
}

/// Codex's service tier; the only harness with one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ModelSpeed { Standard, Priority }

impl ModelSpeed {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Priority => "priority",
        }
    }
}

/// What a model tap or an effort tap asks for. The daemon checks it against the served
/// model list and types the id the list holds, never this text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPick {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ModelEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<ModelSpeed>,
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

/// One row of a session's command list: what Commander may offer for its supervisor's harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SupervisorCommandEntry {
    pub id: SupervisorCommand,
    pub label: String,
    pub destructive: bool,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SupervisorCommand {
    const ALL: [Self; 9] = [Self::Model, Self::Usage, Self::Compact, Self::ReloadCassy, Self::Clear, Self::Finish, Self::Standby, Self::Exit, Self::Shell];

    pub fn needs_confirmation(self) -> bool {
        matches!(self, Self::Clear | Self::Exit | Self::Finish | Self::Standby)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Clear => "Clear",
            Self::Model => "Model",
            Self::Usage => "Usage",
            Self::ReloadCassy => "Reload Cassy",
            Self::Exit => "Exit",
            Self::Finish => "Finish",
            Self::Standby => "Standby",
            Self::Shell => "Shell",
        }
    }

    fn supported(self, harness: cas_mux::SupervisorCli) -> bool {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
        match self {
            Self::Model => matches!(harness, Claude | Codex | Grok | Agy),
            Self::Shell => harness == Claude,
            _ => self.mapping(harness).is_some() || (self == Self::ReloadCassy && harness == Codex),
        }
    }

    /// The command list for a supervisor on `harness`: a command it lacks stays listed, with its reason.
    pub fn entries(harness: cas_mux::SupervisorCli) -> Vec<SupervisorCommandEntry> {
        Self::ALL.into_iter().map(|id| {
            let available = id.supported(harness);
            SupervisorCommandEntry {
                id,
                label: id.label().to_owned(),
                destructive: id.needs_confirmation() || (id == Self::ReloadCassy && harness == cas_mux::SupervisorCli::Codex),
                available,
                reason: (!available).then(|| format!("{} is not available for {}.", id.label(), harness.backend().name())),
            }
        }).collect()
    }

    /// Resolves from the daemon-owned pane's harness, never a client hint.
    pub fn mapping(self, harness: cas_mux::SupervisorCli) -> Option<&'static str> {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
        match (harness, self) {
            (Claude | Codex, Self::Compact) => Some("/compact"),
            (Claude | Codex | Grok | Agy, Self::Clear) => Some("/clear"),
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

/// Closes the one native panel Commander still opens (Usage); never a general keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorCommandKey { Cancel }

impl SupervisorCommandKey {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Cancel => b"\x1b",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SupervisorCommandPhase { Queued, Submitted, Observed, Refused, Unconfirmed, Cancelled, Rejected }

impl SupervisorCommandPhase {
    pub fn audit_outcome(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Submitted => "submitted",
            Self::Observed => "observed",
            Self::Refused => "denied",
            Self::Unconfirmed => "unconfirmed",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
        }
    }
}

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
    /// `Run` for `Model`, which alone carries a pick from the served model list.
    Model { pick: ModelPick },
    Status,
    /// Cancel queued work or release chooser tracking without writing to the PTY.
    Cancel,
    Step { key: SupervisorCommandKey },
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};

    #[test]
    fn a_session_lists_every_command_and_names_why_its_harness_lacks_one() {
        let entries = |cli| SupervisorCommand::entries(cli);
        let offered = |cli| entries(cli).into_iter().filter(|entry| entry.available).map(|entry| entry.id).collect::<Vec<_>>();
        for cli in [Claude, Codex, Grok, Agy, OpenCode] {
            assert_eq!(entries(cli).len(), SupervisorCommand::ALL.len(), "{cli:?}");
            assert!(entries(cli).iter().all(|entry| entry.available == entry.reason.is_none()), "{cli:?}: a missing command carries its reason");
        }
        assert_eq!(offered(Claude).len(), SupervisorCommand::ALL.len());
        assert!(offered(Claude).contains(&SupervisorCommand::Shell) && !offered(Codex).contains(&SupervisorCommand::Shell));
        assert!(offered(Codex).contains(&SupervisorCommand::Exit));
        assert_eq!(offered(Grok), [SupervisorCommand::Model, SupervisorCommand::Clear]);
        assert_eq!(offered(Agy), [SupervisorCommand::Model, SupervisorCommand::Clear]);
        assert!(offered(OpenCode).is_empty());
        let reload = |cli| entries(cli).into_iter().find(|entry| entry.id == SupervisorCommand::ReloadCassy).unwrap();
        assert!(reload(Codex).available && reload(Codex).destructive, "Codex reloads by restarting its supervisor");
        assert!(reload(Claude).available && !reload(Claude).destructive);
    }
}
