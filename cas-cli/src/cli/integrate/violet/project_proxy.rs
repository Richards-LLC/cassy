//! A project's `.cas/proxy.toml` takes precedence over the machine registration
//! and replaces its allowlist. Edit the operator-owned TOML in place so its
//! comments, key order, and unrelated servers and routes survive reconciliation.

use std::path::Path;

use anyhow::{Context, Result};
use cmcp_core::config::{
    Config as ProxyConfig, ExternalToolConfig, ServerConfig, VIOLET_SERVER, VIOLET_TOOLS,
};

use super::{EnvLookup, EnvState, ifs};
use crate::cli::integrate::violet_retirement;

/// The plan for one project `.cas/proxy.toml`.
#[derive(Debug, Clone)]
pub(super) struct ProjectProxyPlan {
    /// The rewritten document, when something has to change.
    pub(super) rewritten: Option<String>,
    /// Violet routes the file admits once the plan is applied. Because a
    /// project allowlist replaces the machine one, this *is* the effective
    /// dispatch policy for this project.
    pub(super) effective_tools: Vec<String>,
    pub(super) server_override: Option<ServerConfig>,
    /// True when the file governs policy here but names no hub route, so no
    /// rewrite of the machine file can make the hub reachable.
    pub(super) shadows_without_routes: bool,
    pub(super) note: String,
}

/// The file whose allowlist is authoritative for dispatch here. A project
/// `.cas/proxy.toml` replaces the machine allowlist rather than widening it
/// (`Config::load_merged_with_sources_from`), so whenever one exists it — and
/// only it — decides which hub routes are admitted.
pub(super) fn allowlist_source<'a>(
    project_proxy: Option<&'a Path>,
    user_proxy: &'a Path,
) -> &'a Path {
    project_proxy.unwrap_or(user_proxy)
}

pub(super) fn canonical_entries() -> Vec<String> {
    VIOLET_TOOLS
        .iter()
        .map(|tool| format!("{VIOLET_SERVER}.{tool}"))
        .collect()
}

/// The `(server, tool)` an allowlist item names, for both spellings a project
/// file may use: the canonical `"server.tool"` string (plus the historical
/// separator aliases [`ExternalToolConfig::parse_allowlist_entry`] accepts) and
/// the structured `{ server = "…", tool = "…" }` inline table.
fn entry_route(value: &toml_edit::Value) -> Option<ExternalToolConfig> {
    if let Some(text) = value.as_str() {
        return ExternalToolConfig::parse_allowlist_entry(text).ok();
    }
    let table = value.as_inline_table()?;
    let server = table.get("server")?.as_str()?;
    let tool = table.get("tool")?.as_str()?;
    ExternalToolConfig::parse_allowlist_entry(&format!("{server}.{tool}")).ok()
}

/// Where a server definition actually points, for a note an operator can act
/// on without opening the file.
/// Two registrations of the same hub: both network transports at the same
/// URL (ignoring a trailing slash). Credentials are not compared.
fn same_hub(left: &ServerConfig, right: &ServerConfig) -> bool {
    let url = |server: &ServerConfig| match server {
        ServerConfig::Http { url, .. } | ServerConfig::Sse { url, .. } => {
            Some(url.trim().trim_end_matches('/').to_string())
        }
        ServerConfig::Stdio { .. } => None,
    };
    url(left).is_some_and(|left| Some(left) == url(right))
}

/// The `env:` names a server's auth and headers reference, in order.
fn server_env_references(server: &ServerConfig) -> Vec<String> {
    probe_env_states(server, &NoEnv)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// An environment with nothing set, for name-only questions.
struct NoEnv;

impl EnvLookup for NoEnv {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}

pub(super) fn server_endpoint(server: &ServerConfig) -> &str {
    match server {
        ServerConfig::Http { url, .. } | ServerConfig::Sse { url, .. } => url,
        ServerConfig::Stdio { command, .. } => command,
    }
}

/// Validate the references the proxy resolves, including custom headers.
pub(super) fn probe_env_states(
    server: &ServerConfig,
    env: &dyn EnvLookup,
) -> Vec<(String, EnvState)> {
    let (auth, headers) = match server {
        ServerConfig::Http { auth, headers, .. } | ServerConfig::Sse { auth, headers, .. } => {
            (auth, headers)
        }
        ServerConfig::Stdio { .. } => return Vec::new(),
    };
    let mut values = Vec::new();
    values.extend(auth.as_deref());
    let mut headers = headers.iter().collect::<Vec<_>>();
    headers.sort_by_key(|(name, _)| *name);
    values.extend(headers.into_iter().map(|(_, value)| value.as_str()));
    let mut states = Vec::new();
    for name in values
        .into_iter()
        .filter_map(|value| value.strip_prefix("env:"))
    {
        if !states.iter().any(|(existing, _)| existing == name) {
            states.push((name.to_string(), EnvState::of(env, name)));
        }
    }
    states
}

pub(super) fn missing_probe_credentials(states: &[(String, EnvState)]) -> Vec<String> {
    states
        .iter()
        .filter(|(_, state)| !state.is_usable())
        .map(|(name, state)| format!("{name} ({})", state.as_str()))
        .collect()
}

/// What to do with the project file's own `[servers.violet]` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerAction {
    /// The file does not define the hub server at all.
    Absent,
    /// Byte-for-byte the machine registration: pure duplication, safe to drop.
    Drop,
    /// GH #1164: the same hub URL as the machine registration, but with its
    /// own credential references. A committed project file cannot name a
    /// per-machine hub client token, so the machine registration (which
    /// carries this machine's token) supplies it instead.
    DropSameHub,
    /// A deliberate override (a staging hub, a different bearer variable).
    /// Dropping it would silently move this project to another endpoint, so
    /// it stays and is reported instead.
    Keep,
}

pub(super) fn plan_project_proxy(
    path: &Path,
    machine_server: Option<&ServerConfig>,
) -> Result<ProjectProxyPlan> {
    let raw = ifs::read_capped(path)?;
    let mut document: toml_edit::DocumentMut = raw
        .parse()
        .with_context(|| format!("parsing {}", path.display()))?;

    let migrated_legacy = violet_retirement::retire_proxy_document(&mut document);

    let declares_server = document
        .get("servers")
        .and_then(|servers| servers.as_table_like())
        .is_some_and(|servers| servers.contains_key(VIOLET_SERVER));

    let allowlist_item = document.get("allowlist");
    if let Some(item) = allowlist_item
        && item.as_array().is_none()
    {
        anyhow::bail!(
            "{}: `allowlist` is not an array of routes; repair it by hand before re-running",
            path.display()
        );
    }
    let existing_tools: Vec<String> = allowlist_item
        .and_then(|item| item.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(entry_route)
                .filter(|route| route.server == VIOLET_SERVER)
                .map(|route| route.tool)
                .collect()
        })
        .unwrap_or_default();

    // A project file that says nothing about this hub is not ours to edit —
    // but it still replaces the machine allowlist, so its silence is the
    // operative policy and the caller must say so rather than claim success.
    if !declares_server && existing_tools.is_empty() {
        return Ok(ProjectProxyPlan {
            rewritten: None,
            effective_tools: Vec::new(),
            server_override: None,
            shadows_without_routes: true,
            note: format!(
                "names no {VIOLET_SERVER} route and is authoritative for dispatch policy \
                 here; left untouched"
            ),
        });
    }

    // `--url` exists so a project can point at a staging hub, and the proxy
    // merges project server tables *over* machine ones. So a block is only
    // "duplicate" if it is actually identical to the machine registration;
    // dropping a differing one would silently move this project to another
    // endpoint — the same silent policy change refused for the allowlist.
    let project_server = if declares_server {
        toml::from_str::<ProxyConfig>(&document.to_string())
            .with_context(|| format!("reading {}", path.display()))?
            .servers
            .remove(VIOLET_SERVER)
    } else {
        None
    };
    let server_action = match (declares_server, &project_server) {
        (false, _) => ServerAction::Absent,
        (true, project) if project.as_ref() == machine_server => ServerAction::Drop,
        (true, Some(project))
            if machine_server.is_some_and(|machine| same_hub(project, machine)) =>
        {
            ServerAction::DropSameHub
        }
        (true, _) => ServerAction::Keep,
    };
    let kept_override_note = || {
        let endpoint = project_server
            .as_ref()
            .map(server_endpoint)
            .unwrap_or("unparsed endpoint");
        format!(
            "kept [servers.{VIOLET_SERVER}]: it overrides the machine registration \
             (url {endpoint})"
        )
    };

    let canonical = canonical_entries();
    let allowlist_is_canonical = existing_tools == VIOLET_TOOLS;
    let drops_server = matches!(
        server_action,
        ServerAction::Drop | ServerAction::DropSameHub
    );
    if allowlist_is_canonical && !drops_server {
        let mut note = "already names exactly this build's canonical routes".to_string();
        if server_action == ServerAction::Keep {
            note.push_str("; ");
            note.push_str(&kept_override_note());
        }
        return Ok(ProjectProxyPlan {
            rewritten: migrated_legacy.then(|| document.to_string()),
            effective_tools: existing_tools,
            server_override: project_server,
            shadows_without_routes: false,
            note,
        });
    }

    let mut changes = Vec::new();
    match server_action {
        ServerAction::Drop | ServerAction::DropSameHub => {
            let mut emptied = false;
            if let Some(servers) = document
                .get_mut("servers")
                .and_then(|item| item.as_table_like_mut())
            {
                servers.remove(VIOLET_SERVER);
                emptied = servers.is_empty();
            }
            if emptied {
                document.remove("servers");
            }
            changes.push(if server_action == ServerAction::Drop {
                format!(
                    "dropped the [servers.{VIOLET_SERVER}] block (identical to the machine \
                     registration, which supplies it)"
                )
            } else {
                let named = project_server
                    .as_ref()
                    .map(|server| server_env_references(server).join(", "))
                    .filter(|names| !names.is_empty())
                    .unwrap_or_else(|| "its own credentials".to_string());
                format!(
                    "dropped [servers.{VIOLET_SERVER}]: same hub URL as the machine registration; \
                     it named {named}, a per-machine hub client credential, so this machine's \
                     registration supplies the server instead"
                )
            });
        }
        ServerAction::Keep => changes.push(kept_override_note()),
        ServerAction::Absent => {}
    }

    if !allowlist_is_canonical {
        if document.get("allowlist").is_none() {
            document["allowlist"] = toml_edit::value(toml_edit::Array::new());
        }
        let array = document["allowlist"]
            .as_array_mut()
            .expect("checked above: allowlist is an array");
        // Keep the file's own shape: a multi-line array stays multi-line, an
        // inline one stays inline.
        let sample_prefix = array
            .len()
            .checked_sub(1)
            .and_then(|last| array.get(last))
            .and_then(|value| value.decor().prefix())
            .and_then(|prefix| prefix.as_str())
            .unwrap_or_default()
            .to_string();
        let trailing_comma = array.trailing_comma();
        array.retain(|value| entry_route(value).is_none_or(|route| route.server != VIOLET_SERVER));
        for entry in &canonical {
            let prefix = if array.is_empty() && !sample_prefix.contains('\n') {
                String::new()
            } else if sample_prefix.is_empty() {
                " ".to_string()
            } else {
                sample_prefix.clone()
            };
            array.push_formatted(toml_edit::Value::from(entry.as_str()).decorated(&prefix, ""));
        }
        array.set_trailing_comma(trailing_comma);
        changes.push(if existing_tools.is_empty() {
            format!("added the hub routes {}", canonical.join(", "))
        } else {
            format!(
                "rewrote its {VIOLET_SERVER} routes to {}",
                canonical.join(", ")
            )
        });
    }

    Ok(ProjectProxyPlan {
        rewritten: Some(document.to_string()),
        effective_tools: VIOLET_TOOLS.iter().map(|t| (*t).to_string()).collect(),
        server_override: if server_action == ServerAction::Keep {
            project_server
        } else {
            None
        },
        shadows_without_routes: false,
        note: changes.join("; "),
    })
}
