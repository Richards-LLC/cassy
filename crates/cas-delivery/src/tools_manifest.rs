//! `.cas/tools.toml`: the one manifest of the tools agents use in a project.
//!
//! Each `[tools.<name>]` table states what the tool is for, how far each role
//! may use it, its one paved command and its level. Readers load it with
//! [`ToolsManifest::load`]; `cas tools init` seeds it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "tools.toml";

/// How far a role may use a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Not offered to the role; guards refuse it.
    #[default]
    None,
    /// Read-only calls on shared resources.
    Read,
    /// Full use of a disposable copy only.
    Copy,
    /// Mutates shared resources.
    Write,
}

/// How an agent reaches a tool. Declaration order is the climb: a higher
/// level is loaded or routed for the agent more directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// A command-line tool the agent runs; `paved` names the one command.
    #[default]
    Cli,
    /// A wrapper command Cassy ships for the tool.
    Paved,
    /// An MCP server behind the Cassy proxy.
    Proxied,
    /// An MCP server registered directly with the harness.
    Registered,
}

/// Access per role. A role the manifest does not name has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleAccess {
    #[serde(default)]
    pub supervisor: Access,
    #[serde(default)]
    pub worker: Access,
    #[serde(default)]
    pub verifier: Access,
    #[serde(default)]
    pub interactive: Access,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub surface: Level,
    /// The one command agents run, shown in the tool card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paved: Option<String>,
    /// The skill loaded on demand for the tool's body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// How a role at [`Access::Copy`] gets its copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_via: Option<String>,
    /// CLIs denied to workers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_cli: Vec<String>,
    /// MCP tool-name patterns denied to workers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_mcp: Vec<String>,
    /// Environment variable names withheld from roles below write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub access: RoleAccess,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsManifest {
    #[serde(default)]
    pub tools: BTreeMap<String, Tool>,
}

impl ToolsManifest {
    /// The manifest in `cas_dir`, or `None` when the project has none.
    pub fn load(cas_dir: &Path) -> anyhow::Result<Option<Self>> {
        let path = cas_dir.join(MANIFEST_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        toml::from_str(&text).map(Some).with_context(|| format!("parsing {}", path.display()))
    }
}
