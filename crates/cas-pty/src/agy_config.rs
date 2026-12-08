//! Antigravity (`agy`) config for factory agents (EPIC cas-1314).
//!
//! agy has no per-launch hook or MCP flag. It reads user hooks from
//! `~/.gemini/config/hooks.json` and MCP servers from
//! `~/.gemini/config/mcp_config.json`, so Cassy owns exactly two entries in
//! those shared files and leaves every other key alone:
//!
//! - the `cas` hook group (PreToolUse, PostToolUse, SessionStart, Stop), each
//!   command `CAS_HOOK_HARNESS=agy cas hook <Event>`;
//! - the `cas` MCP server (`cas serve`, eager so tools are `mcp_cas_<tool>`).
//!
//! A global hooks file is used because it is the one location measured to load
//! at startup with no workspace-trust step. A file that is not a JSON object is
//! refused, never overwritten; a missing or empty one starts from `{}`.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::CODEX_PRE_TOOL_TIMEOUT_SECS;

const HOOK_GROUP: &str = "cas";
const MCP_SERVER: &str = "cas";

/// `~/.gemini/config`, where agy reads `hooks.json` and `mcp_config.json`.
pub fn agy_config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".gemini").join("config"))
}

fn command(event: &str) -> Value {
    json!({ "type": "command", "command": format!("CAS_HOOK_HARNESS=agy cas hook {event}") })
}

/// Tool events nest handlers under a matcher; the others are flat handlers.
fn matched(event: &str) -> Value {
    let mut handler = command(event);
    handler["timeout"] = CODEX_PRE_TOOL_TIMEOUT_SECS.into();
    json!([{ "matcher": "*", "hooks": [handler] }])
}

fn cas_hook_group() -> Value {
    json!({
        "PreToolUse": matched("PreToolUse"),
        "PostToolUse": matched("PostToolUse"),
        "SessionStart": [command("SessionStart")],
        "Stop": [command("Stop")],
    })
}

fn cas_mcp_server() -> Value {
    json!({ "command": "cas", "args": ["serve"], "eager": true })
}

fn read_object(path: &Path) -> io::Result<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err(invalid(path, "is not a JSON object")),
        Err(error) => Err(invalid(path, &format!("does not parse as JSON: {error}"))),
    }
}

fn invalid(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "agy config {} {why}; refusing to rewrite it",
            path.display()
        ),
    )
}

/// Set `root[key] = entry` (under `parent` when given). True when it changed.
fn set_entry(root: &mut Value, parent: Option<&str>, key: &str, entry: Value) -> bool {
    let Some(root) = root.as_object_mut() else {
        return false;
    };
    let object = match parent {
        None => root,
        Some(parent) => {
            let slot = root
                .entry(parent)
                .or_insert_with(|| Value::Object(Map::new()));
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            let Some(object) = slot.as_object_mut() else {
                return false;
            };
            object
        }
    };
    if object.get(key) == Some(&entry) {
        return false;
    }
    object.insert(key.to_string(), entry);
    true
}

/// Write through a symlink, via a temp file and rename.
fn write_atomic(path: &Path, value: &Value) -> io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut text = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    text.push('\n');
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut temp, text.as_bytes())?;
    temp.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

fn merge_file(path: &Path, parent: Option<&str>, key: &str, entry: Value) -> io::Result<bool> {
    let mut root = read_object(path)?;
    let changed = set_entry(&mut root, parent, key, entry);
    if changed {
        write_atomic(path, &root)?;
    }
    Ok(changed)
}

/// Install Cassy's hook group and MCP server under `dir`. Returns whether any
/// file was rewritten.
pub fn ensure_agy_cas_config_in(dir: &Path) -> io::Result<bool> {
    let hooks = merge_file(&dir.join("hooks.json"), None, HOOK_GROUP, cas_hook_group())?;
    let mcp = merge_file(
        &dir.join("mcp_config.json"),
        Some("mcpServers"),
        MCP_SERVER,
        cas_mcp_server(),
    )?;
    Ok(hooks || mcp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_keeps_foreign_entries_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        let mcp = dir.path().join("mcp_config.json");
        std::fs::write(
            &hooks,
            r#"{"mine":{"Stop":[{"type":"command","command":"x"}]}}"#,
        )
        .unwrap();
        std::fs::write(&mcp, r#"{"mcpServers":{"other":{"command":"o"}}}"#).unwrap();

        assert!(ensure_agy_cas_config_in(dir.path()).unwrap());
        assert!(!ensure_agy_cas_config_in(dir.path()).unwrap());

        let hooks: Value = serde_json::from_str(&std::fs::read_to_string(hooks).unwrap()).unwrap();
        assert_eq!(hooks["mine"]["Stop"][0]["command"], "x");
        assert_eq!(
            hooks["cas"]["PreToolUse"][0]["hooks"][0]["command"],
            "CAS_HOOK_HARNESS=agy cas hook PreToolUse"
        );
        assert_eq!(
            hooks["cas"]["Stop"][0]["command"],
            "CAS_HOOK_HARNESS=agy cas hook Stop"
        );
        let mcp: Value = serde_json::from_str(&std::fs::read_to_string(mcp).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["other"]["command"], "o");
        assert_eq!(mcp["mcpServers"]["cas"]["args"][0], "serve");
    }

    #[test]
    fn a_file_that_is_not_json_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        std::fs::write(&hooks, "{not json").unwrap();
        assert!(ensure_agy_cas_config_in(dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(hooks).unwrap(), "{not json");
    }
}
