//! Antigravity (`agy`) config for factory agents (EPIC cas-1314).
//!
//! agy has no per-launch hook or MCP flag. It reads user hooks from
//! `~/.gemini/config/hooks.json` and MCP servers from
//! `~/.gemini/config/mcp_config.json`, so Cassy owns exactly two entries in
//! those shared files and leaves every other key alone:
//!
//! - the `cas` hook group (PreToolUse, PostToolUse, SessionStart, Stop,
//!   PreInvocation), each command `CAS_HOOK_HARNESS=agy cas hook <Event>`;
//!   PreToolUse alone runs inside a fail-closed wrapper ([`pre_tool_command`]),
//!   and PreInvocation is agy's turn-start hook, so it runs `cas hook
//!   UserPromptSubmit` (see [`PRE_INVOCATION_TIMEOUT_SECS`]);
//! - the `cas` MCP server (`cas serve`, eager so tools are `mcp_cas_<tool>`).
//!
//! A global hooks file is used because it is the one location measured to load
//! at startup with no workspace-trust step. A file that is not a JSON object is
//! refused, never overwritten; a missing or empty one starts from `{}`.
//!
//! A factory pane has no human at it, and agy 1.5.26 parks an interactive
//! launch on two prompts (measured under a pty): the first-run onboarding
//! wizard (`cache/onboarding.json` not all `true`) and "Do you trust the
//! contents of this project?" for a workspace missing from `trustedWorkspaces`
//! in `settings.json`. [`ensure_agy_workspace_ready_in`] settles both before
//! launch; a print-mode (`-p`) run never shows either.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::CODEX_PRE_TOOL_TIMEOUT_SECS;
use crate::native_session::{record_in, recorded_in, safe_name};

const HOOK_GROUP: &str = "cas";
const MCP_SERVER: &str = "cas";

/// Under a project's `.cas`: one private `--gemini-dir` per agent that runs over ACP.
pub const AGY_AGENTS_DIRECTORY: &str = "agy/agents";

/// `~/.gemini/config`, where agy reads `hooks.json` and `mcp_config.json`.
pub fn agy_config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".gemini").join("config"))
}

/// `~/.gemini/antigravity-cli`, where agy keeps its trust list and onboarding
/// state.
pub fn agy_state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".gemini").join("antigravity-cli"))
}

/// How long the PreToolUse wrapper waits for `cas` before it refuses the call.
/// It must stay below the hook `timeout` agy enforces (units measured as
/// seconds under agy 1.5.26: a 1 s timeout killed a 4 s hook, a 10 s one let a
/// 2 s hook deny), because agy kills a timed-out hook's whole process group and
/// since 1.5.25 lets the call run when that happens.
const PRE_TOOL_WATCHDOG_SECS: u64 = 90;

const GUARD_UNAVAILABLE_DENY: &str = r#"{"decision":"deny","reason":"Cassy guard unavailable: cas hook PreToolUse did not answer (missing binary, crash, timeout or unparseable reply), so this tool call was refused. Retry; if it keeps failing the operator must repair the cas install."}"#;

/// Environment variable the PreToolUse wrapper sets so that `cas hook
/// PreToolUse` seals its agy reply with [`seal_pre_tool_reply`]. A bare
/// `cas hook PreToolUse` (an install from before the wrapper) still prints just
/// the JSON line agy reads.
pub const PRE_TOOL_SEAL_ENV: &str = "CAS_AGY_PRE_TOOL_SEAL";

/// `json` and then, on a second line, its length in bytes: the form the
/// PreToolUse wrapper requires from `cas`, so a reply cut off mid-write (which
/// agy would run the call on) cannot pass for a whole one.
pub fn seal_pre_tool_reply(json: &str) -> String {
    format!("{json}\n{}", json.len())
}

/// The PreToolUse hook command, which refuses the call whenever the guard
/// cannot answer.
///
/// agy 1.5.25+ lets a call run when a user `PreToolUse` hook is missing, times
/// out (default 30 s), prints invalid JSON or an unknown decision, and only an
/// exit 0 with `{"decision":"deny"}` blocks one. So the guard is not the hook:
/// `sh` runs `cas hook PreToolUse` under a `watchdog_secs` limit (`timeout`,
/// else `perl alarm`; with neither the call is refused) with
/// [`PRE_TOOL_SEAL_ENV`] set, passes agy's JSON on stdin, and prints `cas`'s
/// JSON line only when the reply is exactly two lines: a JSON line starting
/// `{"decision":"` and its byte count (see [`seal_pre_tool_reply`]), measured
/// under `LC_ALL=C`. Shape alone cannot show a reply is whole (a deny cut off
/// before its end still looks like one); the count can. A missing binary, a
/// crash, a hang, or a truncated, unsealed or padded reply prints the deny
/// instead. The wrapper only needs `sh`, so it does not depend on `cas`
/// surviving, but it cannot cover `sh` itself being killed or agy not loading
/// the hook file.
fn pre_tool_command(watchdog_secs: u64) -> String {
    format!(
        "g() {{ if command -v timeout >/dev/null 2>&1; then timeout -k 2 {watchdog_secs} \"$@\"; \
         else perl -e 'alarm {watchdog_secs}; exec @ARGV' \"$@\"; fi; }}; \
         CAS_HOOK_HARNESS=agy; export CAS_HOOK_HARNESS; {PRE_TOOL_SEAL_ENV}=1; export {PRE_TOOL_SEAL_ENV}; \
         nl=$(printf '\\nx'); nl=${{nl%x}}; out=$(g cas hook PreToolUse); LC_ALL=C; ok=; \
         case $out in *\"$nl\"*) json=${{out%\"$nl\"*}}; cnt=${{out##*\"$nl\"}}; \
         case $json in *\"$nl\"*|'') ;; '{{\"decision\":\"'*) \
         case $cnt in ''|*[!0-9]*) ;; *) [ \"$cnt\" = \"${{#json}}\" ] && ok=1;; esac;; esac;; esac; \
         if [ -n \"$ok\" ]; then printf '%s\\n' \"$json\"; else printf '%s\\n' '{GUARD_UNAVAILABLE_DENY}'; fi; exit 0"
    )
}

fn command(event: &str) -> Value {
    json!({ "type": "command", "command": format!("CAS_HOOK_HARNESS=agy cas hook {event}") })
}

/// Tool events nest handlers under a matcher; the others are flat handlers.
fn matched(mut handler: Value) -> Value {
    handler["timeout"] = CODEX_PRE_TOOL_TIMEOUT_SECS.into();
    json!([{ "matcher": "*", "hooks": [handler] }])
}

/// How long agy waits for the PreInvocation hook before it carries on without
/// it. Measured on agy 1.5.26: a hook that exits 1, prints non-JSON or outlives
/// this timeout never stops the turn (a hung one is killed at the timeout), so
/// the safe failure of a delivery hook is "nothing delivered, mail left unread",
/// and no wrapper is needed. Without a `timeout` agy waited the whole 20 s a
/// hung hook slept.
const PRE_INVOCATION_TIMEOUT_SECS: u64 = 30;

/// The PreInvocation hook: agy's equivalent of UserPromptSubmit. It fires before
/// every model call. Only the first call drains mail because agy ignores
/// system messages injected after a tool result. Later calls can confirm
/// messages already delivered through `lastUserInput`.
fn pre_invocation() -> Value {
    let mut handler = command("UserPromptSubmit");
    handler["timeout"] = PRE_INVOCATION_TIMEOUT_SECS.into();
    json!([handler])
}

fn cas_hook_group() -> Value {
    let pre_tool =
        json!({ "type": "command", "command": pre_tool_command(PRE_TOOL_WATCHDOG_SECS) });
    json!({
        "PreToolUse": matched(pre_tool),
        "PostToolUse": matched(command("PostToolUse")),
        "SessionStart": [command("SessionStart")],
        "Stop": [command("Stop")],
        "PreInvocation": pre_invocation(),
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

const ONBOARDING_FLAGS: [&str; 3] = [
    "consumerOnboardingComplete",
    "enterpriseOnboardingComplete",
    "onboardingComplete",
];

/// The workspace as agy will name it (its working directory), plus the
/// symlink-free spelling when that differs.
fn workspace_spellings(workspace: &Path) -> Vec<String> {
    let mut spellings = vec![workspace.to_string_lossy().into_owned()];
    if let Ok(real) = std::fs::canonicalize(workspace) {
        let real = real.to_string_lossy().into_owned();
        if !spellings.contains(&real) {
            spellings.push(real);
        }
    }
    spellings
}

/// Mark first-run onboarding done and `workspace` trusted under `state_dir`
/// (agy's `antigravity-cli` directory). Default to immediate message delivery
/// while preserving the user's preferences. Concurrent launches serialize
/// on a lock file, so two workers spawned together both keep
/// their trust entry. Returns whether any file was rewritten.
pub fn ensure_agy_workspace_ready_in(state_dir: &Path, workspace: &Path) -> io::Result<bool> {
    use fs2::FileExt;

    std::fs::create_dir_all(state_dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join(".cas-trust.lock"))?;
    lock.lock_exclusive()?;

    let settings_path = state_dir.join("settings.json");
    let mut settings = read_object(&settings_path)?;
    let mut settings_changed = false;
    if let Some(object) = settings.as_object_mut() {
        if !object.contains_key("queuedMessages") {
            object.insert("queuedMessages".into(), json!("send-immediately"));
            settings_changed = true;
        }
        let list = object
            .entry("trustedWorkspaces")
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(list) = list.as_array_mut() else {
            return Err(invalid(
                &settings_path,
                "has a trustedWorkspaces that is not a list",
            ));
        };
        for spelling in workspace_spellings(workspace) {
            if !list
                .iter()
                .any(|entry| entry.as_str() == Some(spelling.as_str()))
            {
                list.push(Value::String(spelling));
                settings_changed = true;
            }
        }
    }
    if settings_changed {
        write_atomic(&settings_path, &settings)?;
    }

    let onboarding_path = state_dir.join("cache").join("onboarding.json");
    let mut onboarding = read_object(&onboarding_path)?;
    let mut onboarding_changed = false;
    for flag in ONBOARDING_FLAGS {
        onboarding_changed |= set_entry(&mut onboarding, None, flag, Value::Bool(true));
    }
    if onboarding_changed {
        write_atomic(&onboarding_path, &onboarding)?;
    }
    Ok(settings_changed || onboarding_changed)
}

const CONVERSATIONS: &str = "cas-conversations";

/// Record which agy conversation a Cassy factory session is running, under
/// `state_dir` (agy's `antigravity-cli` directory). agy mints its own
/// conversation id, so the Cassy session id names no transcript; the hook
/// payload carries both and this keeps the pairing. One file per Cassy session,
/// so two panes sharing a working directory never read each other's transcript.
/// Returns whether the file was written.
pub fn record_agy_conversation_in(
    state_dir: &Path,
    cas_session: &str,
    conversation: &str,
) -> io::Result<bool> {
    record_in(&state_dir.join(CONVERSATIONS), cas_session, conversation)
}

/// The conversation log of Cassy session `session` under `state_dir`:
/// `brain/<conversation>/.system_generated/logs/transcript.jsonl`. The
/// conversation is the one [`record_agy_conversation_in`] recorded for that
/// session, else the session id itself (an agy outside a factory reports its
/// own conversation id as its session). `None` unless it resolves to a regular
/// file inside `brain`, so a name or symlink cannot point a reader elsewhere.
pub fn agy_transcript_in(state_dir: &Path, session: &str) -> Option<PathBuf> {
    if !safe_name(session) {
        return None;
    }
    let recorded = recorded_in(&state_dir.join(CONVERSATIONS), session);
    let conversation = recorded.as_deref().unwrap_or(session);
    if !safe_name(conversation) {
        return None;
    }
    let brain = std::fs::canonicalize(state_dir.join("brain")).ok()?;
    let path = std::fs::canonicalize(
        brain
            .join(conversation)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
    .ok()?;
    (path.starts_with(&brain) && path.is_file()).then_some(path)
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
            pre_tool_command(PRE_TOOL_WATCHDOG_SECS)
        );
        assert_eq!(
            hooks["cas"]["PreToolUse"][0]["hooks"][0]["timeout"],
            CODEX_PRE_TOOL_TIMEOUT_SECS
        );
        assert_eq!(
            hooks["cas"]["Stop"][0]["command"],
            "CAS_HOOK_HARNESS=agy cas hook Stop"
        );
        assert_eq!(
            hooks["cas"]["PreInvocation"][0],
            json!({
                "type": "command",
                "command": "CAS_HOOK_HARNESS=agy cas hook UserPromptSubmit",
                "timeout": PRE_INVOCATION_TIMEOUT_SECS,
            })
        );
        let mcp: Value = serde_json::from_str(&std::fs::read_to_string(mcp).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["other"]["command"], "o");
        assert_eq!(mcp["mcpServers"]["cas"]["args"][0], "serve");
    }

    #[test]
    fn an_install_from_before_the_fail_closed_wrapper_is_upgraded() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        std::fs::write(
            &hooks,
            r#"{"cas":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"CAS_HOOK_HARNESS=agy cas hook PreToolUse","timeout":120}]}]}}"#,
        )
        .unwrap();
        assert!(ensure_agy_cas_config_in(dir.path()).unwrap());
        let hooks: Value = serde_json::from_str(&std::fs::read_to_string(hooks).unwrap()).unwrap();
        assert_eq!(
            hooks["cas"]["PreToolUse"][0]["hooks"][0]["command"],
            pre_tool_command(PRE_TOOL_WATCHDOG_SECS)
        );
        // The turn-start hook arrives with the same upgrade.
        assert_eq!(
            hooks["cas"]["PreInvocation"][0]["command"],
            "CAS_HOOK_HARNESS=agy cas hook UserPromptSubmit"
        );
    }

    #[test]
    fn the_wrapper_gives_up_before_agy_kills_the_hook_and_lets_the_call_run() {
        // agy's own timeout is CODEX_PRE_TOOL_TIMEOUT_SECS; the wrapper needs the
        // watchdog plus the `timeout -k` grace to finish first.
        assert!(PRE_TOOL_WATCHDOG_SECS + 2 < CODEX_PRE_TOOL_TIMEOUT_SECS);
    }

    #[test]
    fn a_file_that_is_not_json_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = dir.path().join("hooks.json");
        std::fs::write(&hooks, "{not json").unwrap();
        assert!(ensure_agy_cas_config_in(dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(hooks).unwrap(), "{not json");
    }

    #[test]
    fn a_workspace_is_trusted_and_onboarding_settled_without_touching_foreign_keys() {
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(state.path().join("cache")).unwrap();
        std::fs::write(
            state.path().join("settings.json"),
            r#"{"theme":"dark","trustedWorkspaces":["/already/trusted"]}"#,
        )
        .unwrap();
        std::fs::write(
            state.path().join("cache/onboarding.json"),
            r#"{"consumerOnboardingComplete":false,"enterpriseOnboardingComplete":false,"onboardingComplete":false}"#,
        )
        .unwrap();

        assert!(ensure_agy_workspace_ready_in(state.path(), workspace.path()).unwrap());
        assert!(!ensure_agy_workspace_ready_in(state.path(), workspace.path()).unwrap());

        let read = |file: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(state.path().join(file)).unwrap())
                .unwrap()
        };
        let mut settings = read("settings.json");
        assert_eq!(settings["queuedMessages"], "send-immediately");
        assert_eq!(settings["theme"], "dark");
        let trusted = settings["trustedWorkspaces"].as_array().unwrap();
        assert_eq!(trusted[0], "/already/trusted");
        assert!(trusted.contains(&json!(workspace.path().to_string_lossy())));
        let path = state.path().join("settings.json");
        settings.as_object_mut().unwrap().remove("queuedMessages");
        std::fs::write(&path, settings.to_string()).unwrap();
        assert!(ensure_agy_workspace_ready_in(state.path(), workspace.path()).unwrap());
        assert_eq!(read("settings.json")["queuedMessages"], "send-immediately");
        settings["queuedMessages"] = json!("queue");
        std::fs::write(&path, settings.to_string()).unwrap();
        assert!(!ensure_agy_workspace_ready_in(state.path(), workspace.path()).unwrap());
        assert_eq!(read("settings.json"), settings);
        let onboarding = read("cache/onboarding.json");
        for flag in ONBOARDING_FLAGS {
            assert_eq!(onboarding[flag], true, "{flag}");
        }
    }

    /// Run the generated PreToolUse command under `sh -c` the way agy does,
    /// with a PATH that holds only `path`, and return its stdout, exit code and
    /// wall time.
    #[cfg(unix)]
    fn run_guard(path: &Path, watchdog_secs: u64) -> (String, Option<i32>, std::time::Duration) {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let started = std::time::Instant::now();
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(pre_tool_command(watchdog_secs))
            .env_clear()
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(br#"{"toolCall":{"name":"run_command"}}"#);
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        (
            String::from_utf8(output.stdout).unwrap(),
            output.status.code(),
            started.elapsed(),
        )
    }

    /// A bin directory holding symlinks to the named host tools and, when
    /// given, a `cas` script with that body.
    #[cfg(unix)]
    fn guard_bin(tools: &[&str], cas_body: Option<&str>) -> Option<tempfile::TempDir> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let host = std::env::var_os("PATH").unwrap_or_default();
        for tool in tools {
            let found = std::env::split_paths(&host)
                .map(|entry| entry.join(tool))
                .find(|candidate| candidate.is_file())?;
            symlink(found, dir.path().join(tool)).unwrap();
        }
        if let Some(body) = cas_body {
            let cas = dir.path().join("cas");
            std::fs::write(&cas, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Some(dir)
    }

    /// Run the wrapper against a `cas` that prints exactly `reply` (any bytes).
    #[cfg(unix)]
    fn guard_replying(reply: &[u8]) -> (String, Option<i32>) {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), reply).unwrap();
        let body = format!("cat '{}'", file.path().display());
        let bin = guard_bin(&["timeout", "cat"], Some(&body)).expect("host has timeout and cat");
        let (stdout, code, _) = run_guard(bin.path(), 30);
        (stdout, code)
    }

    #[cfg(unix)]
    fn assert_refused(stdout: &str, code: Option<i32>) {
        let reply: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
            panic!("the refusal must be one JSON line, got {stdout:?}: {error}")
        });
        assert_eq!(reply["decision"], "deny", "{stdout}");
        assert!(
            reply["reason"]
                .as_str()
                .unwrap()
                .contains("Cassy guard unavailable"),
            "{stdout}"
        );
        assert_eq!(code, Some(0), "agy only honours a deny on exit 0");
    }

    #[cfg(unix)]
    #[test]
    fn the_wrapper_hands_agys_payload_to_cas_and_passes_its_answer_through() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let reply = seal_pre_tool_reply(r#"{"decision":"deny","reason":"gate says no"}"#);
        let body = format!(
            "read -r payload; printf '%s' \"$payload\" > '{}'; \
             echo \"harness=$CAS_HOOK_HARNESS seal=${PRE_TOOL_SEAL_ENV}\" >> '{}'; \
             printf '%s\\n' '{reply}'; exit 2",
            log.path().display(),
            log.path().display()
        );
        let bin = guard_bin(&["timeout"], Some(&body)).expect("host has timeout");
        let (stdout, code, _) = run_guard(bin.path(), 30);
        assert_eq!(
            serde_json::from_str::<Value>(stdout.trim()).unwrap(),
            json!({"decision": "deny", "reason": "gate says no"})
        );
        assert_eq!(code, Some(0));
        let seen = std::fs::read_to_string(log.path()).unwrap();
        assert!(
            seen.contains(r#"{"toolCall":{"name":"run_command"}}"#),
            "{seen}"
        );
        assert!(seen.contains("harness=agy seal=1"), "{seen}");
    }

    #[cfg(unix)]
    #[test]
    fn an_allow_from_cas_still_allows() {
        let allow = r#"{"decision":"allow"}"#;
        let (stdout, code) = guard_replying(seal_pre_tool_reply(allow).as_bytes());
        assert_eq!(stdout.trim(), allow);
        assert_eq!(code, Some(0));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_cas_binary_refuses_the_call() {
        let bin = guard_bin(&["timeout"], None).expect("host has timeout");
        let (stdout, code, _) = run_guard(bin.path(), 30);
        assert_refused(&stdout, code);
    }

    #[cfg(unix)]
    #[test]
    fn a_crashing_cas_refuses_the_call() {
        let bin = guard_bin(
            &["timeout"],
            Some("echo thread main panicked >&2; exit 101"),
        )
        .expect("host has timeout");
        let (stdout, code, _) = run_guard(bin.path(), 30);
        assert_refused(&stdout, code);
    }

    #[cfg(unix)]
    #[test]
    fn a_cas_reply_that_carries_no_decision_refuses_the_call() {
        let bin = guard_bin(&["timeout"], Some("echo not json at all")).expect("host has timeout");
        let (stdout, code, _) = run_guard(bin.path(), 30);
        assert_refused(&stdout, code);
    }

    /// agy lets a call run on a reply it cannot parse, and a deny cut off
    /// before its end still looks like one, so only the sealed byte count can
    /// show a reply is whole: every proper prefix of a sealed deny is refused.
    #[cfg(unix)]
    #[test]
    fn a_reply_cut_short_at_any_byte_is_refused_and_a_whole_one_passes() {
        let deny = r#"{"decision":"deny","reason":"no — café (gate says no)"}"#;
        let whole = seal_pre_tool_reply(deny);
        for reply in [whole.clone(), format!("{whole}\n")] {
            let (stdout, code) = guard_replying(reply.as_bytes());
            assert_eq!(stdout.trim(), deny);
            assert_eq!(code, Some(0));
        }
        for cut in 0..whole.len() {
            let (stdout, code) = guard_replying(&whole.as_bytes()[..cut]);
            assert_eq!(stdout.trim(), GUARD_UNAVAILABLE_DENY, "cut at {cut}");
            assert_eq!(code, Some(0));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_reply_without_its_byte_count_or_with_the_wrong_one_is_refused() {
        let deny = r#"{"decision":"deny","reason":"gate says no"}"#;
        for reply in [
            deny.to_string(), // unsealed: what a cas from before the seal prints
            format!("{deny}\n{}", deny.len() + 1),
            format!("{deny}\n{}\nextra", deny.len()),
            format!("{deny}\nabc"),
            format!("x{deny}\n{}", deny.len() + 1), // right count, not a decision
        ] {
            let (stdout, code) = guard_replying(reply.as_bytes());
            assert_eq!(stdout.trim(), GUARD_UNAVAILABLE_DENY, "{reply:?}");
            assert_eq!(code, Some(0));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_cas_is_cut_off_by_the_watchdog_and_the_call_is_refused() {
        let bin = guard_bin(&["timeout", "sleep"], Some("exec sleep 60"))
            .expect("host has timeout and sleep");
        let (stdout, code, elapsed) = run_guard(bin.path(), 1);
        assert_refused(&stdout, code);
        assert!(elapsed < std::time::Duration::from_secs(30), "{elapsed:?}");
    }

    #[cfg(unix)]
    #[test]
    fn without_timeout_the_perl_alarm_still_cuts_a_hung_cas_off() {
        let Some(bin) = guard_bin(&["perl", "sleep"], Some("exec sleep 60")) else {
            return; // no perl on this host: the next test covers the no-watchdog case
        };
        let (stdout, code, elapsed) = run_guard(bin.path(), 1);
        assert_refused(&stdout, code);
        assert!(elapsed < std::time::Duration::from_secs(30), "{elapsed:?}");
    }

    #[cfg(unix)]
    #[test]
    fn with_no_way_to_bound_cas_the_call_is_refused_rather_than_left_unguarded() {
        let bin = guard_bin(&[], Some(r#"echo '{"decision":"allow"}'"#)).unwrap();
        let (stdout, code, _) = run_guard(bin.path(), 30);
        assert_refused(&stdout, code);
    }

    fn brain_transcript(state: &Path, conversation: &str, body: &str) -> PathBuf {
        let logs = state
            .join("brain")
            .join(conversation)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");
        std::fs::write(&path, body).unwrap();
        std::fs::canonicalize(path).unwrap()
    }

    #[test]
    fn the_recorded_conversation_is_the_transcript_and_a_new_one_replaces_it() {
        let state = tempfile::tempdir().unwrap();
        let first = brain_transcript(state.path(), "conv-1", "{}\n");
        let second = brain_transcript(state.path(), "conv-2", "{}\n");

        assert!(record_agy_conversation_in(state.path(), "cas-session", "conv-1").unwrap());
        assert!(!record_agy_conversation_in(state.path(), "cas-session", "conv-1").unwrap());
        assert_eq!(agy_transcript_in(state.path(), "cas-session"), Some(first));

        assert!(record_agy_conversation_in(state.path(), "cas-session", "conv-2").unwrap());
        assert_eq!(agy_transcript_in(state.path(), "cas-session"), Some(second));
    }

    #[test]
    fn two_sessions_in_one_workspace_keep_their_own_transcripts() {
        let state = tempfile::tempdir().unwrap();
        let a = brain_transcript(state.path(), "conv-a", "a\n");
        let b = brain_transcript(state.path(), "conv-b", "b\n");
        record_agy_conversation_in(state.path(), "worker-a", "conv-a").unwrap();
        record_agy_conversation_in(state.path(), "worker-b", "conv-b").unwrap();

        assert_eq!(agy_transcript_in(state.path(), "worker-a"), Some(a));
        assert_eq!(agy_transcript_in(state.path(), "worker-b"), Some(b));
        // A session that never reported a conversation reads nobody else's.
        assert_eq!(agy_transcript_in(state.path(), "worker-c"), None);
    }

    #[test]
    fn a_native_agy_session_is_its_own_conversation() {
        let state = tempfile::tempdir().unwrap();
        let path = brain_transcript(state.path(), "native-conv", "{}\n");
        assert_eq!(agy_transcript_in(state.path(), "native-conv"), Some(path));
    }

    #[test]
    fn a_session_or_conversation_that_is_not_a_plain_name_is_refused() {
        let state = tempfile::tempdir().unwrap();
        brain_transcript(state.path(), "conv", "{}\n");
        for bad in ["", ".", "..", "../brain", "a/b", ".hidden", "a b"] {
            assert_eq!(agy_transcript_in(state.path(), bad), None, "{bad:?}");
            assert!(record_agy_conversation_in(state.path(), bad, "conv").is_err());
            assert!(record_agy_conversation_in(state.path(), "session", bad).is_err());
        }
        // A link file naming a path is not followed either.
        let links = state.path().join("cas-conversations");
        std::fs::create_dir_all(&links).unwrap();
        std::fs::write(links.join("session"), "../conv").unwrap();
        assert_eq!(agy_transcript_in(state.path(), "session"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_transcript_symlinked_out_of_the_brain_is_refused() {
        let state = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.jsonl");
        std::fs::write(&secret, "secret\n").unwrap();
        let logs = state
            .path()
            .join("brain")
            .join("conv")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::os::unix::fs::symlink(&secret, logs.join("transcript.jsonl")).unwrap();
        assert_eq!(agy_transcript_in(state.path(), "conv"), None);
    }
}
