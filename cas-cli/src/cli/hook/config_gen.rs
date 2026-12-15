use std::path::{Path, PathBuf};

use anyhow::Context;
use toml::map::Map;

/// Pretty-print JSON with every object recursively sorted by key.
///
/// `serde_json::Value` can preserve the insertion order from a user-edited
/// file, so pretty-printing it directly can leave a generated config dirty
/// even when its meaning did not change. Arrays retain their order because
/// hook-group order is semantically significant.
pub(crate) fn canonical_json_pretty(value: &serde_json::Value) -> serde_json::Result<String> {
    let mut canonical = value.clone();
    canonicalize_json_objects(&mut canonical);
    let mut formatted = serde_json::to_string_pretty(&canonical)?;
    formatted.push('\n');
    Ok(formatted)
}

fn canonicalize_json_objects(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            let mut entries: Vec<_> = std::mem::take(object).into_iter().collect();
            for (_, value) in &mut entries {
                canonicalize_json_objects(value);
            }
            entries.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            for (key, value) in entries {
                object.insert(key, value);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                canonicalize_json_objects(value);
            }
        }
        _ => {}
    }
}

/// Check whether a Claude *config directory* (e.g. `~/.claude`, `~/.claude-alt`)
/// has Cassy hooks in its `settings.json`.
///
/// The argument is the config dir itself, NOT the home dir — Claude Code reads
/// `$CLAUDE_CONFIG_DIR/settings.json` and falls back to `~/.claude/settings.json`
/// when the variable is unset.
pub(crate) fn config_dir_has_cas_hooks(config_dir: &Path) -> bool {
    let settings_path = config_dir.join("settings.json");
    let Ok(content) = std::fs::read_to_string(&settings_path) else {
        return false;
    };
    let Ok(settings) = serde_json::from_str::<serde_json::Value>(&content) else {
        return false;
    };
    has_cas_hook_entries(&settings)
}

/// Expand a leading `~` in a raw config-dir string against `home`.
fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    match (raw.strip_prefix('~'), home) {
        (Some(suffix), Some(home)) => {
            let suffix = suffix.trim_start_matches(['/', '\\']);
            if suffix.is_empty() {
                home.to_path_buf()
            } else {
                home.join(suffix)
            }
        }
        _ => PathBuf::from(raw),
    }
}

/// Every Claude config dir a Cassy install has to keep hooked.
///
/// At minimum the default `<home>/.claude`, plus the active `CLAUDE_CONFIG_DIR`
/// when one is set (two-subscription factory setups run workers under e.g.
/// `~/.claude-alt`). Duplicates are collapsed; a relative or `~`-prefixed env
/// value is expanded against `home`.
pub(crate) fn known_claude_config_dirs_from(
    home: Option<&Path>,
    env_config_dir: Option<&str>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Some(home) = home {
        dirs.push(home.join(".claude"));
    }

    if let Some(raw) = env_config_dir {
        let raw = raw.trim();
        if !raw.is_empty() {
            let candidate = expand_tilde(raw, home);
            if !dirs.iter().any(|d| d == &candidate) {
                dirs.push(candidate);
            }
        }
    }

    dirs
}

/// Production wrapper over [`known_claude_config_dirs_from`] using the real home
/// directory and the process `CLAUDE_CONFIG_DIR`.
pub(crate) fn known_claude_config_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let env_config_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    known_claude_config_dirs_from(home.as_deref(), env_config_dir.as_deref())
}

/// True only when EVERY known config dir already carries Cassy hooks.
///
/// Deliberately conservative: if any config dir a session could be launched
/// under lacks hooks, global hooks do NOT cover that session, so project-level
/// hooks must be kept (cas-5b96). An empty dir list returns false — we cannot
/// prove coverage, so we never strip.
pub(crate) fn all_config_dirs_have_cas_hooks(dirs: &[PathBuf]) -> bool {
    !dirs.is_empty() && dirs.iter().all(|dir| config_dir_has_cas_hooks(dir))
}

/// Config dirs that are missing Cassy hooks (used for actionable diagnostics).
pub(crate) fn config_dirs_missing_cas_hooks(dirs: &[PathBuf]) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|dir| !config_dir_has_cas_hooks(dir))
        .cloned()
        .collect()
}

/// Check if global Claude settings already have Cassy hooks configured for every
/// config dir this machine uses.
///
/// Returns true only if *all* known config dirs (`~/.claude` plus the active
/// `$CLAUDE_CONFIG_DIR`) contain at least one hook entry whose command starts
/// with "cas hook". When this is true, project-level settings should NOT add
/// hooks (only permissions/statusLine) to avoid duplication. When any dir lacks
/// them, project hooks are the only thing keeping those sessions working, so
/// they are kept.
///
/// Tests should use [`all_config_dirs_have_cas_hooks`] with controlled TempDirs
/// to avoid reading real user state (cas-1888).
pub fn global_has_cas_hooks() -> bool {
    all_config_dirs_have_cas_hooks(&known_claude_config_dirs())
}

/// Check if a settings JSON value contains any Cassy hook entries.
///
/// Recognises both the shell-form (`"command": "cas hook ..."`) — emitted by
/// Cassy since cas-c17b — and the exec-form (`"args": ["cas", "hook", ...]`)
/// emitted by the cas-7ecd era, so that detection is backwards-compatible
/// with settings.json files generated before cas-c17b.  Emitters were
/// reverted to shell-form because Claude Code 2.1.139's /doctor validator
/// rejects exec-form hooks before the agent loads
/// (upstream: anthropics/claude-code#58441).
pub fn has_cas_hook_entries(settings: &serde_json::Value) -> bool {
    let Some(hooks) = settings.get("hooks").and_then(|h| h.as_object()) else {
        return false;
    };
    for (_event, entries) in hooks {
        let Some(entries_arr) = entries.as_array() else {
            continue;
        };
        for entry in entries_arr {
            let Some(hook_list) = entry.get("hooks").and_then(|h| h.as_array()) else {
                continue;
            };
            for hook in hook_list {
                // Legacy shell-string form
                if let Some(cmd) = hook.get("command").and_then(|c| c.as_str()) {
                    if cmd.starts_with("cas hook ") {
                        return true;
                    }
                }
                // Exec form: ["cas", "hook", ...]
                if is_cas_hook_args(hook) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns true when a hook JSON object uses exec-form `"args"` whose first two
/// elements are `"cas"` and `"hook"`.
fn is_cas_hook_args(hook: &serde_json::Value) -> bool {
    let Some(args) = hook.get("args").and_then(|a| a.as_array()) else {
        return false;
    };
    args.first().and_then(|v| v.as_str()) == Some("cas")
        && args.get(1).and_then(|v| v.as_str()) == Some("hook")
}

/// Returns true when a hook JSON object is a Cassy exec-form or shell-form factory
/// hook (`"args": ["cas", "factory", ...]` or `"command": "cas factory ..."`).
fn is_cas_factory_args(hook: &serde_json::Value) -> bool {
    let Some(args) = hook.get("args").and_then(|a| a.as_array()) else {
        return false;
    };
    args.first().and_then(|v| v.as_str()) == Some("cas")
        && args.get(1).and_then(|v| v.as_str()) == Some("factory")
}

/// Strip Cassy hook entries from a settings JSON value.
///
/// Removes hook event keys where ALL entries are Cassy hooks. If an event has
/// a mix of Cassy and non-Cassy hooks, only the Cassy entries are removed.
/// Returns true if any hooks were removed.
pub fn strip_cas_hooks(settings: &mut serde_json::Value) -> bool {
    let Some(hooks) = settings.get_mut("hooks").and_then(|h| h.as_object_mut()) else {
        return false;
    };

    let mut events_to_remove = Vec::new();
    let mut modified = false;

    for (event, entries) in hooks.iter_mut() {
        let Some(entries_arr) = entries.as_array_mut() else {
            continue;
        };

        let original_len = entries_arr.len();
        for entry in entries_arr.iter_mut() {
            if let Some(list) = entry.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                let old_len = list.len();
                list.retain(|hook| {
                    let shell = hook
                        .get("command")
                        .and_then(|c| c.as_str())
                        .is_some_and(|c| {
                            c.starts_with("cas hook ") || c.starts_with("cas factory ")
                        });
                    !(shell || is_cas_hook_args(hook) || is_cas_factory_args(hook))
                });
                modified |= old_len != list.len();
            }
        }
        entries_arr.retain(|entry| {
            !entry
                .get("hooks")
                .and_then(|h| h.as_array())
                .is_some_and(Vec::is_empty)
        });

        if entries_arr.len() != original_len {
            modified = true;
        }
        if entries_arr.is_empty() {
            events_to_remove.push(event.clone());
        }
    }

    for event in events_to_remove {
        hooks.remove(&event);
    }

    // Remove empty hooks object
    if hooks.is_empty() {
        if let Some(obj) = settings.as_object_mut() {
            obj.remove("hooks");
        }
    }

    modified
}

/// Get the Cassy hooks configuration JSON
///
/// Emits shell-form `"command": "cas hook <Event>"` entries (and
/// `"command": "cas factory check-staleness"` for the staleness check),
/// converging on the same shape as
/// `ui/factory/daemon/runtime/teams.rs::factory_hooks_block` (cas-c17b).
///
/// The earlier exec-form attempt (cas-9a60) emitted
/// `{"type": "command", "args": ["cas", "hook", "<Event>"]}` with NO top-level
/// `command` string. That is malformed: Claude Code's `/doctor` validator
/// requires a string `command` for every `type: "command"` hook, so it
/// rejected all 12 entries and the harness silently disabled every Cassy hook.
/// (The cas-9a60 docstring's claim that exec-form is accepted once
/// anthropics/claude-code#58441 closed was a red herring — valid exec-form is
/// `{"command": "cas", "args": [...]}`, and `command` is required regardless.)
/// Shell-form sidesteps this and keeps detection working without changes.
///
/// Both legacy on-disk forms remain detectable: `has_cas_hook_entries` /
/// `strip_cas_hooks` match shell-form (`command` starts with "cas hook " /
/// "cas factory ") AND the malformed exec-form (`args[0] == "cas"`), so users
/// upgrade cleanly from either form on the next `cas init`.
///
/// Note: Claude Code 2.1.0+ supports `once: true` for hooks that should only run once
/// per session, even if resumed. Cassy hooks intentionally do NOT use `once: true` because:
/// - SessionStart should inject context on every session start/resume
/// - PostToolUse and Stop should run on every matching event
///
/// Users can manually add `"once": true` to specific hooks if desired.
///
/// Grok reads this same file. It reports `field 'async' is not supported` as a
/// hook load error for the `async: true` observers and runs them synchronously;
/// that noise is accepted (cas-9c16), since Claude Code honors the field.
pub(crate) fn get_cas_hooks_config(config: &crate::config::HookConfig) -> serde_json::Value {
    // Build hooks config, only including enabled hooks
    let mut hooks = serde_json::Map::new();

    if config.session_start.enabled {
        hooks.insert(
            "SessionStart".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook SessionStart",
                            "timeout": config.session_start.timeout
                        }
                    ]
                },
                {
                    // Factory worktree staleness check - warns workers if behind remote
                    // Silent when up-to-date, so safe to run for all agents
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas factory check-staleness",
                            "timeout": 5000
                        }
                    ]
                }
            ]),
        );
    }

    if config.session_start.enabled {
        hooks.insert("PostModelSwitch".into(), serde_json::json!([
            {"hooks": [{"type": "command", "command": "cas hook PostModelSwitch", "timeout": config.session_start.timeout}]}
        ]));
    }

    // SessionEnd always uses session_start timeout (no separate config needed)
    // async: true - pure cleanup, no context injection
    if config.session_start.enabled {
        hooks.insert(
            "SessionEnd".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook SessionEnd",
                            "timeout": config.session_start.timeout,
                            "async": true
                        }
                    ]
                }
            ]),
        );
    }

    if config.stop.enabled {
        hooks.insert(
            "Stop".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook Stop",
                            "timeout": config.stop.timeout
                        }
                    ]
                }
            ]),
        );
    }

    // SubagentStop uses stop timeout
    // async: true - marker file cleanup only
    if config.stop.enabled {
        hooks.insert(
            "SubagentStop".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook SubagentStop",
                            "timeout": config.stop.timeout / 2, // Subagent cleanup is quicker
                            "async": true
                        }
                    ]
                }
            ]),
        );
    }

    // Context recovery must reach the first tool result of a turn. Async
    // hooks defer additionalContext and can lose the only working channel.
    if config.post_tool_use.enabled {
        let matcher = config.post_tool_use.claude_matcher();
        hooks.insert(
            "PostToolUse".to_string(),
            serde_json::json!([
                {
                    "matcher": matcher,
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PostToolUse",
                            "timeout": config.post_tool_use.timeout
                        }
                    ]
                }
            ]),
        );
    }

    // The guard: Claude Code and Grok both read this file, and both let the
    // tool run when a hook fails unless the handler says `onFailure: "block"`.
    {
        let matcher = config.pre_tool_use.claude_matcher();
        hooks.insert(
            "PreToolUse".to_string(),
            serde_json::json!([
                {
                    "matcher": matcher,
                    "hooks": [
                        crate::config::hooks::pre_tool_guard_handler(
                            config.pre_tool_use.guard_timeout_secs(),
                        )
                    ]
                }
            ]),
        );
    }

    if config.pre_tool_use.enabled {
        // Sealed verifier handoff lifecycle — ONE atomic installation unit
        // (cas-fda1). PreToolUse (immediately above) is the only route that can
        // issue a sealed task-verifier handoff, so every terminal route for that
        // handoff must be installed by the same condition:
        //
        //   * SubagentStart          — binds the sole unbound handoff to the
        //                              official distinct child agent_id.
        //   * PostToolUseFailure     — cancels the exact still-unbound handoff
        //                              when the Agent spawn fails.
        //   * PermissionDenied       — same cancellation for a denied spawn.
        //
        // These previously hung off `stop.enabled`, `post_tool_use.enabled`, and
        // `permission_request.enabled` respectively. Because those flags are
        // independent of `pre_tool_use.enabled`, valid configurations could issue
        // a handoff that could never bind or be cleaned up; `pre_tool.rs` then
        // denies every later spawn with "already awaiting SubagentStart" until
        // the handoff expires, wedging verification. Co-gating here makes the
        // invariant structural: issuance installed => binding + both cleanup
        // routes installed; issuance absent => the whole group is absent, which
        // is fail-closed because no handoff can exist to bind or leak.
        //
        // All three handlers are pure handoff-lifecycle: each returns an empty
        // output unless the event is a `task-verifier` Task/Agent spawn, so
        // co-gating adds no behavior outside this lifecycle.

        // Must remain synchronous so verification cannot race binding.
        hooks.insert(
            "SubagentStart".to_string(),
            serde_json::json!([
                {
                    "matcher": "task-verifier",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook SubagentStart",
                            "timeout": 2000
                        }
                    ]
                }
            ]),
        );
        hooks.insert(
            "PostToolUseFailure".to_string(),
            serde_json::json!([
                {
                    "matcher": "Task|Agent",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PostToolUseFailure",
                            "timeout": 2000,
                            "async": true
                        }
                    ]
                }
            ]),
        );
        hooks.insert(
            "PermissionDenied".to_string(),
            serde_json::json!([
                {
                    "matcher": "Task|Agent",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PermissionDenied",
                            "timeout": 2000,
                            "async": true
                        }
                    ]
                }
            ]),
        );
    }

    if config.user_prompt_submit.enabled {
        hooks.insert(
            "UserPromptSubmit".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook UserPromptSubmit",
                            "timeout": config.user_prompt_submit.timeout
                        }
                    ]
                }
            ]),
        );
    }

    if config.permission_request.enabled {
        hooks.insert(
            "PermissionRequest".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PermissionRequest",
                            "timeout": config.permission_request.timeout
                        }
                    ]
                }
            ]),
        );
    }

    // async: true - external notifications, already spawns threads for webhooks
    if config.notification.enabled {
        let matcher = config.notification.matcher.join("|");
        hooks.insert(
            "Notification".to_string(),
            serde_json::json!([
                {
                    "matcher": matcher,
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook Notification",
                            "timeout": config.notification.timeout,
                            "async": true
                        }
                    ]
                }
            ]),
        );
    }

    if config.pre_compact.enabled {
        hooks.insert(
            "PreCompact".to_string(),
            serde_json::json!([
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": "cas hook PreCompact",
                            "timeout": config.pre_compact.timeout
                        }
                    ]
                }
            ]),
        );
    }

    // MessageDisplay hook (CC 2.1.152+) — Ink-crash guard + assistant-text
    // redaction. Registered unconditionally (guard is opt-in via config flag
    // `[hooks] message_display_guard = true`; the handler itself is a
    // zero-cost passthrough when the flag is absent or false).
    //
    // Uses a short timeout (1 s) since the handler does no I/O when the
    // guard is off and only regex + string operations when it's on.
    // Not async: MessageDisplay may block rendering until we respond, so we
    // must not defer into the background.
    hooks.insert(
        "MessageDisplay".to_string(),
        serde_json::json!([
            {
                "hooks": [
                    {
                        "type": "command",
                        "command": "cas hook MessageDisplay",
                        "timeout": 1000
                    }
                ]
            }
        ]),
    );

    let mut allow_permissions = get_cas_bash_permissions();
    allow_permissions.extend(get_cas_mcp_permissions());

    serde_json::json!({
        "permissions": {
            "allow": allow_permissions
        },
        "hooks": hooks,
        "statusLine": {
            "type": "command",
            "command": "cas statusline --with-session"
        }
    })
}

/// Upgrade only Cassy's legacy bare command; user statuslines and all other
/// settings retain their values. An already migrated file is never rewritten.
pub(super) fn migrate_claude_statusline(config_dir: &Path) -> anyhow::Result<()> {
    let path = config_dir.join("settings.json");
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", path.display())),
    };
    let mut settings: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| format!("Invalid JSON in {}; left unchanged", path.display()))?;
    let Some(command) = settings.pointer_mut("/statusLine/command") else { return Ok(()) };
    if matches!(command.as_str().map(str::trim), Some("cas statusline" | "cas status-line")) {
        *command = "cas statusline --with-session".into();
        std::fs::write(&path, canonical_json_pretty(&settings)?)
            .with_context(|| format!("Cannot update {}", path.display()))?;
    }
    Ok(())
}

/// Get suggested Bash permission patterns for Cassy commands
///
/// Claude Code 2.1.0+ supports wildcard patterns like `Bash(cas :*)` to allow
/// all Cassy CLI commands without individual prompts.
pub fn get_cas_bash_permissions() -> Vec<String> {
    vec![
        "Bash(cas :*)".to_string(),       // All Cassy commands
        "Bash(cas task:*)".to_string(),   // Task operations
        "Bash(cas search:*)".to_string(), // Search operations
        "Bash(cas add:*)".to_string(),    // Memory operations
    ]
}

/// Get MCP tool permission patterns for Cassy tools
///
/// Workers need these permissions to call mcp__cas__* tools without prompts.
pub fn get_cas_mcp_permissions() -> Vec<String> {
    vec![
        "mcp__cas__task".to_string(),
        "mcp__cas__coordination".to_string(),
        // cas-8563b (D2): supervisor fleet control, split out of coordination.
        "mcp__cas__factory".to_string(),
        "mcp__cas__memory".to_string(),
        "mcp__cas__search".to_string(),
        "mcp__cas__rule".to_string(),
        "mcp__cas__skill".to_string(),
        "mcp__cas__spec".to_string(),
        "mcp__cas__verification".to_string(),
        "mcp__cas__system".to_string(),
        "mcp__cas__pattern".to_string(),
        "mcp__cas__artifact".to_string(),
        "mcp__cas__theme".to_string(),
    ]
}

/// Configure Cassy as an MCP server via .mcp.json
///
/// Creates or updates .mcp.json in the project root to register Cassy.
/// This follows the Claude Code convention for project-level MCP configuration.
/// Returns Ok(true) if file was modified, Ok(false) if no changes needed.
pub fn configure_mcp_server(project_root: &Path) -> anyhow::Result<bool> {
    let mcp_json_path = project_root.join(".mcp.json");

    // Read existing content for comparison
    let existing_content = if mcp_json_path.exists() {
        Some(
            std::fs::read_to_string(&mcp_json_path)
                .context("Cannot read .mcp.json; left unchanged")?,
        )
    } else {
        None
    };

    // Read existing config or create new
    let mut config: serde_json::Value = match existing_content.as_ref() {
        Some(content) => serde_json::from_str(content)
            .context("Invalid JSON in .mcp.json; left unchanged")?,
        None => serde_json::json!({}),
    };

    // Validate before mutation: indexing a non-object can panic or replace null.
    let root = config
        .as_object_mut()
        .context("root must be a JSON object")
        .context("Invalid JSON in .mcp.json; left unchanged")?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("mcpServers must be a JSON object")
        .context("Invalid JSON in .mcp.json; left unchanged")?;

    // Add or update Cassy server config
    servers.insert(
        "cas".to_string(),
        serde_json::json!({
            "command": "cas",
            "args": ["serve"]
        }),
    );

    // Write back with pretty formatting
    let formatted = canonical_json_pretty(&config)?;

    // Check if content actually changed
    if existing_content.as_ref() == Some(&formatted) {
        return Ok(false);
    }

    std::fs::write(&mcp_json_path, formatted)?;
    Ok(true)
}

/// Codex MCP key for the Cassy server: one key across user config, project
/// config and factory spawn overrides, so Codex starts one `cas serve`.
pub(crate) const CODEX_CAS_SERVER_KEY: &str = "cs";

/// Configure Cassy for Codex via `.codex/config.toml` and `.codex/hooks.json`.
///
/// Registers the MCP server and installs native Codex `PreToolUse` and
/// `PostToolUse` hooks for shell/unified-exec calls. Codex documents both shell
/// commands and `exec_command` under the canonical `Bash` matcher:
/// <https://developers.openai.com/codex/config-advanced#hooks>
///
/// Returns `Ok(true)` if either file was modified, `Ok(false)` if no changes
/// were needed.
pub fn configure_codex_mcp_server(project_root: &Path) -> anyhow::Result<bool> {
    let codex_dir = project_root.join(".codex");
    configure_codex_dir(&codex_dir, CodexHookLayer::Project)
}

/// Configure the Codex files in an explicit config directory. The user-level
/// distribution path uses this with `~/.codex`; project provisioning uses the
/// public project-root wrapper above.
pub fn configure_codex_user_config(codex_dir: &Path) -> anyhow::Result<bool> {
    configure_codex_dir(codex_dir, CodexHookLayer::User)
}

/// Which Codex hook layer a generated `hooks.json` belongs to (cas-d0fe).
///
/// Codex runs every matching handler from the user and project layers, so a
/// lifecycle handler in both would run twice per event. Lifecycle handlers and
/// the MCP policy matcher therefore live only in the user layer; the project
/// layer, usually tracked in git, keeps the tool guards it always had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexHookLayer {
    Project,
    User,
}

fn configure_codex_dir(codex_dir: &Path, layer: CodexHookLayer) -> anyhow::Result<bool> {
    configure_codex_dir_excluding(codex_dir, layer, false, false)
}

pub(crate) fn configure_codex_project_files(project_root: &Path, skip_config: bool, skip_hooks: bool) -> anyhow::Result<bool> {
    configure_codex_dir_excluding(&project_root.join(".codex"), CodexHookLayer::Project, skip_config, skip_hooks)
}

// gate-audit[skip_config]: selector Preserves existing Codex configuration while projecting other tooling.
// gate-audit[skip_hooks]: selector Preserves existing Codex hook configuration while projecting other tooling.
fn configure_codex_dir_excluding(codex_dir: &Path, layer: CodexHookLayer, skip_config: bool, skip_hooks: bool) -> anyhow::Result<bool> {
    if skip_config {
        return if skip_hooks { Ok(false) } else { configure_codex_tool_hooks(codex_dir, layer) };
    }
    let config_path = codex_dir.join("config.toml");

    if !codex_dir.exists() {
        std::fs::create_dir_all(&codex_dir)?;
    }

    let existing_content = if config_path.exists() {
        Some(std::fs::read_to_string(&config_path)?)
    } else {
        None
    };

    let mut config: toml::Value = match existing_content.as_ref() {
        Some(content) => toml::from_str(content)
            .map_err(|e| anyhow::anyhow!("Failed to parse .codex/config.toml: {e}"))?,
        None => toml::Value::Table(Map::new()),
    };

    let root = config
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("config.toml is not a table"))?;

    let mcp_servers = root
        .entry("mcp_servers")
        .or_insert_with(|| toml::Value::Table(Map::new()));
    let mcp_servers = mcp_servers
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("mcp_servers is not a table"))?;

    // cas-8a20: Codex merges `[mcp_servers.*]` across the user config, each
    // project layer and the factory's spawn-injected `cs` overrides, and
    // starts one `cas serve` per distinct key. Converge every Cassy entry onto
    // the canonical `cs` key (tool prefix `mcp__cs__`) so all layers merge
    // into a single server. The surviving entry is `cs` when present, else
    // the legacy `cas` key, else the first entry whose command is `cas`.
    let key = CODEX_CAS_SERVER_KEY.to_string();
    let cassy_keys: Vec<String> = mcp_servers
        .iter()
        .filter(|(name, value)| {
            name.as_str() == CODEX_CAS_SERVER_KEY
                || name.as_str() == "cas"
                || value.get("command") == Some(&toml::Value::String("cas".to_string()))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let source_key = [CODEX_CAS_SERVER_KEY, "cas"]
        .into_iter()
        .find(|preferred| cassy_keys.iter().any(|name| name == preferred))
        .map(str::to_string)
        .or_else(|| cassy_keys.first().cloned());
    let mut changed = false;
    if let Some((source_key, survivor)) =
        source_key.and_then(|source| mcp_servers.remove_entry(&source))
    {
        for duplicate in cassy_keys.iter().filter(|name| **name != source_key) {
            mcp_servers.remove(duplicate);
            changed = true;
        }
        if source_key != key {
            changed = true;
        }
        mcp_servers.insert(key.clone(), survivor);
    }

    match mcp_servers.get_mut(&key) {
        Some(entry) => {
            let entry = entry
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("mcp_servers.{key} is not a table"))?;

            let desired_command = toml::Value::String("cas".to_string());
            if entry.get("command") != Some(&desired_command) {
                entry.insert("command".to_string(), desired_command);
                changed = true;
            }

            let desired_args = toml::Value::Array(vec![toml::Value::String("serve".to_string())]);
            if entry.get("args") != Some(&desired_args) {
                entry.insert("args".to_string(), desired_args);
                changed = true;
            }

            // Ensure Codex fallback session is enabled by default
            let env = entry
                .entry("env")
                .or_insert_with(|| toml::Value::Table(Map::new()));
            let env = env
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("mcp_servers.{key}.env is not a table"))?;
            if !env.contains_key("CAS_CODEX_FALLBACK_SESSION") {
                env.insert(
                    "CAS_CODEX_FALLBACK_SESSION".to_string(),
                    toml::Value::String("1".to_string()),
                );
                changed = true;
            }
        }
        None => {
            let mut entry = Map::new();
            entry.insert(
                "command".to_string(),
                toml::Value::String("cas".to_string()),
            );
            entry.insert(
                "args".to_string(),
                toml::Value::Array(vec![toml::Value::String("serve".to_string())]),
            );
            let mut env = Map::new();
            env.insert(
                "CAS_CODEX_FALLBACK_SESSION".to_string(),
                toml::Value::String("1".to_string()),
            );
            entry.insert("env".to_string(), toml::Value::Table(env));
            mcp_servers.insert(key, toml::Value::Table(entry));
            changed = true;
        }
    }

    // Codex's stdio MCP environment is curated. Keep names (not operator path
    // values) in managed files, appending without replacing existing grants or
    // explicit env settings. The same exact list is used by factory spawns.
    let entry = mcp_servers
        .get_mut(CODEX_CAS_SERVER_KEY)
        .and_then(toml::Value::as_table_mut)
        .expect("Cassy MCP entry was normalized above");
    let env_vars = entry
        .entry("env_vars")
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| {
            anyhow::anyhow!("mcp_servers.{CODEX_CAS_SERVER_KEY}.env_vars is not an array")
        })?;
    for &name in cas_pty::TOOL_CACHE_ENV {
        let present = env_vars.iter().any(|value| {
            value.as_str() == Some(name)
                || value.get("name").and_then(toml::Value::as_str) == Some(name)
        });
        if !present {
            env_vars.push(toml::Value::String(name.to_string()));
            changed = true;
        }
    }

    let hooks_changed = !skip_hooks && configure_codex_tool_hooks(&codex_dir, layer)?;

    if changed {
        let generated: toml_edit::DocumentMut = toml::to_string_pretty(&config)?.parse()?;
        let mut document: toml_edit::DocumentMut =
            existing_content.as_deref().unwrap_or_default().parse()?;
        if document.get("mcp_servers").is_none() {
            document["mcp_servers"] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        let servers = document["mcp_servers"]
            .as_table_like_mut()
            .ok_or_else(|| anyhow::anyhow!("mcp_servers is not a table"))?;
        for old in &cassy_keys {
            servers.remove(old);
        }
        servers.insert(
            CODEX_CAS_SERVER_KEY,
            generated["mcp_servers"][CODEX_CAS_SERVER_KEY].clone(),
        );
        let formatted = document.to_string();
        if existing_content.as_ref() != Some(&formatted) {
            std::fs::write(&config_path, formatted)?;
        }
    }

    Ok(changed || hooks_changed)
}

/// Install a project-local Codex configuration and its two required trust
/// registrations. Codex ignores a project `.codex` layer until the project is
/// trusted, and then skips every non-managed hook until its current handler
/// hash is trusted. Both registrations are durable, locked transactions in
/// `cas_pty::codex_trust`; neither leaves an interactive prompt for the first
/// Codex session to resolve.
// gate-audit[skip_config]: selector Chooses which configuration files to provision; no request policy is relaxed.
// gate-audit[skip_hooks]: selector Chooses which hook files to provision; no runtime hook decision is changed.
pub(crate) fn provision_codex_project_excluding(project_root: &Path, skip_config: bool, skip_hooks: bool) -> anyhow::Result<bool> {
    if !skip_config && !skip_hooks { return provision_codex_project(project_root); }
    let configured = configure_codex_project_files(project_root, skip_config, skip_hooks)?;
    let mut user_changed = false;
    if !skip_hooks {
        let home = cas_pty::codex_home().ok_or_else(|| anyhow::anyhow!("could not resolve Codex home"))?;
        let identity = cas_pty::CodexHookIdentity::for_worker();
        user_changed = prepare_codex_user_hooks(&home.join("config.toml"), &home.join("hooks.json"), &identity)?;
        match cas_pty::ensure_project_trusted_in(&home.join("config.toml"), project_root)? {
            cas_pty::CodexTrustOutcome::Skipped(reason) => anyhow::bail!("Codex project trust could not be verified: {reason}"),
            _ => {}
        }
        trust_codex_hooks(
            &home.join("config.toml"),
            &project_root.join(".codex/hooks.json"),
            &identity,
        )?;
    }
    Ok(configured || user_changed)
}

/// Converge the user-level CAS hooks under `identity`; like [`trust_codex_hooks`],
/// a Codex whose version cannot be read leaves them for the launch to settle.
fn prepare_codex_user_hooks(
    config_path: &Path,
    hooks_path: &Path,
    identity: &cas_pty::CodexHookIdentity,
) -> anyhow::Result<bool> {
    if let Err(error) = identity.hashing() {
        tracing::warn!(
            %error,
            hooks = %hooks_path.display(),
            "Codex user hooks not converged; the first Codex worker launch settles them"
        );
        return Ok(false);
    }
    Ok(cas_pty::prepare_cas_user_hooks_in(config_path, hooks_path, identity)?)
}

/// Pre-register Cassy's Codex hook trust for `hooks_path` under `identity`.
///
/// Provisioning runs before any worker launch, so a Codex whose version cannot
/// be read registers nothing here and says so. The launch refuses to guess the
/// trust hash and registers it once the version is readable (cas-9c16).
fn trust_codex_hooks(
    config_path: &Path,
    hooks_path: &Path,
    identity: &cas_pty::CodexHookIdentity,
) -> anyhow::Result<()> {
    if let Err(error) = identity.hashing() {
        tracing::warn!(
            %error,
            hooks = %hooks_path.display(),
            "Codex hook trust not registered; the first Codex worker launch registers it"
        );
        return Ok(());
    }
    cas_pty::ensure_cas_hooks_trusted_in(config_path, hooks_path, identity)?;
    Ok(())
}

pub fn provision_codex_project(project_root: &Path) -> anyhow::Result<bool> {
    let codex_home = cas_pty::codex_home().ok_or_else(|| {
        anyhow::anyhow!("could not resolve CODEX_HOME or a home directory for Codex trust")
    })?;
    provision_codex_project_with_config(
        project_root,
        &codex_home.join("config.toml"),
        &cas_pty::CodexHookIdentity::for_worker(),
    )
}

/// Testable form of [`provision_codex_project`] with an explicit user config.
/// A project `hooks.json` is evaluated against the user's global `config.toml`,
/// never its sibling project config, so both trust registrations share this
/// explicit target.
fn provision_codex_project_with_config(
    project_root: &Path,
    user_config_path: &Path,
    identity: &cas_pty::CodexHookIdentity,
) -> anyhow::Result<bool> {
    let configured = configure_codex_mcp_server(project_root)?;
    let user_hooks = user_config_path.with_file_name("hooks.json");
    let user_changed = prepare_codex_user_hooks(user_config_path, &user_hooks, identity)?;
    match cas_pty::ensure_project_trusted_in(user_config_path, project_root)? {
        cas_pty::CodexTrustOutcome::Added(_) | cas_pty::CodexTrustOutcome::AlreadyPresent => {}
        cas_pty::CodexTrustOutcome::Skipped(reason) => {
            anyhow::bail!("Codex project trust could not be verified: {reason}");
        }
    }
    let hooks_path = project_root.join(".codex/hooks.json");
    trust_codex_hooks(user_config_path, &hooks_path, identity)?;
    Ok(configured || user_changed)
}

/// Configure and trust the user-level Codex installation. User-level hooks do
/// not depend on a project trust entry, but their own hash state still lives in
/// this same `config.toml` and must be registered before Codex can run them.
pub fn provision_codex_user_config(codex_dir: &Path) -> anyhow::Result<bool> {
    provision_codex_user_config_with(codex_dir, &cas_pty::CodexHookIdentity::for_worker())
}

/// Testable form of [`provision_codex_user_config`] with an explicit identity.
fn provision_codex_user_config_with(
    codex_dir: &Path,
    identity: &cas_pty::CodexHookIdentity,
) -> anyhow::Result<bool> {
    let configured = configure_codex_user_config(codex_dir)?;
    trust_codex_hooks(
        &codex_dir.join("config.toml"),
        &codex_dir.join("hooks.json"),
        identity,
    )?;
    Ok(configured)
}

/// Codex seconds for the lifecycle handlers (cas-d0fe). SessionStart builds
/// the orientation context; Stop may record a session summary. Both stay well
/// under Codex's 600-second default so a wedged handler cannot hold a turn.
const CODEX_SESSION_START_TIMEOUT_SECS: u64 = 30;
const CODEX_STOP_TIMEOUT_SECS: u64 = 60;

/// One Cassy-owned handler in a generated Codex `hooks.json`.
struct CodexHandlerSpec {
    event: &'static str,
    command: &'static str,
    /// `None` writes no `matcher` key (events whose matcher Codex ignores).
    matcher: Option<String>,
    timeout: u64,
    /// Write `onFailure: "block"`: a failed or timed-out handler denies the tool
    /// instead of letting it run. Codex 0.173+ reads it; older Codex ignores it.
    fail_closed: bool,
}

fn codex_handler_specs(layer: CodexHookLayer) -> Vec<CodexHandlerSpec> {
    let mut specs = vec![
        CodexHandlerSpec {
            event: "PreToolUse",
            command: "CAS_HOOK_HARNESS=codex cas hook PreToolUse",
            matcher: Some(codex_hook_matcher("PreToolUse", layer)),
            timeout: cas_pty::CODEX_PRE_TOOL_TIMEOUT_SECS,
            fail_closed: true,
        },
        CodexHandlerSpec {
            event: "PostToolUse",
            command: "cas hook PostToolUse",
            matcher: Some(codex_hook_matcher("PostToolUse", layer)),
            timeout: 3,
            fail_closed: false,
        },
    ];
    if layer == CodexHookLayer::User {
        specs.push(CodexHandlerSpec {
            event: "UserPromptSubmit",
            command: "CAS_HOOK_HARNESS=codex cas hook UserPromptSubmit",
            matcher: None,
            timeout: 3,
            fail_closed: false,
        });
        specs.push(CodexHandlerSpec {
            event: "SessionStart",
            command: "CAS_HOOK_HARNESS=codex cas hook SessionStart",
            matcher: Some("startup|resume|clear|compact".to_string()),
            timeout: CODEX_SESSION_START_TIMEOUT_SECS,
            fail_closed: false,
        });
        specs.push(CodexHandlerSpec {
            event: "Stop",
            command: "CAS_HOOK_HARNESS=codex cas hook Stop",
            matcher: None,
            timeout: CODEX_STOP_TIMEOUT_SECS,
            fail_closed: false,
        });
    }
    specs
}

/// Install Cassy's command guards, task-anchor hook and (user layer only)
/// lifecycle handlers using Codex's native `hooks.json` schema.
///
/// PreToolUse gets a generous response budget and `onFailure: "block"` (Codex
/// 0.173+; older Codex ignores the key) so a failed guard denies the tool;
/// PostToolUse remains three seconds and fail-open. Codex timeout units are seconds. Existing
/// non-Cassy hook groups are preserved, while older Cassy entries are converged to these exact matchers and
/// handlers.
fn configure_codex_tool_hooks(codex_dir: &Path, layer: CodexHookLayer) -> anyhow::Result<bool> {
    let hooks_path = codex_dir.join("hooks.json");
    let existing_content = if hooks_path.exists() {
        Some(std::fs::read_to_string(&hooks_path)?)
    } else {
        None
    };
    let mut config: serde_json::Value = match existing_content.as_ref() {
        Some(content) => serde_json::from_str(content)
            .map_err(|e| anyhow::anyhow!("Failed to parse .codex/hooks.json: {e}"))?,
        None => serde_json::json!({}),
    };
    let root = config
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("hooks.json is not an object"))?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("hooks.json `hooks` is not an object"))?;
    for spec in codex_handler_specs(layer) {
        let event = spec.event;
        let command = spec.command;
        let groups = hooks
            .entry(event)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| anyhow::anyhow!("hooks.json `hooks.{event}` is not an array"))?;

        // Cassy owns both the current harness-aware command and the pre-cas-a53c
        // form. Remove either before adding the canonical entry so an upgrade
        // never leaves two registrations for the same Codex event.
        let legacy_command = format!("cas hook {event}");
        for group in groups.iter_mut() {
            if let Some(handlers) = group.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                handlers.retain(|handler| !matches!(handler.get("command").and_then(|v| v.as_str()), Some(existing) if existing == command || existing == legacy_command));
            }
        }
        groups.retain(|group| {
            !group
                .get("hooks")
                .and_then(|h| h.as_array())
                .is_some_and(Vec::is_empty)
        });
        let mut handler = serde_json::json!({
            "type": "command",
            "command": command,
            "timeout": spec.timeout
        });
        if spec.fail_closed {
            handler["onFailure"] = "block".into();
        }
        let mut group = serde_json::json!({ "hooks": [handler] });
        if let Some(matcher) = spec.matcher {
            group["matcher"] = matcher.into();
        }
        groups.push(group);
    }

    let formatted = canonical_json_pretty(&config)?;
    if existing_content.as_ref() == Some(&formatted) {
        return Ok(false);
    }
    std::fs::write(hooks_path, formatted)?;
    Ok(true)
}

/// cas-49c0: the Codex hook matcher for `event`. PreToolUse must also see
/// `apply_patch`, Codex's file-edit tool, so the worker write guard covers
/// edits and not only shell commands. Codex reports those calls with
/// `tool_name: "apply_patch"` whichever matcher selects them.
///
/// cas-d0fe: Codex 0.163 PreToolUse also sees MCP calls as
/// `mcp__<server>__<tool>`, so the user layer adds Claude's Slack/Violet
/// policy alternation and the transport guard covers Codex MCP writes.
fn codex_hook_matcher(event: &str, layer: CodexHookLayer) -> String {
    match (event, layer) {
        ("PreToolUse", CodexHookLayer::User) => format!(
            "^(Bash|apply_patch)$|{}",
            crate::config::hooks::SLACK_POLICY_MATCHER
        ),
        ("PreToolUse", CodexHookLayer::Project) => "^(Bash|apply_patch)$".to_string(),
        ("PostToolUse", _) => "^Bash$|^mcp__cs__".to_string(),
        _ => "^Bash$".to_string(),
    }
}

#[cfg(test)]
mod codex_provision_tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn codex_pre_tool_hook_also_guards_apply_patch_cas_49c0() {
        let project = regex::Regex::new(&codex_hook_matcher("PreToolUse", CodexHookLayer::Project)).unwrap();
        for tool in ["Bash", "apply_patch"] {
            assert!(project.is_match(tool));
        }
        assert!(!project.is_match("mcp__cs__coordination"));
        let post = regex::Regex::new(&codex_hook_matcher("PostToolUse", CodexHookLayer::User)).unwrap();
        for tool in ["Bash", "mcp__cs__coordination", "mcp__cs__task", "mcp__cs__artifact"] {
            assert!(post.is_match(tool), "{tool}");
        }
        // cas-d0fe: the user layer also routes Slack/Violet MCP calls through
        // the same policy Claude's PreToolUse matcher covers.
        let user = codex_hook_matcher("PreToolUse", CodexHookLayer::User);
        let re = regex::Regex::new(&user).unwrap();
        for tool in [
            "Bash",
            "apply_patch",
            "mcp__violet__violet_post",
            "mcp__cs__artifact",
        ] {
            assert!(
                re.is_match(tool),
                "{tool} must reach the Codex PreToolUse policy"
            );
        }
        assert!(!re.is_match("mcp__cs__task"));
    }

    #[test]
    fn project_provisioning_writes_both_trust_layers_idempotently() {
        let project = TempDir::new().unwrap();
        let user_home = TempDir::new().unwrap();
        let user_config = user_home.path().join("config.toml");
        std::fs::write(&user_config, "model = \"gpt-5\"\n# retain this\n").unwrap();
        let user_hooks = user_home.path().join("hooks.json");
        std::fs::write(&user_hooks, r#"{"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"CAS_HOOK_HARNESS=codex cas hook PreToolUse","timeout":120}]}],"PostToolUse":[{"matcher":"^Bash$","hooks":[{"type":"command","command":"cas hook PostToolUse","timeout":3}]}]}}"#).unwrap();

        let identity = cas_pty::CodexHookIdentity::known(cas_pty::CodexHookHashing::OnFailureAware);
        assert!(
            provision_codex_project_with_config(project.path(), &user_config, &identity).unwrap()
        );
        let after_first = std::fs::read_to_string(&user_config).unwrap();
        let config: toml::Value = toml::from_str(&after_first).unwrap();
        let project_key = project.path().to_string_lossy().to_string();
        assert_eq!(
            config
                .get("projects")
                .and_then(|projects| projects.get(&project_key))
                .and_then(|project| project.get("trust_level"))
                .and_then(toml::Value::as_str),
            Some("trusted"),
            "project-local .codex is ignored until this user-level entry exists"
        );
        let hooks_path = project.path().join(".codex/hooks.json");
        let state = config
            .get("hooks")
            .and_then(|hooks| hooks.get("state"))
            .expect("Cassy hook hashes must be trusted in the same user config");
        let pre_key = format!("{}:pre_tool_use:0:0", hooks_path.display());
        let post_key = format!("{}:post_tool_use:0:0", hooks_path.display());
        assert!(state.get(&pre_key).is_some());
        assert!(state.get(&post_key).is_some());
        let user: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&user_hooks).unwrap()).unwrap();
        assert_eq!(user["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "CAS_HOOK_HARNESS=codex cas hook UserPromptSubmit");
        assert!(state.get(format!("{}:user_prompt_submit:0:0", user_hooks.display())).is_some());
        assert!(after_first.contains("# retain this"));

        assert!(
            !provision_codex_project_with_config(project.path(), &user_config, &identity).unwrap(),
            "the second provisioning run must not rewrite config.toml or hooks.json"
        );
        assert_eq!(std::fs::read_to_string(&user_config).unwrap(), after_first);
    }

    #[test]
    fn user_provisioning_registers_global_hook_state_in_its_own_config() {
        let codex_dir = TempDir::new().unwrap();
        let identity = cas_pty::CodexHookIdentity::known(cas_pty::CodexHookHashing::OnFailureAware);
        assert!(provision_codex_user_config_with(codex_dir.path(), &identity).unwrap());
        let config: toml::Value =
            toml::from_str(&std::fs::read_to_string(codex_dir.path().join("config.toml")).unwrap())
                .unwrap();
        let hooks_path = codex_dir.path().join("hooks.json");
        let state = config
            .get("hooks")
            .and_then(|hooks| hooks.get("state"))
            .expect("trusted hook state missing");
        let pre_key = format!("{}:pre_tool_use:0:0", hooks_path.display());
        let post_key = format!("{}:post_tool_use:0:0", hooks_path.display());
        assert!(state.get(&pre_key).is_some());
        assert!(state.get(&post_key).is_some());

        // cas-d0fe: the user layer carries the lifecycle handlers, Stop without
        // a matcher key, and Codex would start them without a review prompt.
        let hooks: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert_eq!(
            hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "CAS_HOOK_HARNESS=codex cas hook SessionStart"
        );
        assert!(hooks["hooks"]["Stop"][0].get("matcher").is_none());
        let readiness = cas_pty::codex_launch_readiness(
            &codex_dir.path().join("config.toml"),
            codex_dir.path(),
            codex_dir.path(),
            &identity,
        )
        .unwrap();
        let cas_hooks: Vec<_> = readiness
            .hooks
            .iter()
            .filter(|hook| hook.cas_owned)
            .collect();
        assert_eq!(cas_hooks.len(), 5, "{cas_hooks:?}");
        assert!(
            cas_hooks
                .iter()
                .all(|hook| hook.trust == cas_pty::CodexHookTrust::Trusted),
            "{cas_hooks:?}"
        );

        // The project layer (usually tracked) never duplicates them.
        let project = TempDir::new().unwrap();
        configure_codex_mcp_server(project.path()).unwrap();
        let project_hooks =
            std::fs::read_to_string(project.path().join(".codex/hooks.json")).unwrap();
        assert!(!project_hooks.contains("SessionStart") && !project_hooks.contains("\"Stop\""));
    }

    #[test]
    fn codex_hooks_drain_ten_then_two_pending_messages_and_mid_turn_mail() {
        use cas_core::hooks::types::{HookInput, HookSpecificOutput};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", "codex-supervisor");
        env.set("CAS_FACTORY_SESSION", "codex-mail");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let config = project.path().join("account");
        provision_codex_user_config(&config).unwrap();
        let hooks: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(config.join("hooks.json")).unwrap()).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let bodies: Vec<_> = (0..12).map(|i| format!("payload-{i:02}")).collect();
        let ids: Vec<_> = bodies.iter().map(|body| queue.enqueue_with_session("worker", "supervisor", body, "codex-mail").unwrap()).collect();
        assert_eq!(hooks["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "CAS_HOOK_HARNESS=codex cas hook UserPromptSubmit");
        let mut input = HookInput {
            session_id: "codex-mail-native".into(), cwd: project.path().to_string_lossy().into_owned(),
            hook_event_name: "UserPromptSubmit".into(), user_prompt: Some("continue".into()),
            agent_role: Some("supervisor".into()), ..Default::default()
        };
        let output = crate::hooks::handle_hook("UserPromptSubmit", input.clone()).unwrap();
        let Some(HookSpecificOutput::UserPromptSubmit { additional_context }) = output.hook_specific_output else { panic!("missing turn context") };
        for (index, (id, body)) in ids.iter().zip(&bodies).enumerate() {
            assert_eq!(additional_context.matches(body).count(), usize::from(index < 10));
            assert_eq!(queue.message_delivery_report(*id).unwrap().unwrap().delivered_at.is_some(), index < 10);
        }
        let output = crate::hooks::handle_hook("UserPromptSubmit", input.clone()).unwrap();
        let Some(HookSpecificOutput::UserPromptSubmit { additional_context }) = output.hook_specific_output else { panic!("missing next turn context") };
        for (index, (id, body)) in ids.iter().zip(&bodies).enumerate() {
            assert_eq!(additional_context.matches(body).count(), usize::from(index >= 10));
            assert!(queue.message_delivery_report(*id).unwrap().unwrap().delivered_at.is_some());
        }
        let labels = ["payload-large-a", "payload-large-b"];
        let large_bodies = labels.map(|label| format!("{label}{}", "界".repeat(2400)));
        let large_ids: Vec<_> = large_bodies.iter().map(|body| queue.enqueue_with_session("worker", "supervisor", body, "codex-mail").unwrap()).collect();
        for turn in 0..2 {
            let output = crate::hooks::handle_hook("UserPromptSubmit", input.clone()).unwrap();
            let Some(HookSpecificOutput::UserPromptSubmit { additional_context }) = output.hook_specific_output else { panic!("missing character-bounded turn context") };
            for (index, (id, body)) in large_ids.iter().zip(&large_bodies).enumerate() {
                assert!(!additional_context.contains(body));
                assert_eq!(additional_context.matches(labels[index]).count(), usize::from(index == turn));
                assert_eq!(additional_context.contains(&format!("notification_id={id}")), index == turn);
                assert_eq!(queue.message_delivery_report(*id).unwrap().unwrap().delivered_at.is_some(), index <= turn);
            }
        }
        let tool = "mcp__cs__coordination";
        let matcher = hooks["hooks"]["PostToolUse"][0]["matcher"].as_str().unwrap();
        assert!(regex::Regex::new(matcher).unwrap().is_match(tool));
        let id = queue.enqueue_with_session("worker", "supervisor", "payload-mid-turn", "codex-mail").unwrap();
        input.hook_event_name = "PostToolUse".into();
        input.tool_name = Some(tool.into());
        let output = crate::hooks::handle_hook("PostToolUse", input).unwrap();
        let encoded = serde_json::to_string(&output).unwrap();
        assert_eq!(encoded.matches("payload-mid-turn").count(), 1);
        assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_some());
    }
}

#[cfg(test)]
mod turn_context_tests {
    #[test]
    fn post_tool_context_runs_synchronously_for_read_and_mcp_tools() {
        let hooks = super::get_cas_hooks_config(&crate::config::HookConfig::default());
        let hook = &hooks["hooks"]["PostToolUse"][0];
        assert_eq!(hook["matcher"], "*");
        assert!(hook["hooks"][0].get("async").is_none());
    }
}
