//! `cas integrate violet` — one command that makes the Violet Slack
//! hub reachable from every project on a machine (task **cas-8fad**).
//!
//! ## What this replaces
//!
//! Before this command, reaching the hub meant hand-copying a gitignored
//! `.cas/proxy.toml` into each project plus hand-editing two harness config
//! files, so a second machine or a new teammate silently had no Slack path.
//! This command writes the registration **once, at machine scope**
//! (`~/.config/code-mode-mcp/config.toml`), which
//! [`cmcp_core::config::Config::load_merged`] already merges beneath a project
//! `.cas/proxy.toml` and `cas serve` already loads.
//!
//! ## Credential rule
//!
//! Every generated proxy or harness artifact references a credential by
//! environment variable **name** (`auth = "env:VIOLET_SLACK_TOKEN_<LABEL>"`,
//! `x-vercel-protection-bypass = "env:VIOLET_VERCEL_BYPASS"`). Provisioning
//! writes the values only to the private machine credentials file; a value is
//! never read into a report, printed, or embedded in an error. The only fact
//! this module publishes about a variable is [`EnvState`] — set, empty, or
//! unset.
//!
//! ## Seams
//!
//! [`EnvLookup`] and [`HubProbe`] are traits so the command and the doctor
//! check are exercised against a fake environment and a fake `tools/list`
//! rather than a live hub. [`MachinePaths`] is passed in for the same reason:
//! a test points it at a `tempdir` and asserts on real written files.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;
use serde::Serialize;

use cmcp_core::config::{
    Config as ProxyConfig, ServerConfig, VIOLET_BYPASS_HEADER, VIOLET_DEFAULT_BYPASS_ENV,
    VIOLET_SERVER, VIOLET_TOOLS, canonical_violet_credential_name, violet_compatibility,
    violet_credential_value, violet_hub_url,
};

use crate::cloud::{CloudConfig, DeviceConfig};

use super::fs as ifs;
use super::types::{IntegrationAction, IntegrationOutcome, IntegrationStatus, Platform};

mod credentials;
mod harness;
mod hub;
mod project_proxy;
#[cfg(test)]
mod tests;

#[cfg(feature = "mcp-proxy")]
pub(crate) use credentials::machine_credential_values;
pub(super) use credentials::update_machine_credentials;
pub use credentials::{MachinePaths, discover_claude_profiles};
#[cfg(feature = "mcp-proxy")]
pub use credentials::{
    load_machine_credentials_into_process_env, load_machine_credentials_into_process_env_except,
};
pub use hub::{
    HUB_BYPASS_ROUTE, HUB_CHANNEL_ROUTE, HUB_CLIENT_ISSUE, HUB_CLIENT_ROUTE, VERCEL_PROJECT,
};

use credentials::{
    ensure_profile_line, login_profile_path, profile_write_path, rename_legacy_credentials,
    write_credentials,
};
use harness::{
    annotate_codex_account, claude_entry_verdict, reconcile_claude_profile, register_claude,
    register_codex,
};
use hub::{
    ChannelRequest, CredentialValues, DeviceIdentity, ProcessBypassReader, ProcessDeviceIdentity,
    ProcessHubClient, ProcessSecretPrompt, provision_credentials, register_channel_mapping,
};
use project_proxy::{
    allowlist_source, canonical_entries, missing_probe_credentials, plan_project_proxy,
    probe_env_states, server_endpoint,
};

/// GH #1164: never `cas login`. Signing in does not mint a hub client token;
/// `cas integrate violet` does (and says so itself if minting needs a Cloud
/// session).
pub const CREDENTIALS_HINT: &str = "re-run `cas integrate violet`: it mints this machine's hub client token and \
     stores both values in the machine credentials file sourced by your login shell — see \
     docs/VIOLET_ONBOARDING.md";

// ---------------------------------------------------------------------------
// CLI surface
// ---------------------------------------------------------------------------

#[derive(Args, Debug, Clone, Default)]
pub struct VioletArgs {
    /// Environment variable holding this machine's hub bearer token.
    /// Defaults to `VIOLET_SLACK_TOKEN_<LABEL>`.
    #[arg(long, value_name = "NAME")]
    pub token_env: Option<String>,
    /// Environment variable holding the Vercel edge-protection bypass secret.
    #[arg(long, value_name = "NAME", default_value = VIOLET_DEFAULT_BYPASS_ENV)]
    pub bypass_env: String,
    /// Per-machine client label override (e.g. `LAPTOP`).
    #[arg(long, value_name = "LABEL")]
    pub label: Option<String>,
    /// Hub MCP endpoint. Only needed against a staging hub.
    #[arg(long, value_name = "URL", default_value = violet_hub_url())]
    pub url: String,
    /// Leave the Claude Code and Codex MCP registrations alone.
    #[arg(long)]
    pub no_harness: bool,
    /// Skip the authenticated `tools/list` receipt (offline setup).
    #[arg(long)]
    pub skip_verify: bool,
    /// Report what would change without writing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Map this Slack channel (name or C…/G… id) to this project, so Violet
    /// activity there wakes this project's supervisor. Violet must already be
    /// a member of the channel.
    #[arg(long, value_name = "CHANNEL")]
    pub channel: Option<String>,
    /// With --channel: take the channel over from the project it maps to now.
    #[arg(long, requires = "channel")]
    pub channel_replace: bool,
    /// Remove this project's mapping for a channel, by its C…/G… id.
    #[arg(long, value_name = "CHANNEL_ID", conflicts_with = "channel")]
    pub channel_remove: Option<String>,
}

impl VioletArgs {
    /// Bearer variable name: `--token-env` wins, then `--label`, then the
    /// hostname-derived label. A label is upper-cased and non-alphanumerics
    /// are folded to `_` so `my laptop` and `my-laptop` name the same variable.
    pub fn resolved_token_env(&self) -> String {
        if let Some(explicit) = self.token_env.as_deref().map(str::trim)
            && !explicit.is_empty()
        {
            return explicit.to_string();
        }
        let label = resolve_label(self.label.as_deref(), DeviceConfig::hostname().as_deref());
        self.resolved_token_env_for_label(&label)
    }

    fn resolved_token_env_for_label(&self, label: &str) -> String {
        if let Some(explicit) = self.token_env.as_deref().map(str::trim)
            && !explicit.is_empty()
        {
            return explicit.to_string();
        }
        format!("VIOLET_SLACK_TOKEN_{}", sanitize_label(label))
    }
}

fn sanitize_label(label: &str) -> String {
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn resolve_label(override_label: Option<&str>, hostname: Option<&str>) -> String {
    sanitize_label(
        override_label
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .or_else(|| hostname.map(str::trim).filter(|label| !label.is_empty()))
            .unwrap_or("unknown-host"),
    )
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// Read-only view of the process environment. Implementations return the
/// *value* only so emptiness can be distinguished from absence; callers must
/// reduce it to an [`EnvState`] before it reaches a report or the terminal.
pub trait EnvLookup {
    fn get(&self, name: &str) -> Option<String>;
}

pub struct ProcessEnv;

impl EnvLookup for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// Whether a named credential variable is usable, without revealing its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnvState {
    Set,
    /// Exported but empty — a distinct and common failure (a truncated
    /// credentials file line) that must not be reported as "unset".
    Empty,
    Unset,
}

impl EnvState {
    pub fn of(env: &dyn EnvLookup, name: &str) -> Self {
        match violet_credential_value(name, |candidate| env.get(candidate)) {
            Some(value) if !value.trim().is_empty() => Self::Set,
            Some(_) => Self::Empty,
            None => Self::Unset,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Empty => "set but empty",
            Self::Unset => "unset",
        }
    }

    pub fn is_usable(self) -> bool {
        matches!(self, Self::Set)
    }
}

/// Outcome of an authenticated `tools/list` against the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum ProbeOutcome {
    /// The hub answered with this exact tool list. `schema_problems` names
    /// every way the served `violet_post` input schema would be dropped or
    /// misread by a harness (see [`violet_post_schema_problems`]); empty when
    /// the schema is usable or the hub did not offer `violet_post`.
    Tools {
        tools: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        schema_problems: Vec<String>,
    },
    /// HTTP 401. Reported with header state only, never a value.
    Unauthorized,
    /// Any other transport failure, carrying the proxy's error code.
    Unreachable { code: String },
    /// Not attempted (`--skip-verify`, or a credential is missing).
    Skipped { reason: String },
}

/// An authenticated `tools/list` against the hub.
pub trait HubProbe {
    fn list_tools(&self, server: &ServerConfig) -> ProbeOutcome;
}

/// The hub tool whose input schema is checked by [`violet_post_schema_problems`].
pub const VIOLET_POST_TOOL: &str = "violet_post";

/// `kind` values every `violet_post` schema must offer. Without `edit` and
/// `delete`, agents send `kind=message` with a `message_id`, the hub rejects
/// it, and they conclude a post cannot be changed (GH #1051).
pub const VIOLET_POST_REQUIRED_KINDS: [&str; 5] = ["message", "file", "reaction", "edit", "delete"];

/// Name every way a served `violet_post` input schema would be dropped or
/// misread by a harness; empty means usable.
///
/// Claude Code and Codex register the hub as a direct HTTP MCP server, so
/// this schema reaches agents with no Cassy layer in between (cas-96c0).
/// Claude Code drops a tool whose schema has a top-level `anyOf`, `oneOf` or
/// `allOf`, which is how `violet_post` vanished from Claude sessions until
/// violet_ps#26. A missing `kind` enum, or one without `edit`/`delete`, is
/// how agents came to believe edits were impossible.
pub fn violet_post_schema_problems(schema: &serde_json::Value) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(root) = schema.as_object() else {
        return vec!["input schema is not a JSON object".to_string()];
    };
    if root.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        problems.push("input schema root is not type=object".to_string());
    }
    for combinator in ["anyOf", "oneOf", "allOf"] {
        if root.contains_key(combinator) {
            problems.push(format!(
                "input schema has a top-level {combinator}, so Claude Code drops the tool"
            ));
        }
    }
    let kinds: Option<Vec<&str>> = root
        .get("properties")
        .and_then(|properties| properties.get("kind"))
        .and_then(|kind| kind.get("enum"))
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect()
        });
    match kinds {
        None => problems.push("properties.kind is not an enum".to_string()),
        Some(kinds) => {
            let missing: Vec<&str> = VIOLET_POST_REQUIRED_KINDS
                .iter()
                .copied()
                .filter(|required| !kinds.contains(required))
                .collect();
            if !missing.is_empty() {
                problems.push(format!("kind enum lacks {}", missing.join(", ")));
            }
        }
    }
    problems
}

/// Live probe: passes the effective server unchanged to the proxy, which
/// resolves its authentication and header references in-process.
pub struct ProxyHubProbe;

impl HubProbe for ProxyHubProbe {
    fn list_tools(&self, server: &ServerConfig) -> ProbeOutcome {
        self.list_tools_with_timeout(server, std::time::Duration::from_secs(30))
    }
}

impl ProxyHubProbe {
    pub(super) fn list_tools_with_timeout(
        &self,
        server: &ServerConfig,
        limit: std::time::Duration,
    ) -> ProbeOutcome {
        use std::collections::HashMap;
        let server = server.clone();
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                return ProbeOutcome::Unreachable {
                    code: format!("runtime_unavailable: {error}"),
                };
            }
        };
        runtime.block_on(async move {
            tokio::time::timeout(limit, async move {
                let engine = match cmcp_core::ProxyEngine::from_configs(HashMap::from([(
                    VIOLET_SERVER.to_string(),
                    server,
                )]))
                .await
                {
                    Ok(engine) => engine,
                    Err(error) => {
                        return ProbeOutcome::Unreachable {
                            code: format!("{error}"),
                        };
                    }
                };
                let health = engine.health_snapshot().await;
                let record = health
                    .servers
                    .iter()
                    .find(|server| server.name == VIOLET_SERVER);
                let outcome = match record {
                    Some(server) if server.state == cmcp_core::UpstreamState::Healthy => {
                        let catalog = engine.catalog_entries_by_server().await;
                        let entries = catalog.get(VIOLET_SERVER).map(Vec::as_slice).unwrap_or(&[]);
                        let tools = entries.iter().map(|e| e.name.clone()).collect();
                        let schema_problems = entries
                            .iter()
                            .find(|e| e.name == VIOLET_POST_TOOL)
                            .map(|e| violet_post_schema_problems(&e.input_schema))
                            .unwrap_or_default();
                        ProbeOutcome::Tools {
                            tools,
                            schema_problems,
                        }
                    }
                    Some(server) => match server.last_error_code.as_deref() {
                        Some("authentication_required") => ProbeOutcome::Unauthorized,
                        Some(code) => ProbeOutcome::Unreachable {
                            code: code.to_string(),
                        },
                        None => ProbeOutcome::Unreachable {
                            code: "connection_failed".to_string(),
                        },
                    },
                    None => ProbeOutcome::Unreachable {
                        code: "not_configured".to_string(),
                    },
                };
                engine.shutdown().await;
                outcome
            })
            .await
            .unwrap_or_else(|_| ProbeOutcome::Unreachable {
                code: "update_probe_timeout".into(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteState {
    /// The file did not describe this registration; it now does.
    Written,
    /// Already byte-identical in effect; nothing was rewritten.
    AlreadyCurrent,
    /// Would be written, but `--dry-run` was requested.
    Planned,
    /// Deliberately not touched (`--no-harness`, or the path is unknown).
    Skipped,
}

impl WriteState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::AlreadyCurrent => "already current",
            Self::Planned => "planned (dry run)",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessEntry {
    pub harness: String,
    pub path: Option<PathBuf>,
    pub state: WriteState,
    /// Present when a harness registration could not be attempted.
    pub note: Option<String>,
}

/// What happened to the project `.cas/proxy.toml` that shadows the machine
/// registration, if this command found one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectProxyEntry {
    pub path: PathBuf,
    pub state: WriteState,
    /// What changed, or why nothing did. Always present: a file that can
    /// silently override machine policy is never reported by state alone.
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VioletReport {
    pub url: String,
    pub token_env: String,
    pub bypass_env: String,
    pub token_env_state: EnvState,
    pub bypass_env_state: EnvState,
    pub registration_path: PathBuf,
    pub registration: WriteState,
    pub credentials_path: PathBuf,
    pub credentials: WriteState,
    /// Canonical names whose installed-machine keys this run renamed in the
    /// credentials file. Names only; values are never reported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub renamed_credentials: Vec<String>,
    pub login_profile_path: Option<PathBuf>,
    pub login_profile: WriteState,
    /// Routes that will actually be admitted from here. A project
    /// `.cas/proxy.toml` *replaces* the machine allowlist rather than widening
    /// it, so when one is present this is its policy, not the machine's.
    pub allowlist: Vec<String>,
    /// The project file whose policy shadows the machine registration.
    pub project_proxy: Option<ProjectProxyEntry>,
    pub harnesses: Vec<HarnessEntry>,
    pub probe: ProbeOutcome,
    /// References required by the effective project/machine server.
    pub probe_env_states: Vec<(String, EnvState)>,
    /// How the hub's live tool list disagrees with the allowlist, if at all.
    pub drift: ToolDrift,
    /// Exact next command or edit, when the operator must do something.
    pub remedy: Option<String>,
}

impl VioletReport {
    pub fn credentials_ready(&self) -> bool {
        self.probe_env_states
            .iter()
            .all(|(_, state)| state.is_usable())
    }

    /// Green means: effective credential references usable, registration on disk, and
    /// the hub answered with exactly the allowlisted tools and a usable
    /// `violet_post` schema. A skipped probe is deliberately *not* green — an
    /// unverified setup has never been proven.
    pub fn is_green(&self) -> bool {
        self.credentials_ready()
            && matches!(
                self.registration,
                WriteState::Written | WriteState::AlreadyCurrent
            )
            && self.drift.is_empty()
            && matches!(&self.probe, ProbeOutcome::Tools { schema_problems, .. } if schema_problems.is_empty())
    }
}

// ---------------------------------------------------------------------------
// Core
// ---------------------------------------------------------------------------

/// Two very different disagreements between the hub and the allowlist.
///
/// They are kept apart because their consequences differ. A tool the hub
/// offers that no route admits means **every call to it is denied by policy**
/// — the release post fails. An allowlisted name the hub no longer offers is
/// **inert**: dispatch of the live tools still works, the entry is merely
/// stale. Collapsing the two would either cry wolf over harmless clutter or
/// bury a genuine outage inside a cosmetic one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct ToolDrift {
    /// Live hub tools with no allowlist route. Blocks dispatch.
    pub unallowlisted: Vec<String>,
    /// Allowlisted routes the hub no longer offers. Inert but stale.
    pub retired: Vec<String>,
}

impl ToolDrift {
    pub fn is_empty(&self) -> bool {
        self.unallowlisted.is_empty() && self.retired.is_empty()
    }

    /// True when something the operator needs is unreachable right now.
    pub fn blocks_dispatch(&self) -> bool {
        !self.unallowlisted.is_empty()
    }

    /// `source` is the file that actually holds the allowlist being compared.
    /// Naming it is not decoration: with a project `.cas/proxy.toml` in play
    /// the entries are in one of two files, and an operator who is not told
    /// which one edits the wrong one (cas-a0ab).
    pub fn describe(
        &self,
        live: &[String],
        allowlisted: &[String],
        source: Option<&Path>,
    ) -> String {
        let mut parts = Vec::new();
        if !self.unallowlisted.is_empty() {
            parts.push(format!(
                "hub offers un-allowlisted {} — calls to it are denied by policy",
                self.unallowlisted.join(", ")
            ));
        }
        if !self.retired.is_empty() {
            parts.push(format!(
                "allowlist still names retired {}",
                self.retired.join(", ")
            ));
        }
        let allowlist_label = match source {
            Some(path) => format!("allowlist in {}", path.display()),
            None => "allowlist".to_string(),
        };
        format!(
            "hub tool contract drifted: {} (hub: [{}]; {allowlist_label}: [{}])",
            parts.join("; "),
            sorted_unique(live).join(", "),
            sorted_unique(allowlisted).join(", ")
        )
    }
}

fn sorted_unique(values: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = values.iter().map(String::as_str).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Compare the hub's live tool list against the routes the registration
/// admits. Order-insensitive, so re-ordering a file is never reported as drift.
pub fn tool_drift(allowlisted: &[String], live: &[String]) -> ToolDrift {
    let expected = sorted_unique(allowlisted);
    // Only the canonical hub contract determines dispatch health. Deprecated
    // upstream aliases can disappear independently without affecting callers.
    let contract = violet_compatibility();
    let actual: Vec<_> = sorted_unique(live)
        .into_iter()
        .filter(|tool| {
            !contract
                .retired_tools
                .iter()
                .any(|retired| retired == *tool)
        })
        .collect();
    ToolDrift {
        unallowlisted: actual
            .iter()
            .filter(|tool| !expected.contains(tool))
            .map(|tool| (*tool).to_string())
            .collect(),
        retired: expected
            .iter()
            .filter(|tool| !actual.contains(tool))
            .map(|tool| (*tool).to_string())
            .collect(),
    }
}

/// Recommend integration only when this build can actually install the live
/// contract. A newer/custom hub needs an explicit policy edit instead of an
/// endless retry of the same canonical registration.
fn tool_drift_remedy(live: &[String], source: &Path) -> String {
    if tool_drift(&VIOLET_TOOLS.map(str::to_string), live).is_empty() {
        return "Run `cas integrate violet` to rewrite that file".to_string();
    }
    let contract = violet_compatibility();
    let routes = sorted_unique(live)
        .into_iter()
        .filter(|tool| !contract.retired_tools.iter().any(|retired| retired == tool))
        .map(|tool| format!("\"{VIOLET_SERVER}.{tool}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Review the hub's tools/list. Edit the Violet routes in {} to [{}], \
         preserving unrelated allowlist entries",
        source.display(),
        routes
    )
}

/// Run the registration/reconciliation portion of the integration. Pure with
/// respect to its seams: every filesystem write goes through `paths` and
/// `project_proxy`, every credential fact through `env`, and the only network
/// call through `probe`. Production [`execute`] provisions credentials first.
///
/// `project_proxy` is the project's `.cas/proxy.toml` when the caller resolved
/// one. It is repaired, not merely reported: rewriting only the machine file
/// while a project file keeps the retired routes authoritative is what made
/// this command's own "already configured" receipt a lie (cas-a0ab).
pub fn run(
    args: &VioletArgs,
    project_proxy: Option<&Path>,
    paths: &MachinePaths,
    env: &dyn EnvLookup,
    probe: &dyn HubProbe,
) -> Result<VioletReport> {
    run_with_credentials(args, project_proxy, paths, env, probe, None)
}

// gate-audit[skip_verify]: selector Controls an optional connection verification probe after credential provisioning; service permissions remain enforced.
fn run_with_credentials(
    args: &VioletArgs,
    project_proxy: Option<&Path>,
    paths: &MachinePaths,
    env: &dyn EnvLookup,
    probe: &dyn HubProbe,
    credentials: Option<&CredentialValues>,
) -> Result<VioletReport> {
    let token_env = args.resolved_token_env();
    let bypass_env = args.bypass_env.trim().to_string();
    anyhow::ensure!(
        !token_env.is_empty() && !bypass_env.is_empty(),
        "--token-env and --bypass-env must name environment variables"
    );

    let token_env_state = EnvState::of(env, &token_env);
    let bypass_env_state = EnvState::of(env, &bypass_env);
    let login_profile_path = paths
        .login_profile
        .as_deref()
        .map(profile_write_path)
        .transpose()?;

    // Rename before writing so a provisioned value replaces the renamed line
    // instead of leaving a legacy duplicate behind.
    let renamed_credentials = rename_legacy_credentials(&paths.credentials_file, args.dry_run)
        .with_context(|| format!("renaming keys in {}", paths.credentials_file.display()))?;
    let (credentials_state, profile_state) = match credentials {
        Some(_values) if args.dry_run => (WriteState::Planned, WriteState::Planned),
        Some(values) => {
            let changed = write_credentials(
                &paths.credentials_file,
                &token_env,
                &values.token,
                &bypass_env,
                &values.bypass,
            )
            .with_context(|| format!("writing {}", paths.credentials_file.display()))?;
            let credentials_state = if changed {
                WriteState::Written
            } else {
                WriteState::AlreadyCurrent
            };
            let profile_state = match login_profile_path.as_deref() {
                Some(profile) => {
                    let changed = ensure_profile_line(profile, &paths.credentials_file)
                        .with_context(|| format!("writing {}", profile.display()))?;
                    if changed {
                        WriteState::Written
                    } else {
                        WriteState::AlreadyCurrent
                    }
                }
                None => WriteState::Skipped,
            };
            (credentials_state, profile_state)
        }
        None => (WriteState::Skipped, WriteState::Skipped),
    };
    let credentials_state = match credentials_state {
        WriteState::Skipped | WriteState::AlreadyCurrent if !renamed_credentials.is_empty() => {
            if args.dry_run {
                WriteState::Planned
            } else {
                WriteState::Written
            }
        }
        state => state,
    };

    // The registration is written even when a variable is missing: it names
    // variables, holds no secret, and having it on disk is what makes the
    // remedy a one-line credentials-file edit instead of a second setup pass.
    let mut config = ProxyConfig::load_from(&paths.user_proxy)
        .with_context(|| format!("reading {}", paths.user_proxy.display()))?;
    let changed = config.ensure_violet_registration(&args.url, &token_env, &bypass_env);
    let registration = if !changed {
        WriteState::AlreadyCurrent
    } else if args.dry_run {
        WriteState::Planned
    } else {
        config
            .save_to(&paths.user_proxy)
            .with_context(|| format!("writing {}", paths.user_proxy.display()))?;
        WriteState::Written
    };

    // The project file is reconciled *after* the machine registration, so a
    // file this command refuses to edit still leaves a correct machine file
    // behind, and the error names the one path an operator must repair.
    let machine_server = config.servers.get(VIOLET_SERVER).cloned();
    let project = match project_proxy.filter(|path| ifs::is_regular_file(path)) {
        Some(path) => {
            let plan = plan_project_proxy(path, machine_server.as_ref())?;
            let state = match &plan.rewritten {
                // Not ours to edit vs. ours and already right: an operator who
                // sees "skipped" must be able to tell which one happened.
                None if plan.shadows_without_routes => WriteState::Skipped,
                None => WriteState::AlreadyCurrent,
                Some(_) if args.dry_run => WriteState::Planned,
                Some(text) => {
                    ifs::atomic_write_create_dirs(path, text)
                        .with_context(|| format!("writing {}", path.display()))?;
                    WriteState::Written
                }
            };
            Some((
                ProjectProxyEntry {
                    path: path.to_path_buf(),
                    state,
                    note: plan.note.clone(),
                },
                plan,
            ))
        }
        None => None,
    };

    // What this project will actually dispatch: the project file when one
    // governs policy here, the machine registration otherwise.
    let allowlist = match &project {
        Some((_, plan)) => plan.effective_tools.clone(),
        None => config.violet_allowlisted_tools(),
    };

    let mut harnesses = if args.no_harness {
        let mut harnesses = vec![HarnessEntry {
            harness: "claude-code".to_string(),
            path: paths.claude_json.clone(),
            state: WriteState::Skipped,
            note: Some("--no-harness".to_string()),
        }];
        let codex_configs = if paths.codex_account_configs.is_empty() {
            paths
                .codex_config
                .iter()
                .chain(&paths.codex_profiles)
                .cloned()
                .collect::<Vec<_>>()
        } else {
            paths.codex_account_configs.clone()
        };
        if codex_configs.is_empty() {
            harnesses.push(HarnessEntry {
                harness: "codex".to_string(),
                path: None,
                state: WriteState::Skipped,
                note: Some("--no-harness".to_string()),
            });
        }
        for (index, path) in codex_configs.into_iter().enumerate() {
            harnesses.push(annotate_codex_account(
                HarnessEntry {
                    harness: "codex".to_string(),
                    path: Some(path),
                    state: WriteState::Skipped,
                    note: Some("--no-harness".to_string()),
                },
                paths.codex_account_configs.get(index).map(PathBuf::as_path),
                false,
            ));
        }
        harnesses
    } else {
        let mut harnesses = vec![register_claude(
            paths.claude_json.as_deref(),
            &args.url,
            &token_env,
            &bypass_env,
            args.dry_run,
        )];
        // GH #1164: other Claude account profiles that already register the
        // hub are reconciled too; one this command never looked at kept a
        // stale entry Claude Code then used.
        harnesses.extend(paths.claude_profiles.iter().filter_map(|profile| {
            reconcile_claude_profile(profile, &args.url, &token_env, &bypass_env, args.dry_run)
        }));
        let mut named_targets = std::collections::HashSet::new();
        let codex_configs = paths.codex_config.iter().chain(&paths.codex_profiles);
        if paths.codex_config.is_none() {
            harnesses.push(register_codex(
                None,
                &args.url,
                &token_env,
                &bypass_env,
                args.dry_run,
            ));
        }
        for (index, path) in codex_configs.enumerate() {
            let entry =
                register_codex(Some(path), &args.url, &token_env, &bypass_env, args.dry_run);
            harnesses.push(annotate_codex_account(
                entry,
                paths.codex_account_configs.get(index).map(PathBuf::as_path),
                named_targets.insert(path),
            ));
        }
        harnesses
    };

    let probe_server = project
        .as_ref()
        .and_then(|(_, plan)| plan.server_override.as_ref())
        .or(machine_server.as_ref())
        .context("Violet server registration is missing")?;
    let probe_env_states = probe_env_states(probe_server, env);
    let missing = missing_probe_credentials(&probe_env_states);
    let probe_outcome = if args.skip_verify {
        ProbeOutcome::Skipped {
            reason: "--skip-verify".to_string(),
        }
    } else if !missing.is_empty() {
        ProbeOutcome::Skipped {
            reason: format!("Set {}", missing.join(" and ")),
        }
    } else if args.dry_run {
        ProbeOutcome::Skipped {
            reason: "--dry-run".to_string(),
        }
    } else {
        probe.list_tools(probe_server)
    };

    // GH #1164: "already current" is a structural claim about one file. Each
    // claude-code entry carries the authenticated tools/list verdict for the
    // registration it now holds (this machine's url, bearer and bypass
    // references), so a rejected bearer is never reported as merely current.
    let override_url = project
        .as_ref()
        .and_then(|(_, plan)| plan.server_override.as_ref())
        .map(|server| server_endpoint(server).to_string());
    let verdict = claude_entry_verdict(
        &probe_outcome,
        override_url.as_deref(),
        &args.url,
        &token_env,
    );
    for harness in harnesses.iter_mut().filter(|harness| {
        harness.harness == "claude-code"
            && matches!(
                harness.state,
                WriteState::Written | WriteState::AlreadyCurrent | WriteState::Planned
            )
    }) {
        harness.note = Some(match harness.note.take() {
            Some(note) => format!("{note}; {verdict}"),
            None => verdict.clone(),
        });
    }

    // After a successful write the allowlist is exactly the constant, so any
    // drift here means the hub itself moved — worth reporting either way.
    let source = allowlist_source(
        project.as_ref().map(|(entry, _)| entry.path.as_path()),
        &paths.user_proxy,
    );
    let (drift, drift_message) = match &probe_outcome {
        ProbeOutcome::Tools { tools, .. } => {
            let drift = tool_drift(&allowlist, tools);
            let message =
                (!drift.is_empty()).then(|| drift.describe(tools, &allowlist, Some(source)));
            (drift, message)
        }
        _ => (ToolDrift::default(), None),
    };

    // Drift that survives this command needs a different sentence from drift
    // this command just fixed: re-running cannot widen a project policy that
    // deliberately names no hub route.
    let shadowed_without_routes = project
        .as_ref()
        .filter(|(_, plan)| plan.shadows_without_routes)
        .map(|(entry, _)| entry.path.clone());
    let drift_remedy = drift_message
        .as_deref()
        .map(|drift| match &shadowed_without_routes {
            Some(path) => format!(
                "{drift}. {} is authoritative for dispatch policy here and names no \
                 {VIOLET_SERVER} route: add {} to its allowlist",
                path.display(),
                canonical_entries()
                    .iter()
                    .map(|entry| format!("\"{entry}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None => {
                let live = match &probe_outcome {
                    ProbeOutcome::Tools { tools, .. } => tools.as_slice(),
                    _ => unreachable!("only a tools/list result can report drift"),
                };
                format!("{drift}. {}", tool_drift_remedy(live, source))
            }
        });

    let override_path = project
        .as_ref()
        .filter(|(_, plan)| plan.server_override.is_some())
        .map(|(entry, _)| entry.path.clone());
    let bearer_env = server_bearer_env(probe_server).unwrap_or_else(|| token_env.clone());
    let remedy = build_remedy(
        &probe_env_states,
        &probe_outcome,
        drift_remedy,
        &RemedyContext {
            override_path: override_path.as_deref(),
            endpoint: server_endpoint(probe_server),
            bearer_env: &bearer_env,
            credentials_file: &paths.credentials_file,
        },
    );

    Ok(VioletReport {
        url: server_endpoint(probe_server).to_string(),
        token_env,
        bypass_env,
        token_env_state,
        bypass_env_state,
        registration_path: paths.user_proxy.clone(),
        registration,
        credentials_path: paths.credentials_file.clone(),
        credentials: credentials_state,
        renamed_credentials,
        login_profile_path,
        login_profile: profile_state,
        allowlist,
        project_proxy: project.map(|(entry, _)| entry),
        harnesses,
        probe: probe_outcome,
        probe_env_states,
        drift,
        remedy,
    })
}

/// What the remedy needs to name the right fix (GH #1164).
struct RemedyContext<'a> {
    /// The project file whose distinct-URL `[servers.violet]` override is the
    /// effective server, if any. Cassy never mints the tokens it names.
    override_path: Option<&'a Path>,
    endpoint: &'a str,
    /// The variable holding the effective server's bearer.
    bearer_env: &'a str,
    credentials_file: &'a Path,
}

/// The bearer variable an `auth = "env:NAME"` registration references.
fn server_bearer_env(server: &ServerConfig) -> Option<String> {
    match server {
        ServerConfig::Http { auth, .. } | ServerConfig::Sse { auth, .. } => auth
            .as_deref()
            .and_then(|auth| auth.strip_prefix("env:"))
            .map(str::to_string),
        ServerConfig::Stdio { .. } => None,
    }
}

// gate-audit[override_path]: selector Config file path in an integration diagnostic; no request is admitted.
fn build_remedy(
    env_states: &[(String, EnvState)],
    probe: &ProbeOutcome,
    drift: Option<String>,
    context: &RemedyContext<'_>,
) -> Option<String> {
    let missing = missing_probe_credentials(env_states);
    if !missing.is_empty() {
        return Some(match context.override_path {
            Some(path) => format!(
                "Set {}: the [servers.{VIOLET_SERVER}] override in {} names it for {}, and Cassy \
                 does not mint it. Export it in this shell, or delete that block to use this \
                 machine's registration",
                missing.join(" and "),
                path.display(),
                context.endpoint
            ),
            None => format!("Set {}; {CREDENTIALS_HINT}", missing.join(" and ")),
        });
    }
    if let Some(drift) = drift {
        return Some(drift);
    }
    match probe {
        ProbeOutcome::Tools {
            schema_problems, ..
        } if !schema_problems.is_empty() => Some(schema_problem_remedy(schema_problems)),
        ProbeOutcome::Unauthorized => Some(match context.override_path {
            Some(path) => format!(
                "The hub rejected the bearer in {} (HTTP 401; Authorization: Bearer <set>), named \
                 by the [servers.{VIOLET_SERVER}] override in {}. Replace that token, or delete \
                 the block to use this machine's registration.",
                context.bearer_env,
                path.display()
            ),
            None => rejected_bearer_remedy(context.bearer_env, context.credentials_file),
        }),
        ProbeOutcome::Unreachable { code } => Some(format!(
            "The hub did not answer ({code}). Check connectivity, then re-run \
             `cas integrate violet`."
        )),
        _ => None,
    }
}

/// GH #1164: a hub client token the hub rejects is revoked or invalid. Signing
/// in again does not replace it, and `cas integrate violet` keeps an existing
/// token, so it must be removed before a re-run mints a new client.
fn rejected_bearer_remedy(bearer_env: &str, credentials_file: &Path) -> String {
    format!(
        "The hub rejected the bearer in {bearer_env} (HTTP 401; Authorization: Bearer <set>): \
         this hub client token is revoked or invalid. Unset {bearer_env}, delete its line from \
         {}, then re-run `cas integrate violet` to mint a new hub client.",
        credentials_file.display()
    )
}

/// The hub, not Cassy, owns the `violet_post` schema: harnesses receive it
/// directly, so the only remedy is a hub fix.
fn schema_problem_remedy(problems: &[String]) -> String {
    format!(
        "The hub serves an unusable {VIOLET_POST_TOOL} schema: {}. Harnesses receive it \
         directly from the hub, so report it in Richards-LLC/violet_ps (see violet_ps#26).",
        problems.join("; ")
    )
}

// ---------------------------------------------------------------------------
// Doctor
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorSeverity {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorRow {
    pub severity: DoctorSeverity,
    pub message: String,
}

/// Read-only status for `cas doctor`. Never writes, never prompts.
///
/// `project_proxy` is the project's `.cas/proxy.toml` when it exists. Because
/// a project file *replaces* rather than widens the machine allowlist, a
/// project that declares its own policy and omits the hub routes is reported
/// as the concrete failure it is, with the routes to add.
pub fn doctor_row(
    project_proxy: Option<&Path>,
    paths: &MachinePaths,
    env: &dyn EnvLookup,
    probe: &dyn HubProbe,
) -> DoctorRow {
    let merged =
        match ProxyConfig::load_merged_with_sources_from(Some(&paths.user_proxy), project_proxy) {
            Ok((config, _)) => config,
            Err(_) => {
                return DoctorRow {
                    severity: DoctorSeverity::Error,
                    message: format!(
                        "proxy configuration could not be read (user: {}{}). Repair it, then run \
                     `cas integrate violet`",
                        paths.user_proxy.display(),
                        project_proxy
                            .map(|path| format!("; project: {}", path.display()))
                            .unwrap_or_default()
                    ),
                };
            }
        };

    let Some(server) = merged.servers.get(VIOLET_SERVER) else {
        return DoctorRow {
            severity: DoctorSeverity::Warning,
            message: format!(
                "not registered on this machine ({} has no {VIOLET_SERVER} server). Run \
                 `cas integrate violet`",
                paths.user_proxy.display()
            ),
        };
    };
    let token_env = match server {
        ServerConfig::Http { auth, .. } | ServerConfig::Sse { auth, .. } => {
            auth.as_deref().and_then(|auth| auth.strip_prefix("env:"))
        }
        ServerConfig::Stdio { .. } => None,
    };
    let Some(token_env) = token_env else {
        return DoctorRow {
            severity: DoctorSeverity::Error,
            message: format!(
                "the {VIOLET_SERVER} registration does not reference its bearer by \
                 environment-variable name. Run `cas integrate violet` to rewrite it as an \
                 env: reference"
            ),
        };
    };
    let states = probe_env_states(server, env);
    let endpoint = server_endpoint(server);
    let token_state = EnvState::of(env, token_env);
    let allowlist = merged.violet_allowlisted_tools();

    if allowlist.is_empty() {
        let where_from = project_proxy
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| paths.user_proxy.display().to_string());
        return DoctorRow {
            severity: DoctorSeverity::Error,
            message: format!(
                "{token_env} is {}, but no {VIOLET_SERVER} route is allowlisted: {where_from} \
                 is authoritative for dispatch policy and names none. Run `cas integrate \
                 violet` for a machine without a project proxy file, or add {} to that \
                 file's allowlist",
                token_state.as_str(),
                VIOLET_TOOLS
                    .iter()
                    .map(|tool| format!("\"{VIOLET_SERVER}.{tool}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
    }

    let missing = missing_probe_credentials(&states);
    if !missing.is_empty() {
        return DoctorRow {
            severity: DoctorSeverity::Error,
            message: format!("hub {endpoint}: {}; {CREDENTIALS_HINT}", missing.join(", ")),
        };
    }
    let credentials = states
        .iter()
        .map(|(name, _)| format!("{name} set"))
        .collect::<Vec<_>>()
        .join(", ");

    match probe.list_tools(server) {
        ProbeOutcome::Tools {
            tools,
            schema_problems,
        } => {
            let drift = tool_drift(&allowlist, &tools);
            if !schema_problems.is_empty() {
                // Claude Code drops a tool it cannot read, so a broken schema
                // is an outage for every Claude session even though the
                // tool list itself looks right.
                DoctorRow {
                    severity: DoctorSeverity::Error,
                    message: format!(
                        "hub {endpoint}: {}",
                        schema_problem_remedy(&schema_problems)
                    ),
                }
            } else if drift.is_empty() {
                DoctorRow {
                    severity: DoctorSeverity::Ok,
                    message: format!(
                        "registered ({credentials}); hub {endpoint} reachable and bearer accepted, \
                         answered with {} tool(s): {}; `cas violet post|thread|read` ready",
                        tools.len(),
                        tools.join(", ")
                    ),
                }
            } else {
                // Which file the stale entries live in is the whole
                // remediation: a project `.cas/proxy.toml` replaces the
                // machine allowlist, so "run the command" was a false remedy
                // until the command learned to rewrite that file too
                // (cas-a0ab).
                let source = allowlist_source(project_proxy, &paths.user_proxy);
                DoctorRow {
                    // A hub tool nothing admits is a live outage; a stale entry
                    // for a tool the hub retired is only clutter, so it must
                    // not turn `cas doctor` red for a machine that can post
                    // perfectly well right now.
                    severity: if drift.blocks_dispatch() {
                        DoctorSeverity::Error
                    } else {
                        DoctorSeverity::Warning
                    },
                    message: format!(
                        "{} (hub: {endpoint}). {}",
                        drift.describe(&tools, &allowlist, Some(source)),
                        tool_drift_remedy(&tools, source),
                    ),
                }
            }
        }
        ProbeOutcome::Unauthorized => DoctorRow {
            severity: DoctorSeverity::Error,
            message: format!(
                "hub {endpoint} rejected this machine (HTTP 401 invalid_token; Authorization: Bearer \
                 <set>): the bearer is bad, so `cas violet` cannot post. {}",
                rejected_bearer_remedy(token_env, &paths.credentials_file)
            ),
        },
        ProbeOutcome::Unreachable { code } => DoctorRow {
            severity: DoctorSeverity::Warning,
            message: format!(
                "registered, but {} (hub: {endpoint}), so `cas violet` cannot reach it; run `cas integrate violet` once connectivity is back",
                probe_failure_detail(&code)
            ),
        },
        ProbeOutcome::Skipped { reason } => DoctorRow {
            severity: DoctorSeverity::Warning,
            message: format!("registered, but not verified ({reason}; hub: {endpoint})"),
        },
    }
}

fn probe_failure_detail(code: &str) -> String {
    let Some(name) = code.strip_prefix("missing_credential_env:") else {
        return format!("the hub did not answer ({code})");
    };
    if name.is_empty()
        || name.len() > 256
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return "a credential environment variable is unset".to_string();
    }
    format!("credential environment variable {name} is unset")
}

// ---------------------------------------------------------------------------
// Command entry point
// ---------------------------------------------------------------------------

/// The project `.cas/proxy.toml` that governs dispatch where this command was
/// invoked, resolved by the same ancestor walk the proxy loader uses so the
/// command repairs the very file `cas doctor` reads.
fn project_proxy_path() -> Option<PathBuf> {
    let path = crate::store::detect::find_cas_root()
        .ok()?
        .join("proxy.toml");
    ifs::is_regular_file(&path).then_some(path)
}

/// A default integration refresh keeps this machine's credential references,
/// spelled with their canonical `VIOLET_*` names: the same run renames the
/// credentials-file keys they expand from. Explicit --label/--token-env select
/// a new registration intentionally.
fn existing_machine_env_names(paths: &MachinePaths, url: &str) -> Result<Option<(String, String)>> {
    Ok(
        registered_machine_env_names(paths, url)?.map(|(token, bypass)| {
            (
                canonical_violet_credential_name(&token),
                canonical_violet_credential_name(&bypass),
            )
        }),
    )
}

// gate-audit[bypass]: selector Names a credential environment key; no policy check is waived.
fn registered_machine_env_names(
    paths: &MachinePaths,
    url: &str,
) -> Result<Option<(String, String)>> {
    let mut config = ProxyConfig::load_from(&paths.user_proxy)?;
    config.retire_legacy_hub_registration();
    if config
        .servers
        .get(VIOLET_SERVER)
        .is_some_and(|server| server_endpoint(server) == url)
        && let Some((Some(token), Some(bypass))) = config.violet_env_names()
    {
        return Ok(Some((token, bypass)));
    }
    if let Some(path) = paths
        .claude_json
        .as_deref()
        .filter(|path| ifs::is_regular_file(path))
    {
        let mut doc: serde_json::Value = serde_json::from_str(&ifs::read_capped(path)?)?;
        super::violet_retirement::retire_claude_entry(&mut doc);
        let entry = &doc["mcpServers"][VIOLET_SERVER];
        if entry["url"].as_str() == Some(url) {
            let token = entry["headers"]["Authorization"]
                .as_str()
                .and_then(|text| text.strip_prefix("Bearer ${"))
                .and_then(|text| text.strip_suffix('}'));
            let bypass = entry["headers"][VIOLET_BYPASS_HEADER]
                .as_str()
                .and_then(|text| text.strip_prefix("${"))
                .and_then(|text| text.strip_suffix('}'));
            if let (Some(token), Some(bypass)) = (token, bypass) {
                return Ok(Some((token.into(), bypass.into())));
            }
        }
    }
    for path in paths
        .codex_config
        .iter()
        .chain(&paths.codex_profiles)
        .filter(|path| ifs::is_regular_file(path))
    {
        let raw = ifs::read_capped(path)?;
        // Registration reports a malformed account as skipped with its name;
        // credential discovery must not stop before healthy accounts are visited.
        let Ok(mut doc) = raw.parse::<toml_edit::DocumentMut>() else {
            continue;
        };
        super::violet_retirement::retire_codex_entry(&mut doc);
        if let Some(entry) = doc
            .get("mcp_servers")
            .and_then(|servers| servers.get(VIOLET_SERVER))
            && entry.get("url").and_then(|value| value.as_str()) == Some(url)
        {
            let token = entry
                .get("bearer_token_env_var")
                .and_then(|value| value.as_str());
            let bypass = entry
                .get("env_http_headers")
                .and_then(|headers| headers.get(VIOLET_BYPASS_HEADER))
                .and_then(|value| value.as_str());
            if let (Some(token), Some(bypass)) = (token, bypass) {
                return Ok(Some((token.into(), bypass.into())));
            }
        }
    }
    Ok(None)
}

// gate-audit[bypass_env]: selector Selects the credential key used by the configured service; authorization remains at the service.
pub fn execute(args: &VioletArgs, json: bool, full: bool) -> Result<IntegrationOutcome> {
    if !args.dry_run && !args.no_harness {
        super::violet_retirement::retire_installed_hub(project_proxy_path().as_deref())?;
    }
    let env = ProcessEnv;
    let paths = MachinePaths::from_env(&env)?;
    let project_proxy = project_proxy_path();
    let device = ProcessDeviceIdentity;
    let label = resolve_label(args.label.as_deref(), device.hostname().as_deref());
    let mut effective_args = args.clone();
    effective_args.label = Some(label);
    if args.token_env.is_none()
        && args.label.is_none()
        && let Some((token, bypass)) = existing_machine_env_names(&paths, &args.url)?
    {
        effective_args.token_env = Some(token);
        if args.bypass_env == VIOLET_DEFAULT_BYPASS_ENV {
            effective_args.bypass_env = bypass;
        }
    }
    let credentials = if args.dry_run {
        Some((
            effective_args
                .label
                .clone()
                .unwrap_or_else(|| "UNKNOWN_HOST".to_string()),
            CredentialValues {
                token: String::new(),
                bypass: String::new(),
            },
        ))
    } else {
        let hub = ProcessHubClient;
        let vercel = ProcessBypassReader;
        let prompt = ProcessSecretPrompt;
        let provisioned =
            provision_credentials(&effective_args, &env, &hub, &vercel, &prompt, &device)?;
        effective_args.label = Some(provisioned.0.clone());
        Some(provisioned)
    };
    let credential_values = credentials.as_ref().map(|(_, values)| values);
    if !args.dry_run {
        if let Some(values) = credential_values {
            // The probe and generated harnesses use env-name references, while
            // this process must verify the freshly provisioned values immediately.
            unsafe {
                std::env::set_var(&effective_args.resolved_token_env(), &values.token);
                std::env::set_var(&effective_args.bypass_env, &values.bypass);
            }
        }
    }
    let report = run_with_credentials(
        &effective_args,
        project_proxy.as_deref(),
        &paths,
        &env,
        &ProxyHubProbe,
        credential_values,
    )?;

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }

    // cas-a897: map (or unmap) a Slack channel for push wakes. Runs after the
    // registration so a refusal here never leaves the machine half-registered.
    let channel_line = if args.dry_run {
        args.channel
            .as_ref()
            .map(|channel| format!("channel mapping: would map {channel} (dry run)"))
    } else {
        let cloud_token = CloudConfig::load_effective()
            .token
            .filter(|token| !token.trim().is_empty());
        let project_id = crate::store::find_cas_root()
            .ok()
            .and_then(|cas_root| crate::cloud::resolve_canonical_id(&cas_root));
        register_channel_mapping(
            &ChannelRequest::from_args(args),
            &args.url,
            cloud_token.as_deref(),
            project_id.as_deref(),
            &ProcessHubClient,
        )?
    };

    // "Already configured" is a claim about dispatch, not about one file: a
    // project proxy this run had to repair means the machine was *not*
    // already configured, however untouched the machine file was.
    let changed_anything =
        |state: WriteState| matches!(state, WriteState::Written | WriteState::Planned);
    let wrote_anything = changed_anything(report.registration)
        || changed_anything(report.credentials)
        || changed_anything(report.login_profile)
        || report
            .project_proxy
            .as_ref()
            .is_some_and(|entry| changed_anything(entry.state))
        || report
            .harnesses
            .iter()
            .any(|harness| changed_anything(harness.state));
    let status = if !report.credentials_ready() || !report.drift.is_empty() {
        IntegrationStatus::Stale
    } else {
        match &report.probe {
            ProbeOutcome::Unauthorized | ProbeOutcome::Unreachable { .. } => {
                IntegrationStatus::TransportError
            }
            _ if wrote_anything => IntegrationStatus::Configured,
            _ => IntegrationStatus::AlreadyConfigured,
        }
    };

    let mut outcome = IntegrationOutcome::new(Platform::Violet, IntegrationAction::Init, status);
    outcome.summary.push(format!("hub: {}", report.url));
    if let Some(line) = channel_line {
        outcome.summary.push(line);
    }
    outcome.summary.push(format!(
        "credentials: {}",
        report
            .probe_env_states
            .iter()
            .map(|(name, state)| format!("{name} {}", state.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    outcome.summary.push(format!(
        "credentials file: {} ({}){}",
        report.credentials.as_str(),
        report.credentials_path.display(),
        if report.renamed_credentials.is_empty() {
            String::new()
        } else {
            format!(
                "; keys renamed to {}",
                report.renamed_credentials.join(", ")
            )
        }
    ));
    if let Some(profile) = &report.login_profile_path {
        outcome.summary.push(format!(
            "login profile: {} ({})",
            report.login_profile.as_str(),
            profile.display()
        ));
    }
    outcome.summary.push(format!(
        "machine registration: {} ({})",
        report.registration.as_str(),
        report.registration_path.display()
    ));
    outcome
        .summary
        .push(format!("allowlist: {}", report.allowlist.join(", ")));
    if let Some(entry) = &report.project_proxy {
        outcome.summary.push(format!(
            "project proxy: {} ({}) — {}",
            entry.state.as_str(),
            entry.path.display(),
            entry.note
        ));
    }
    for harness in &report.harnesses {
        if harness.harness == "codex"
            && harness.path.is_none()
            && harness.note.as_deref() == Some("no account")
        {
            outcome.summary.push("codex: no account".to_string());
            continue;
        }
        outcome.summary.push(format!(
            "{}: {}{}",
            harness.harness,
            harness.state.as_str(),
            harness
                .note
                .as_deref()
                .map(|note| format!(" ({note})"))
                .unwrap_or_default()
        ));
    }
    match &report.probe {
        ProbeOutcome::Tools {
            tools,
            schema_problems,
        } => {
            outcome.summary.push(format!(
                "authenticated tools/list: {} tool(s): {}",
                tools.len(),
                tools.join(", ")
            ));
            if !schema_problems.is_empty() {
                outcome.summary.push(format!(
                    "{VIOLET_POST_TOOL} schema: {}",
                    schema_problems.join("; ")
                ));
            }
        }
        ProbeOutcome::Unauthorized => outcome.summary.push(
            "authenticated tools/list: refused (HTTP 401; Authorization: Bearer <set>)".to_string(),
        ),
        ProbeOutcome::Unreachable { code } => outcome
            .summary
            .push(format!("authenticated tools/list: unreachable ({code})")),
        ProbeOutcome::Skipped { reason } => outcome
            .summary
            .push(format!("authenticated tools/list: skipped ({reason})")),
    }
    if let Some(remedy) = &report.remedy {
        outcome.summary.push(format!("next: {remedy}"));
    }
    if matches!(report.registration, WriteState::Written) {
        outcome.files.push(report.registration_path.clone());
    }
    if matches!(report.credentials, WriteState::Written) {
        outcome.files.push(report.credentials_path.clone());
    }
    if matches!(report.login_profile, WriteState::Written)
        && let Some(path) = &report.login_profile_path
    {
        outcome.files.push(path.clone());
    }
    if let Some(entry) = &report.project_proxy
        && matches!(entry.state, WriteState::Written)
    {
        outcome.files.push(entry.path.clone());
    }
    for harness in &report.harnesses {
        if matches!(harness.state, WriteState::Written)
            && let Some(path) = &harness.path
        {
            outcome.files.push(path.clone());
        }
    }

    // Refuse loudly on a rejected credential so a scripted setup fails here
    // rather than at the first release post.
    if matches!(report.probe, ProbeOutcome::Unauthorized) {
        if !json {
            super::render_summary(&outcome.summary, full)?;
        }
        anyhow::bail!(
            "Violet refused this machine's credential (HTTP 401). Nothing was verified; the \
             registration on disk still names {} and holds no secret.",
            report.token_env
        );
    }
    Ok(outcome)
}

/// Convenience used by `cas doctor`: resolve machine paths from the real
/// environment and produce the row.
pub fn doctor_row_from_env(project_proxy: Option<&Path>) -> Option<DoctorRow> {
    doctor_row_from_env_with_probe(project_proxy, &ProxyHubProbe)
}

pub(crate) fn doctor_row_from_env_with_probe(
    project_proxy: Option<&Path>,
    probe: &dyn HubProbe,
) -> Option<DoctorRow> {
    let env = ProcessEnv;
    let paths = MachinePaths::from_env(&env).ok()?;
    let mut row = doctor_row(project_proxy, &paths, &env, probe);
    let advisories = super::violet_retirement::proxy_credential_advisories(project_proxy);
    if !advisories.is_empty() {
        if row.severity == DoctorSeverity::Ok {
            row.severity = DoctorSeverity::Warning;
        }
        row.message.push_str("; update advisory: ");
        row.message.push_str(
            &advisories
                .into_iter()
                .map(|(path, reason)| format!("{}: {reason}", path.display()))
                .collect::<Vec<_>>()
                .join("; "),
        );
    }
    Some(row)
}
