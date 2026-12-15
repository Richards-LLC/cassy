use std::path::Path;

use anyhow::{Context, Result};
use cmcp_core::config::{VIOLET_BYPASS_HEADER, VIOLET_SERVER, violet_compatibility};

use super::{HarnessEntry, ProbeOutcome, WriteState, ifs};
use crate::cli::integrate::violet_retirement;

/// Claude Code: a user-scope HTTP server in the selected profile's
/// `.claude.json`. `${VAR}` is expanded by the client at launch, so this stays
/// a name reference. The whole document is round-tripped through
/// `serde_json::Value`, which preserves every unrelated key (project history,
/// onboarding state) rather than rewriting the file from a partial model.
// gate-audit[bypass_env]: selector Non-factory connector credential setting, forwarded to profile registration; not factory-work policy.
pub(super) fn register_claude(
    path: Option<&Path>,
    url: &str,
    token_env: &str,
    bypass_env: &str,
    dry_run: bool,
) -> HarnessEntry {
    let Some(path) = path else {
        return HarnessEntry {
            harness: "claude-code".to_string(),
            path: None,
            state: WriteState::Skipped,
            note: Some("neither CLAUDE_CONFIG_DIR nor HOME is set".to_string()),
        };
    };
    let stale = existing_claude_violet_entry(path).and_then(|entry| stale_claude_reason(&entry));
    match apply_claude(path, url, token_env, bypass_env, dry_run) {
        Ok(state) => HarnessEntry {
            harness: "claude-code".to_string(),
            path: Some(path.to_path_buf()),
            state,
            note: stale_claude_note(state, stale),
        },
        Err(error) => HarnessEntry {
            harness: "claude-code".to_string(),
            path: Some(path.to_path_buf()),
            state: WriteState::Skipped,
            note: Some(format!("{error:#}")),
        },
    }
}

/// GH #1164: reconcile another Claude profile only if it already registers the
/// hub. A profile that never did is not this command's to change.
// gate-audit[bypass_env]: selector Non-factory connector credential setting used for profile reconciliation.
pub(super) fn reconcile_claude_profile(
    path: &Path,
    url: &str,
    token_env: &str,
    bypass_env: &str,
    dry_run: bool,
) -> Option<HarnessEntry> {
    let existing = existing_claude_violet_entry(path)?;
    let stale = stale_claude_reason(&existing);
    Some(
        match apply_claude(path, url, token_env, bypass_env, dry_run) {
            Ok(state) => HarnessEntry {
                harness: "claude-code".to_string(),
                path: Some(path.to_path_buf()),
                state,
                note: stale_claude_note(state, stale),
            },
            Err(error) => HarnessEntry {
                harness: "claude-code".to_string(),
                path: Some(path.to_path_buf()),
                state: WriteState::Skipped,
                note: Some(format!("{error:#}")),
            },
        },
    )
}

/// The `mcpServers.violet` entry a Claude profile holds, if it parses.
fn existing_claude_violet_entry(path: &Path) -> Option<serde_json::Value> {
    if !ifs::is_regular_file(path) {
        return None;
    }
    let raw = ifs::read_capped(path).ok()?;
    let document: serde_json::Value = serde_json::from_str(&raw).ok()?;
    document.get("mcpServers")?.get(VIOLET_SERVER).cloned()
}

/// Why an existing Claude entry cannot authenticate as written. Names the
/// shape only; a literal value is never echoed.
// gate-audit[legacy_bypass]: selector Names a legacy credential environment variable; it is data, not a check-bypass flag.
fn stale_claude_reason(entry: &serde_json::Value) -> Option<&'static str> {
    let headers = entry.get("headers")?.as_object()?;
    let authorization = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.as_str());
    if authorization.is_some_and(|value| !value.contains("${")) {
        return Some("literal bearer");
    }
    // The retired credential names come from the shared compatibility
    // manifest, the one reviewed home of that vocabulary.
    let contract = violet_compatibility();
    let legacy_token = format!("${{{}", contract.legacy_token_prefix);
    let legacy_bypass = format!("${{{}}}", contract.legacy_bypass_env);
    if headers
        .values()
        .filter_map(|value| value.as_str())
        .any(|value| value.contains(&legacy_token) || value.contains(&legacy_bypass))
    {
        return Some("legacy credential references that no longer expand");
    }
    None
}

fn stale_claude_note(state: WriteState, stale: Option<&'static str>) -> Option<String> {
    match (state, stale) {
        (WriteState::Written, Some(reason)) => Some(format!(
            "rewrote a stale entry ({reason}) with env references"
        )),
        (WriteState::Planned, Some(reason)) => Some(format!(
            "would rewrite a stale entry ({reason}) with env references"
        )),
        _ => None,
    }
}

/// The authenticated tools/list verdict for a claude-code entry holding this
/// machine's registration (GH #1164).
// gate-audit[override_url]: selector Chooses the configured server URL for comparison; not a policy bypass.
pub(super) fn claude_entry_verdict(
    probe: &ProbeOutcome,
    override_url: Option<&str>,
    url: &str,
    token_env: &str,
) -> String {
    if let Some(override_url) = override_url {
        return format!(
            "not verified here: this project's override probes {override_url}, while the entry \
             targets {url}"
        );
    }
    match probe {
        ProbeOutcome::Tools { tools, .. } => {
            format!("authenticated tools/list: {} tool(s)", tools.len())
        }
        ProbeOutcome::Unauthorized => format!(
            "authenticated tools/list rejected Bearer ${{{token_env}}} (HTTP 401): Claude Code \
             cannot use this entry until the token is replaced"
        ),
        ProbeOutcome::Unreachable { code } => {
            format!("not verified: hub unreachable ({code})")
        }
        ProbeOutcome::Skipped { reason } => format!("not verified: {reason}"),
    }
}

fn apply_claude(
    path: &Path,
    url: &str,
    token_env: &str,
    bypass_env: &str,
    dry_run: bool,
) -> Result<WriteState> {
    let mut document: serde_json::Value = if ifs::is_regular_file(path) {
        let raw = ifs::read_capped(path)?;
        if raw.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?
        }
    } else if path.exists() {
        anyhow::bail!("{} is not a regular file", path.display());
    } else {
        serde_json::json!({})
    };

    if !document.is_object() {
        anyhow::bail!("{} is not a JSON object", path.display());
    }
    let desired = serde_json::json!({
        "type": "http",
        "url": url,
        "headers": {
            "Authorization": format!("Bearer ${{{token_env}}}"),
            VIOLET_BYPASS_HEADER: format!("${{{bypass_env}}}"),
        }
    });
    let servers = document
        .as_object_mut()
        .expect("checked above")
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        anyhow::bail!("{}: mcpServers is not an object", path.display());
    }
    let migrated = violet_retirement::retire_claude_entry(&mut document);
    let servers = document.get_mut("mcpServers").expect("checked above");
    if !migrated && servers.get(VIOLET_SERVER) == Some(&desired) {
        return Ok(WriteState::AlreadyCurrent);
    }
    if dry_run {
        return Ok(WriteState::Planned);
    }
    servers
        .as_object_mut()
        .expect("checked above")
        .insert(VIOLET_SERVER.to_string(), desired);
    let serialized = serde_json::to_string_pretty(&document)?;
    ifs::atomic_write_create_dirs(path, &format!("{serialized}\n"))?;
    Ok(WriteState::Written)
}

/// Codex: an `[mcp_servers.violet]` table naming the bearer variable.
/// Edited with `toml_edit` so an operator's 3000-line `config.toml` keeps its
/// comments, ordering, and every unrelated table.
// gate-audit[bypass_env]: selector Non-factory connector credential setting, not factory-work policy.
pub(super) fn register_codex(
    path: Option<&Path>,
    url: &str,
    token_env: &str,
    bypass_env: &str,
    dry_run: bool,
) -> HarnessEntry {
    let Some(path) = path else {
        return HarnessEntry {
            harness: "codex".to_string(),
            path: None,
            state: WriteState::Skipped,
            note: Some("no account".to_string()),
        };
    };
    match apply_codex(path, url, token_env, bypass_env, dry_run) {
        Ok(state) => HarnessEntry {
            harness: "codex".to_string(),
            path: Some(path.to_path_buf()),
            state,
            note: None,
        },
        Err(error) => HarnessEntry {
            harness: "codex".to_string(),
            path: Some(path.to_path_buf()),
            state: WriteState::Skipped,
            note: Some(format!("{error:#}")),
        },
    }
}

pub(super) fn annotate_codex_account(
    mut entry: HarnessEntry,
    account_config: Option<&Path>,
    show_shared_target: bool,
) -> HarnessEntry {
    let Some(account_config) = account_config else {
        return entry;
    };
    let account = account_config
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| account_config.display().to_string());
    let mut note = format!("account {account}");
    if show_shared_target
        && let Some(path) = entry.path.as_deref()
        && path != account_config
    {
        note.push_str(&format!("; shared config {}", path.display()));
    }
    if let Some(reason) = entry.note.take() {
        if entry.state == WriteState::Skipped && reason != "--no-harness" {
            note.push_str("; warning: ");
        } else {
            note.push_str("; ");
        }
        note.push_str(&reason);
    }
    entry.note = Some(note);
    entry
}

fn apply_codex(
    path: &Path,
    url: &str,
    token_env: &str,
    bypass_env: &str,
    dry_run: bool,
) -> Result<WriteState> {
    let raw = if ifs::is_regular_file(path) {
        ifs::read_capped(path)?
    } else if path.exists() {
        anyhow::bail!("{} is not a regular file", path.display());
    } else {
        String::new()
    };
    let mut document: toml_edit::DocumentMut = raw
        .parse()
        .with_context(|| format!("parsing {}", path.display()))?;

    let migrated = violet_retirement::retire_codex_entry(&mut document);
    let existing = document
        .get("mcp_servers")
        .and_then(|servers| servers.get(VIOLET_SERVER));
    let current_matches = existing.is_some_and(|table| {
        table.get("url").and_then(|v| v.as_str()) == Some(url)
            && table.get("bearer_token_env_var").and_then(|v| v.as_str()) == Some(token_env)
            && table
                .get("env_http_headers")
                .and_then(|headers| headers.get(VIOLET_BYPASS_HEADER))
                .and_then(|v| v.as_str())
                == Some(bypass_env)
    });
    if current_matches && !migrated {
        return Ok(WriteState::AlreadyCurrent);
    }
    if dry_run {
        return Ok(WriteState::Planned);
    }

    let servers = document["mcp_servers"].or_insert(toml_edit::table());
    if let Some(table) = servers.as_table_mut() {
        table.set_implicit(true);
    }
    let mut headers = toml_edit::InlineTable::new();
    headers.insert(VIOLET_BYPASS_HEADER, bypass_env.into());
    let entry = servers[VIOLET_SERVER].or_insert(toml_edit::table());
    entry["url"] = toml_edit::value(url);
    entry["bearer_token_env_var"] = toml_edit::value(token_env);
    entry["env_http_headers"] = toml_edit::value(headers);

    ifs::atomic_write_create_dirs(path, &document.to_string())?;
    Ok(WriteState::Written)
}
