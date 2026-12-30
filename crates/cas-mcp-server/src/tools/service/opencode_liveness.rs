//! OpenCode liveness and session attribution for factory surfaces.
//!
//! OpenCode does not expose a Claude-shaped JSONL transcript. The plugin's
//! CAS-side projection is therefore the only durable session signal here;
//! when its signal expires, the process table is an intentionally weaker
//! fallback. In particular, this module never consults OpenCode's shared
//! SQLite/WAL mtimes and never synthesizes a Claude transcript path.

use cas_mux::{OpenCodeLiveness, OpenCodeLivenessVerdict};
use serde_json::Value;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

pub use cas_observe::opencode_liveness::*;

const MAX_EXPORT_BYTES: usize = 64 * 1024;
/// One long message or tool result must not push the rest out of the tail.
const MAX_ENTRY_BYTES: usize = 4 * 1024;
const EXPORT_DEADLINE: Duration = Duration::from_secs(2);

/// Session identity used for blame/export attribution. `None` means the
/// plugin has not delivered its root-session mapping yet.
pub fn mapped_session_id(observation: &OpenCodeObservation) -> Option<&str> {
    observation.state.opencode_session_id.as_deref()
}

pub(crate) fn has_active_work(observation: &OpenCodeObservation) -> bool {
    active_tool(observation)
        || matches!(
            observation.verdict,
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Busy)
                | OpenCodeLivenessVerdict::ProcessAliveFallback
        )
}

/// Last activity is derived from plugin event timestamps, never state-file
/// mtime. The phase is intentionally harness-neutral for shared worker views.
pub(crate) fn last_activity_secs(
    observation: &OpenCodeObservation,
    now_ms: u64,
) -> Option<(i64, &'static str)> {
    observation.state.last_activity_at.map(|at| {
        (
            now_ms.saturating_sub(at).saturating_div(1_000) as i64,
            if active_tool(observation) {
                "OpenCode tool activity"
            } else {
                "OpenCode session signal"
            },
        )
    })
}

pub fn verdict_label(verdict: OpenCodeLivenessVerdict) -> &'static str {
    match verdict {
        OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Unknown) => "signal: unknown",
        OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Busy) => "signal: busy",
        OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle) => "signal: idle",
        OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Error) => "signal: error",
        OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Deleted) => "signal: deleted",
        OpenCodeLivenessVerdict::ProcessAliveFallback => "process-alive fallback",
        OpenCodeLivenessVerdict::NotObserved => "not observed",
    }
}

/// `not_loaded` says why a worker has no observation.
pub(crate) fn render_status(
    observation: Option<&OpenCodeObservation>,
    not_loaded: impl FnOnce() -> String,
) -> String {
    let Some(observation) = observation else {
        return format!("\n    {}", not_loaded());
    };
    let session = mapped_session_id(observation).unwrap_or("<pending ses_* mapping>");
    format!(
        "\n    OpenCode session: {session}\n    OpenCode liveness: {}",
        verdict_label(observation.verdict)
    )
}

/// Export the mapped OpenCode session with a bounded read-only subprocess.
/// This is the debug/attribution equivalent of a transcript tail and is never
/// used as a fallback to a Claude path.
pub fn export_session(
    observation: &OpenCodeObservation,
    account_dir: Option<&str>,
) -> Result<String, String> {
    export_session_with(Path::new("opencode"), observation, account_dir)
}

fn export_session_with(
    executable: &Path,
    observation: &OpenCodeObservation,
    account_dir: Option<&str>,
) -> Result<String, String> {
    export_session_with_deadline(executable, observation, account_dir, EXPORT_DEADLINE)
}

fn export_session_with_deadline(
    executable: &Path,
    observation: &OpenCodeObservation,
    account_dir: Option<&str>,
    deadline: Duration,
) -> Result<String, String> {
    let session_id = mapped_session_id(observation)
        .ok_or_else(|| "OpenCode session mapping is unavailable/delayed".to_string())?;
    let directory = PathBuf::from(&observation.state.directory);
    if observation.state.directory.trim().is_empty() || !directory.is_dir() {
        return Err(format!(
            "mapped OpenCode directory is unavailable: {}",
            directory.display()
        ));
    }

    let mut command = Command::new(executable);
    // A private server, never the shared one, and without an OpenCode caller's
    // own launch config, whose plugin would act on that caller's session.
    command
        .args(["session", "export", session_id, "--standalone"])
        .current_dir(&directory)
        .env_remove("OPENCODE_CONFIG_CONTENT");
    if let Some(database) = &observation.state.database {
        // Without its folder OpenCode says only that its server did not start.
        if !Path::new(database).is_file() {
            return Err("its database was removed when the worker was retired".to_string());
        }
        command.env("OPENCODE_DB", database);
    }
    if let Some(account_dir) = account_dir {
        let env = cas_pty::opencode::account_root_env(account_dir, None, None)
            .map_err(|error| format!("OpenCode account root rejected: {error}"))?;
        for (key, value) in env {
            command.env(key, value);
        }
    }
    let output = crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(deadline),
        deadline,
    )
    .map_err(|error| format!("bounded OpenCode export failed: {error:?}"))?;
    if !output.status.success() {
        return Err(format!(
            "opencode session export exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let export = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("opencode session export is not JSON: {error}"))?;
    let rendered = render_transcript(&export)
        .ok_or_else(|| "opencode session export has no messages list".to_string())?;
    if rendered.len() <= MAX_EXPORT_BYTES {
        return Ok(rendered);
    }
    let start = rendered.ceil_char_boundary(rendered.len() - MAX_EXPORT_BYTES);
    Ok(format!("[older OpenCode messages omitted]\n{}", &rendered[start..]))
}

/// The conversation in an OpenCode 2.x export, oldest first. Message kinds
/// without text or content (model and agent switches) carry nothing to show.
fn render_transcript(export: &Value) -> Option<String> {
    let clip = |text: &str| match text.len() {
        0..=MAX_ENTRY_BYTES => text.to_string(),
        _ => cas_runtime::tool_preview::head_tail(text, MAX_ENTRY_BYTES, "\n[…]\n"),
    };
    let mut out = String::new();
    for message in export["messages"].as_array()? {
        let role = message["type"].as_str().unwrap_or("unknown");
        if let Some(text) = message["text"].as_str() {
            out.push_str(&format!("[{role}] {}\n", clip(text)));
        }
        for part in message["content"].as_array().into_iter().flatten() {
            if let Some(text) = part["text"].as_str() {
                out.push_str(&format!("[{role}] {}\n", clip(text)));
            } else if part["type"] == "tool" {
                let state = &part["state"];
                out.push_str(&format!(
                    "[tool {}: {}] {}\n",
                    part["name"].as_str().unwrap_or("unknown"),
                    state["status"].as_str().unwrap_or("unknown"),
                    clip(&state["input"].to_string()),
                ));
                let output = state["content"].as_array().into_iter().flatten();
                for text in output
                    .filter_map(|item| item["text"].as_str())
                    .chain(state["error"]["message"].as_str())
                {
                    out.push_str(&format!("  {}\n", clip(text)));
                }
            }
        }
        if let Some(error) = message["error"]["message"].as_str() {
            out.push_str(&format!("[{role} error] {}\n", clip(error)));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_mux::{
        OpenCodeSessionState, OpenCodeToolAttribution, opencode_session_state_path, persist_opencode_session_state,
    };
    use tempfile::TempDir;

    fn state(root: &TempDir, cas_id: &str, directory: &Path) -> OpenCodeSessionState {
        let mut state = OpenCodeSessionState::new(cas_id, directory.display().to_string());
        state.opencode_session_id = Some("ses_test-root".to_string());
        state.liveness = OpenCodeLiveness::Idle;
        state.last_event_at = 1_000;
        let path = opencode_session_state_path(root.path(), cas_id);
        persist_opencode_session_state(&path, &state).unwrap();
        state
    }

    #[test]
    fn busy_idle_cancel_and_crash_use_reduced_signals() {
        let root = TempDir::new().unwrap();
        let directory = TempDir::new().unwrap();
        let cas_id = "opencode-worker";
        let mut snapshot = state(&root, cas_id, directory.path());
        snapshot.last_event_at = 4_000;
        snapshot.last_tool = Some(OpenCodeToolAttribution {
            name: "shell".to_string(),
            call_id: Some("call-1".to_string()),
            started_at: 2_000,
            completed_at: Some(3_000),
            success: Some(false),
        });
        persist_opencode_session_state(
            &opencode_session_state_path(root.path(), cas_id),
            &snapshot,
        )
        .unwrap();
        let idle = observe(root.path(), cas_id, 4_100, true).unwrap();
        assert_eq!(
            idle.verdict,
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle)
        );
        assert!(!has_active_work(&idle));
        assert_eq!(
            idle.state.last_tool.as_ref().and_then(|tool| tool.success),
            Some(false)
        );

        snapshot.last_event_at = 5_000;
        snapshot.liveness = OpenCodeLiveness::Error;
        persist_opencode_session_state(
            &opencode_session_state_path(root.path(), cas_id),
            &snapshot,
        )
        .unwrap();
        let crashed = observe(root.path(), cas_id, 5_100, false).unwrap();
        assert_eq!(
            crashed.verdict,
            OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Error)
        );
    }

    #[test]
    fn missing_or_delayed_mapping_never_becomes_transcript_evidence() {
        let root = TempDir::new().unwrap();
        assert!(observe(root.path(), "opencode-missing", 1_000, true).is_none());
        let directory = TempDir::new().unwrap();
        let cas_id = "opencode-delayed";
        let delayed = OpenCodeSessionState::new(cas_id, directory.path().display().to_string());
        persist_opencode_session_state(&opencode_session_state_path(root.path(), cas_id), &delayed)
            .unwrap();
        let observation = observe(root.path(), cas_id, 1_000, true).unwrap();
        assert_eq!(
            observation.verdict,
            OpenCodeLivenessVerdict::ProcessAliveFallback
        );
        assert!(mapped_session_id(&observation).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn export_uses_mapped_directory_and_account_root() {
        let root = TempDir::new().unwrap();
        let directory = TempDir::new().unwrap();
        let account = TempDir::new().unwrap();
        let cas_id = "opencode-isolated";
        let mut state = state(&root, cas_id, directory.path());
        let database = root.path().join("worker.db").display().to_string();
        state.database = Some(database.clone());
        let script = root.path().join("fake-opencode");
        crate::test_paths::warm_stub(
            &script,
            "#!/bin/sh\nprintf '{\"messages\":[{\"type\":\"user\",\"text\":\"%s|%s|%s|%s\"}]}' \"$PWD\" \"$CAS_OPENCODE_ACCOUNT_DIR\" \"$OPENCODE_DB\" \"$*\"\n",
        );

        let observation = OpenCodeObservation {
            state,
            verdict: OpenCodeLivenessVerdict::Signal(OpenCodeLiveness::Idle),
        };
        let export = || {
            export_session_with_deadline(
                &script,
                &observation,
                Some(account.path().to_str().unwrap()),
                Duration::from_secs(30),
            )
        };
        assert!(export().is_err(), "OpenCode never runs on a retired worker's missing database");
        std::fs::write(&database, "").unwrap();
        let rendered = export().unwrap();
        assert_eq!(rendered, format!(
            "[user] {}|{}|{database}|session export ses_test-root --standalone\n",
            directory.path().canonicalize().unwrap().display(),
            account.path().display()
        ));
    }

    /// The fixture is OpenCode 2.6.7's own `session export` of a probe session,
    /// cut to one completed and one refused tool call.
    #[test]
    fn a_real_2x_export_renders_as_the_conversation() {
        let export: Value =
            serde_json::from_str(include_str!("testdata/opencode-2.6.7-export.json")).unwrap();
        let rendered = render_transcript(&export).unwrap();
        // Every field the renderer reads, in conversation order. A pointer that
        // is not in the real export fails here instead of rendering nothing.
        let mut rest = rendered.as_str();
        for field in [
            "/messages/0/type",
            "/messages/0/text",
            "/messages/1/content/0/name",
            "/messages/1/content/0/state/status",
            "/messages/1/content/0/state/input/command",
            "/messages/1/content/0/state/content/0/text",
            "/messages/2/type",
            "/messages/2/content/0/text",
            "/messages/4/text",
            "/messages/5/content/0/name",
            "/messages/5/content/0/state/status",
            "/messages/5/content/0/state/error/message",
        ] {
            let value = export.pointer(field).and_then(Value::as_str).unwrap_or_else(|| panic!("{field}"));
            let at = rest.find(value).unwrap_or_else(|| panic!("{field} missing from {rendered}"));
            rest = &rest[at + value.len()..];
        }
    }
}
