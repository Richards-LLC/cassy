//! How Cassy talks to an interactive harness: its terminal screen (`pty`) or
//! the Agent Client Protocol (`acp`). Opt out of ACP per harness in `config.toml`:
//!
//! ```toml
//! [harness.antigravity]
//! transport = "pty"
//! ```
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Harnesses with an ACP adapter. Every other one runs on its terminal.
pub const ACP_HARNESSES: [&str; 2] = ["agy", "opencode"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    #[default]
    Pty,
    Acp,
}

impl TransportKind {
    pub fn default_for(harness: &str) -> Self {
        if ACP_HARNESSES.contains(&harness_id(harness)) {
            Self::Acp
        } else {
            Self::Pty
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pty => "pty",
            Self::Acp => "acp",
        }
    }
}

impl std::str::FromStr for TransportKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "pty" => Ok(Self::Pty),
            "acp" => Ok(Self::Acp),
            other => Err(format!("invalid harness transport {other:?}; use pty or acp")),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessSettings {
    pub transport: Option<TransportKind>,
}

/// The `[harness.<name>]` tables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HarnessConfig(BTreeMap<String, HarnessSettings>);

/// `antigravity` is the product name of the `agy` command.
fn harness_id(name: &str) -> &str {
    if name == "antigravity" { "agy" } else { name }
}

impl HarnessConfig {
    /// The transport chosen for `harness`. Refuses `acp` for a harness that has no adapter.
    pub fn transport(&self, harness: &str) -> Result<TransportKind, String> {
        let harness = harness_id(harness);
        let default = TransportKind::default_for(harness);
        let chosen = self.0.iter()
            .find(|(name, _)| harness_id(name) == harness)
            .and_then(|(_, settings)| settings.transport)
            .unwrap_or(default);
        if chosen == TransportKind::Acp && default == TransportKind::Pty {
            return Err(format!(
                "harness.{harness}.transport = \"acp\" is not available: Cassy speaks ACP to {} only. Set it to \"pty\"",
                ACP_HARNESSES.join(" and ")
            ));
        }
        Ok(chosen)
    }

    pub fn set_transport(&mut self, harness: &str, value: &str) -> Result<(), String> {
        let harness = harness_id(harness);
        let mut next = self.clone();
        next.0.retain(|name, _| harness_id(name) != harness);
        next.0.insert(harness.to_string(), HarnessSettings { transport: Some(value.parse()?) });
        next.transport(harness)?;
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_transport_defaults_and_overrides() {
        let mut config: HarnessConfig = serde_json::from_str(r#"{"antigravity":{}}"#).unwrap();
        for name in ACP_HARNESSES {
            assert_eq!(config.transport(name), Ok(TransportKind::Acp));
            config.set_transport(name, "pty").unwrap();
            assert_eq!(config.transport(name), Ok(TransportKind::Pty));
        }
        assert_eq!(config.transport("antigravity"), Ok(TransportKind::Pty));
        for name in ["claude", "codex", "grok"] {
            assert!(config.set_transport(name, "acp").is_err());
            assert_eq!(config.transport(name), Ok(TransportKind::Pty));
        }
    }
}
