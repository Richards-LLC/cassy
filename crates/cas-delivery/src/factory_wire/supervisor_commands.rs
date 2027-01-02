//! Commander exposes semantic supervisor commands, never caller-supplied PTY text.
//! The one exception is `Shell`: the operator's own `!` line (cas-4039).
use cas_mux::transport::TransportKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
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
    Rewind,
}

/// A reasoning level a harness accepts after its model. Closed, so no free text is typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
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
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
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
    /// OpenCode's configured variant ID. Only its structured plugin transport accepts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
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
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SupervisorCommandEntry {
    pub id: SupervisorCommand,
    pub label: String,
    pub destructive: bool,
    pub available: bool,
    /// What a confirmation says when the cost depends on the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SupervisorCommand {
    const ALL: [Self; 10] = [Self::Model, Self::Usage, Self::Compact, Self::ReloadCassy, Self::Clear, Self::Rewind, Self::Finish, Self::Standby, Self::Exit, Self::Shell];

    pub fn needs_confirmation(self) -> bool {
        matches!(self, Self::Clear | Self::Rewind | Self::Exit | Self::Finish | Self::Standby)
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
            Self::Rewind => "Rewind",
        }
    }

    fn supported(self, harness: cas_mux::SupervisorCli, transport: TransportKind) -> bool {
        match self {
            // No ACP server offers a rewind.
            Self::Rewind if transport == TransportKind::Acp => false,
            // Usage is Commander's own card, shown under the header pill for every measured harness;
            // only Grok also has a `/usage` to type (`mapping`).
            Self::Usage | Self::Shell | Self::Model | Self::ReloadCassy => true,
            _ => self.mapping(harness).is_some(),
        }
    }

    pub fn unavailable(self, harness: cas_mux::SupervisorCli, transport: TransportKind) -> Option<String> {
        let name = harness.display_name();
        let over = if transport == TransportKind::Acp { " over ACP" } else { "" };
        (!self.supported(harness, transport)).then(|| format!("{} is not available for {name}{over}.", self.label()))
    }

    pub fn restarts_on_reload(harness: cas_mux::SupervisorCli) -> bool {
        !matches!(harness, cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::OpenCode)
    }

    /// What the operator is told before confirming, where it differs by harness.
    pub fn consequence(self, harness: cas_mux::SupervisorCli, transport: TransportKind) -> Option<String> {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
        let name = harness.display_name();
        let acp = transport == TransportKind::Acp;
        Some(match (self, harness) {
            (Self::Rewind, _) if acp => return None,
            (Self::ReloadCassy, OpenCode) => return None,
            (Self::ReloadCassy, cli) if acp || cli == Codex => format!("{name} reloads Cassy by restarting its supervisor on the installed build, with a fresh context; workers keep running."),
            (Self::ReloadCassy, Grok) => format!("{name} reloads Cassy by refreshing its MCP servers. If that starts no new Cassy process, its supervisor restarts on the installed build with a fresh context; workers keep running."),
            (Self::ReloadCassy, Agy) => format!("{name} reloads Cassy by restarting its Cassy server from the MCP panel. If that row cannot be selected, its supervisor restarts on the installed build with a fresh context; workers keep running."),
            (Self::Rewind, Claude) => format!("Rewind opens {name}'s rewind menu. Its options choose whether the conversation, the code or both go back to the message you pick."),
            (Self::Rewind, Grok) => format!("Rewind opens {name}'s rewind picker and rolls the conversation back to the message you choose."),
            (Self::Rewind, Agy) => format!("Rewind opens {name}'s rewind picker. Rewinding to a message also reverts the file changes made after it."),
            (Self::Rewind, OpenCode) => format!("Rewind opens {name}'s timeline. Pick a message, then Revert: it undoes that message, everything after it and the file changes they made, and puts the message back in the composer."),
            _ => return None,
        })
    }

    /// The command list for a supervisor on `harness`: a command it lacks stays listed, with its reason.
    pub fn entries(harness: cas_mux::SupervisorCli, transport: TransportKind) -> Vec<SupervisorCommandEntry> {
        Self::ALL.into_iter().map(|id| {
            let reason = id.unavailable(harness, transport);
            SupervisorCommandEntry {
                id,
                label: id.label().to_owned(),
                destructive: id.needs_confirmation() || (id == Self::ReloadCassy && Self::restarts_on_reload(harness)),
                available: reason.is_none(),
                confirm: id.consequence(harness, transport),
                reason,
            }
        }).collect()
    }

    /// Resolves from the daemon-owned pane's harness, never a client hint.
    pub fn mapping(self, harness: cas_mux::SupervisorCli) -> Option<&'static str> {
        use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
        match (harness, self) {
            (_, Self::Compact) => Some("/compact"),
            (_, Self::Clear) => Some("/clear"),
            (_, Self::Exit) => Some("/exit"),
            (Claude | Grok | Agy, Self::Rewind) => Some("/rewind"),
            (OpenCode, Self::Rewind) => Some("/timeline"),
            (Grok, Self::Usage) => Some("/usage"),
            // Healthy-server reconnect verified in Claude Code 2.1.311, 2.1.316
            // and 2.1.318. The managed
            // Claude integration names this MCP server `cas` (config_gen).
            (Claude, Self::ReloadCassy) => Some("/mcp reconnect cas"),
            (Grok, Self::ReloadCassy) => Some("/mcps"),
            (Agy, Self::ReloadCassy) => Some("/mcp"),
            (Claude | Grok | Agy, Self::Finish) => Some("/finish"),
            // The native $skill picker consumes Enter; the supported spoken
            // invocation goes through the normal prompt path without a picker.
            (Codex | OpenCode, Self::Finish) => Some("finish"),
            // Same skill-invocation split as Finish: /standby runs the finish
            // flow by reference, then parks the session (cas-94a0).
            (Claude | Grok | Agy, Self::Standby) => Some("/standby"),
            (Codex | OpenCode, Self::Standby) => Some("standby"),
            _ => None,
        }
    }
}

/// Closes the one native picker Commander still opens (Rewind); never a general keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorCommandKey { Cancel, ReloadNow }

impl SupervisorCommandKey {
    pub fn bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::Cancel => Some(b"\x1b"),
            Self::ReloadNow => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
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
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SupervisorCommandReceipt {
    pub device_id: String,
    pub client_ref: String,
    pub command: SupervisorCommand,
    pub phase: SupervisorCommandPhase,
    pub detail: String,
    /// Native harness output, redacted and bounded. A chooser is not a model change.
    pub output: String,
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_reload_now: bool,
}

/// A daemon process: same-PID reexec keeps both fields; a new launch under a
/// reused session and supervisor name does not.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub struct Birth { pub daemon_pid: u32, pub daemon_pid_starttime: Option<u64> }
impl Birth {
    pub fn of(metadata: &super::protocol::SessionMetadata) -> Self {
        Birth { daemon_pid: metadata.daemon_pid, daemon_pid_starttime: metadata.daemon_pid_starttime }
    }
    /// A missing start time cannot tell a reused PID apart, so it never matches.
    pub fn matches(&self, other: &Birth) -> bool {
        self.daemon_pid_starttime.is_some() && self == other
    }
}

/// One stored command receipt. The hub reads the same shape after teardown.
#[derive(Serialize, Deserialize)]
pub struct SavedRecord {
    pub receipt: SupervisorCommandReceipt,
    pub at: DateTime<Utc>,
    pub before: String,
    pub before_command: String,
    pub reload_before: Option<u32>,
    pub birth: Birth,
    /// A panel walk was in flight, so a restarted daemon closes the panel if it is still up.
    #[serde(default)]
    pub panel: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};

    #[test]
    fn a_session_lists_every_command_and_names_why_its_harness_lacks_one() {
        let entries = |cli| SupervisorCommand::entries(cli, TransportKind::Pty);
        let offered = |cli| entries(cli).into_iter().filter(|entry| entry.available).map(|entry| entry.id).collect::<Vec<_>>();
        for cli in [Claude, Codex, Grok, Agy, OpenCode] {
            assert_eq!(entries(cli).len(), SupervisorCommand::ALL.len(), "{cli:?}");
            assert!(entries(cli).iter().all(|entry| entry.available == entry.reason.is_none()), "{cli:?}: a missing command carries its reason");
        }
        let missing = |cli| entries(cli).into_iter().filter(|entry| !entry.available).map(|entry| entry.id).collect::<Vec<_>>();
        assert!(missing(Claude).is_empty());
        assert_eq!(missing(Codex), [SupervisorCommand::Rewind]);
        assert!(missing(Grok).is_empty());
        assert!(missing(Agy).is_empty());
        // The header's usage pill is offered on all five, so the Usage row never reads Unavailable beside it.
        assert!([Claude, Codex, Grok, Agy, OpenCode].into_iter().all(|cli| offered(cli).contains(&SupervisorCommand::Usage)));
        assert!(missing(OpenCode).is_empty());
        for cli in [Agy, OpenCode] {
            let over_acp = SupervisorCommand::entries(cli, TransportKind::Acp);
            assert_eq!(over_acp.iter().filter(|entry| !entry.available).map(|entry| entry.id).collect::<Vec<_>>(), [SupervisorCommand::Rewind]);
        }
        let entry = |cli, id| entries(cli).into_iter().find(|entry| entry.id == id).unwrap();
        for cli in [Codex, Grok, Agy] {
            assert!(entry(cli, SupervisorCommand::ReloadCassy).destructive, "{cli:?} may restart its supervisor to reload");
        }
        assert!(!entry(Claude, SupervisorCommand::ReloadCassy).destructive);
        assert!(!entry(OpenCode, SupervisorCommand::ReloadCassy).destructive);
        assert!([Claude, Grok, Agy, OpenCode].into_iter().all(|cli| entry(cli, SupervisorCommand::Rewind).destructive));
        assert!(entry(Agy, SupervisorCommand::Rewind).confirm.is_some_and(|text| text.contains("reverts the file changes")));
        assert!(entry(Grok, SupervisorCommand::Rewind).confirm.is_some_and(|text| !text.contains("file")));
    }

    #[test]
    fn command_text_names_each_harness_by_its_display_name_never_its_internal_id() {
        for (cli, name) in [(Claude, "Claude Code"), (Codex, "Codex"), (Grok, "Grok"), (Agy, "Antigravity"), (OpenCode, "OpenCode")] {
            assert_eq!(cli.display_name(), name);
            let id = cli.backend().name();
            for entry in SupervisorCommand::entries(cli, TransportKind::Pty) {
                for text in [&entry.reason, &entry.confirm].into_iter().flatten() {
                    assert!(text.contains(name) && !text.contains(id), "{cli:?} {:?}: {text}", entry.id);
                }
            }
        }
    }
}
