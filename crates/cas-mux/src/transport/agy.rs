//! Antigravity: `agy acp`, measured on 1.6.7.
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{AcpAdapter, AcpLaunch, env};
use crate::harness::SupervisorCli;
use crate::pty::PtyConfig;

pub(super) struct AgyAcp;

/// Folders a private `--gemini-dir` shares with `~/.gemini`. Every reader of
/// agy's transcripts looks for them under the home directory.
const SHARED: [&str; 5] = [
    "antigravity-cli/brain",
    "antigravity-cli/conversations",
    "config/skills",
    "config/AGENTS.md",
    "GEMINI.md",
];

/// Only Cassy's hooks and MCP server, so an unrelated server in the user's own
/// settings cannot hold up the start. The sign-in does not live here.
fn private_gemini_dir(dir: &Path, home: &Path, cwd: &Path) -> std::io::Result<()> {
    for folder in ["config", "antigravity-cli"] {
        std::fs::create_dir_all(dir.join(folder))?;
    }
    for folder in ["brain", "conversations"] {
        std::fs::create_dir_all(home.join("antigravity-cli").join(folder))?;
    }
    for shared in SHARED {
        let (target, link) = (home.join(shared), dir.join(shared));
        if target.exists() && link.symlink_metadata().is_err() {
            std::os::unix::fs::symlink(&target, &link)?;
        }
    }
    cas_pty::ensure_agy_cas_config_in(&dir.join("config"))?;
    let state = dir.join("antigravity-cli");
    cas_pty::ensure_agy_workspace_ready_in(&state, cwd)?;
    // Without these agy writes anywhere unasked; with them each call reaches
    // the client, which asks the same guard as the hook.
    let path = state.join("settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    settings["permissions"] = json!({"ask": ["write_file(*)", "edit_file(*)", "run_command(*)"]});
    std::fs::write(&path, serde_json::to_vec_pretty(&settings)?)
}

impl AcpAdapter for AgyAcp {
    fn cli(&self) -> SupervisorCli {
        SupervisorCli::Agy
    }

    fn launch(&self, config: &mut PtyConfig, arguments: Vec<String>) -> Result<AcpLaunch, String> {
        let value = |flag: &str| arguments.windows(2).find(|pair| pair[0] == flag).map(|pair| pair[1].clone());
        let root = env(config, "CAS_ROOT").ok_or("the launch has no Cassy folder")?;
        let name = env(config, "CAS_AGENT_NAME").ok_or("the launch has no agent name")?;
        let cwd = config.cwd.as_deref().ok_or("the launch has no working directory")?;
        let home = cas_pty::agy_state_dir().and_then(|state| state.parent().map(Path::to_path_buf)).ok_or("HOME is not set")?;
        let dir: PathBuf = Path::new(root).join(cas_pty::AGY_AGENTS_DIRECTORY).join(name);
        private_gemini_dir(&dir, &home, cwd).map_err(|error| format!("could not prepare {}: {error}", dir.display()))?;
        let path = |path: PathBuf| path.to_string_lossy().into_owned();
        let model = value("--model");
        let effort = value("--effort");
        Ok(AcpLaunch {
            server_args: vec!["acp".into(), "--gemini-dir".into(), path(dir.clone()), "--disable-telemetry".into(), "--log-file".into(), path(dir.join("acp.log"))],
            // An effort agy's model names do not carry stays a separate flag on the terminal; ACP lists whole names only.
            effort: effort.clone().filter(|_| model.is_none()),
            model: model.map(|model| match effort {
                Some(effort) => format!("{model}-{effort}"),
                None => model,
            }),
            prompt: value("-i"),
        })
    }

    fn startup_commands(&self) -> &'static [&'static str] {
        &["compact", "goal", "schedule", "browser", "plan", "usage"]
    }

    fn default_model_with_effort(&self, opened: &Value, effort: &str) -> Result<String, String> {
        let current = opened["models"]["currentModelId"].as_str()
            .ok_or_else(|| format!("Antigravity named no default model for effort {effort}"))?;
        Ok(format!("{}-{effort}", crate::gateway::agy_base_model(current)))
    }

    fn prompts_during_turn(&self) -> bool {
        true
    }

    fn guard_input(&self, session: &str, cwd: &Path, call: &Value) -> Value {
        let transcript = cas_pty::agy_state_dir()
            .map(|state| state.join("brain").join(session).join(".system_generated/logs/transcript.jsonl"));
        json!({
            "hookEventName": "PreToolUse", "conversationId": session, "cwd": cwd, "transcriptPath": transcript,
            "toolCall": {"id": call["toolCallId"], "name": call["name"], "args": call["rawInput"]},
        })
    }

    fn guard_refusal(&self, answer: &Value) -> Result<Option<String>, String> {
        match answer["decision"].as_str() {
            Some("allow") => Ok(None),
            Some("deny") => Ok(Some(answer["reason"].as_str().unwrap_or("Refused by Cassy's guard.").to_string())),
            Some("ask") => Ok(Some("This call needs a person to approve it, and no one is here to ask.".into())),
            _ => Err("gave an unreadable answer".into()),
        }
    }

    fn composer(&self, _supervisor: bool, draft: &str, busy: bool, width: usize) -> Vec<String> {
        vec![
            "─".repeat(width),
            format!("> {draft}").trim_end().to_string(),
            "─".repeat(width),
            if busy { "esc to cancel" } else { "Antigravity over ACP" }.to_string(),
        ]
    }
}
