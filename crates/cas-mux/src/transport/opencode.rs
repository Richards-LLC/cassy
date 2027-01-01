//! OpenCode: `opencode acp`, measured on 2.7.0.
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{AcpAdapter, AcpLaunch};
use crate::harness::SupervisorCli;
use crate::pty::PtyConfig;

pub(super) struct OpenCodeAcp;

/// The host runs with the agent's own environment.
fn own_session() -> std::io::Result<(PathBuf, String)> {
    let variable = |name| std::env::var(name).map_err(|_| std::io::Error::other(format!("{name} is not set")));
    Ok((PathBuf::from(variable("CAS_ROOT")?), variable("CAS_SESSION_ID")?))
}

impl AcpAdapter for OpenCodeAcp {
    fn cli(&self) -> SupervisorCli {
        SupervisorCli::OpenCode
    }

    /// The model, effort, agent and MCP server are all in the inline configuration.
    fn launch(&self, config: &mut PtyConfig, _arguments: Vec<String>) -> Result<AcpLaunch, String> {
        let (_, inline) = config.env.iter_mut().rev().find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
            .ok_or("the launch has no OpenCode configuration")?;
        let mut settings: Value = serde_json::from_str(inline).map_err(|error| error.to_string())?;
        for agent in ["cassy-worker", "cassy-supervisor"] {
            let Some(agent) = settings["agent"].get_mut(agent) else { continue };
            for tool in ["edit", "bash"] {
                if agent["permission"][tool] != "deny" {
                    agent["permission"][tool] = "ask".into();
                }
            }
        }
        *inline = settings.to_string();
        config.env.push(("CAS_OPENCODE_TRANSPORT".into(), "acp".into()));
        Ok(AcpLaunch { server_args: vec!["acp".into()], model: None, effort: None, prompt: None })
    }

    fn startup_commands(&self) -> &'static [&'static str] {
        &["compact", "goal", "init", "review", "automation", "opencode", "report"]
    }

    fn prompts_during_turn(&self) -> bool {
        false
    }

    fn guard_input(&self, _session: &str, cwd: &Path, call: &Value) -> Value {
        json!({
            "session_id": std::env::var("CAS_SESSION_ID").unwrap_or_default(), "cwd": cwd,
            "hook_event_name": "PreToolUse", "tool_name": call["name"], "tool_input": call["rawInput"],
        })
    }

    fn guard_refusal(&self, answer: &Value) -> Result<Option<String>, String> {
        let verdict = &answer["hookSpecificOutput"];
        Ok((verdict["permissionDecision"] == "deny")
            .then(|| verdict["permissionDecisionReason"].as_str().unwrap_or("Refused by Cassy's guard.").to_string()))
    }

    /// Cassy's plugin follows one session. Over ACP the server names it, so
    /// the plugin reads the name from this file.
    fn session_opened(&self, session: &str) -> std::io::Result<()> {
        let (root, own) = own_session()?;
        let path = crate::opencode::opencode_acp_session_path(&root, &own);
        std::fs::create_dir_all(path.parent().expect("a file in the state folder"))?;
        std::fs::write(path, session)
    }

    /// The row Cassy's plugin writes for a `!` line typed on OpenCode's own screen.
    fn shell_finished(&self, at: &str, command: &str, output: &str) -> std::io::Result<()> {
        let (root, own) = own_session()?;
        let row = json!({"timestamp": at, "type": "shell", "command": command, "output": output});
        writeln!(std::fs::OpenOptions::new().append(true).create(true).open(crate::opencode_session_transcript_path(&root, &own))?, "{row}")
    }

    fn composer(&self, supervisor: bool, draft: &str, busy: bool, width: usize) -> Vec<String> {
        let agent = if supervisor { "Cassy-Supervisor" } else { "Cassy-Worker" };
        vec![
            format!("┃ {draft}").trim_end().to_string(),
            "┃".to_string(),
            format!("┃ {agent} · OpenCode over ACP"),
            format!("╹{}", "▀".repeat(width.saturating_sub(1))),
            if busy { "esc interrupt" } else { "" }.to_string(),
        ]
    }
}
