//! cas-f9be: one tool classification for every harness's PreToolUse guards.
//!
//! The guards judge a call by Claude's tool names (`Bash`, `Write`, `Edit`).
//! Grok sends `run_terminal_command`, `write` and `search_replace`;
//! Antigravity `run_command`, `write_file` and `edit_file`; OpenCode `shell`,
//! `read`, `write`, `edit` and `patch`; Codex's `exec_command` carries its command in
//! `cmd`. [`canonical`] renames such a call to the Claude tool it is, so every
//! guard sees it. No name table can keep up with the harnesses, so an unlisted
//! tool is classified by what it carries: a command makes it `Bash`, a patch
//! `apply_patch`, a path makes it a write. An unknown tool is evaluated, never
//! waved through.
use super::*;
use std::borrow::Cow;

/// Tools that keep their name: the guards judge `Bash`, `Write`, `Edit`,
/// `MultiEdit`, `NotebookEdit` and `apply_patch` by it, the readers carry a
/// path to read, never to write, and Claude's agent, web and planning tools
/// have gates of their own (Claude's, then Grok's and Antigravity's).
const KEPT: &[&str] = &[
    "Bash",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "apply_patch",
    "Read",
    "Glob",
    "Grep",
    "LS",
    "NotebookRead",
    "LSP",
    "EnterWorktree",
    "WebFetch",
    "WebSearch",
    "Task",
    "Agent",
    "SendMessage",
    "TodoWrite",
    "EnterPlanMode",
    "AskUserQuestion",
    "read_file",
    "grep",
    "glob",
    "list_dir",
    "view_file",
];

/// Input keys compared lowercase with `_` removed, so `file_path`, `filePath`
/// and `FilePath` are one key.
const COMMAND_KEYS: &[&str] = &["command", "cmd", "commandline"];
const PATH_KEYS: &[&str] = &[
    "filepath",
    "path",
    "notebookpath",
    "targetnotebook",
    "targetfile",
];

/// MCP tools (`mcp__x__y`, Grok's `x__y`, OpenCode's `cas_x`, Antigravity's
/// `mcp_*`) are governed by the MCP gates, and Cassy's own carry `path` keys
/// that read.
fn is_mcp(name: &str) -> bool {
    name.contains("__")
        || name.starts_with("mcp_")
        || name.starts_with("cas_")
        || name == "call_mcp_tool"
}

/// `input` as the Claude tool it is, or itself when it is one already.
pub(super) fn canonical(input: &HookInput) -> Cow<'_, HookInput> {
    let (Some(name), Some(fields)) = (
        input.tool_name.as_deref(),
        input
            .tool_input
            .as_ref()
            .and_then(serde_json::Value::as_object),
    ) else {
        return Cow::Borrowed(input);
    };
    if KEPT.contains(&name) || is_mcp(name) {
        return Cow::Borrowed(input);
    }
    let carried = |keys: &[&str]| {
        fields.iter().find_map(|(key, value)| {
            keys.contains(&key.to_ascii_lowercase().replace('_', "").as_str())
                .then(|| value.as_str())
                .flatten()
        })
    };
    let (tool, key, value) = if let Some(command) = carried(COMMAND_KEYS) {
        ("Bash", "command", command)
    } else if let Some(patch) = carried(&["patchtext"]) {
        ("apply_patch", "command", patch)
    } else if let Some(path) = carried(PATH_KEYS) {
        (
            if name == "read" {
                "Read"
            } else if carried(&["oldstring"]).is_some() {
                "Edit"
            } else {
                "Write"
            },
            "file_path",
            path,
        )
    } else {
        return Cow::Borrowed(input);
    };
    let mut aliased = input.clone();
    aliased.tool_name = Some(tool.to_string());
    if let Some(serde_json::Value::Object(fields)) = aliased.tool_input.as_mut() {
        fields.insert(
            key.to_string(),
            serde_json::Value::String(value.to_string()),
        );
        // OpenCode's name for the same switch.
        if let Some(background) = fields.get("background").cloned() {
            fields.insert("run_in_background".to_string(), background);
        }
    }
    Cow::Owned(aliased)
}
