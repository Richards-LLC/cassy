use std::path::Path;

use super::{
    Backend, SupervisorLaunchConfig, WorkerLaunchConfig, finish_supervisor_config,
    finish_worker_config,
};
use crate::error::Error;
use crate::harness::{CapabilityState, HarnessCapabilities};
use crate::pty::PtyConfig;
use crate::{Effort, Result};

pub(crate) static AGY: Agy = Agy;

/// Google Antigravity CLI (EPIC cas-1314). MCP tools are `mcp_<server>_<tool>`.
pub(crate) struct Agy;

impl Backend for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            // The `cas` group in `~/.gemini/config/hooks.json` runs for every
            // tool call. Upstream user hooks fail open on a crash or timeout;
            // only an exit-0 `{"decision":"deny"}` blocks.
            supports_hooks: CapabilityState::Supported,
            supports_subagents: CapabilityState::Unknown,
            supports_textbox_submit: true,
            // Bubble Tea v2 enables bracketed paste; an unframed multi-line
            // injection would submit once per line.
            requires_bracketed_paste_injection: true,
            tool_prefix: "mcp_cas_",
        }
    }

    fn effort_arg(&self, effort: Effort) -> &'static str {
        // agy accepts low|medium|high|xhigh|max.
        match effort {
            Effort::Minimal | Effort::Low => "low",
            other => other.as_str(),
        }
    }

    fn build_worker_config(&self, launch: WorkerLaunchConfig<'_>) -> PtyConfig {
        let mut config = PtyConfig::agy(
            launch.name,
            "worker",
            launch.cwd,
            launch.cas_root,
            Some(launch.supervisor_name),
            None,
            launch.model,
            launch.effort,
            launch.teams,
        );
        finish_worker_config(
            &mut config,
            launch.supervisor_cli,
            launch.active_workers,
            None,
            launch.cas_root,
        );
        crate::gateway::apply(&mut config, launch.cas_root, launch.name);
        config
    }

    fn build_supervisor_config(&self, launch: SupervisorLaunchConfig<'_>) -> PtyConfig {
        let mut config = PtyConfig::agy(
            launch.name,
            "supervisor",
            launch.cwd,
            launch.cas_root,
            None,
            Some(launch.worker_cli.backend().name()),
            launch.model,
            launch.effort,
            launch.teams,
        );
        finish_supervisor_config(&mut config, self.name(), launch.worker_names);
        crate::gateway::vet(&mut config, launch.cas_root);
        config
    }

    fn prepare_workdir(&self, cwd: &Path, _config_dir: Option<&str>) -> Result<()> {
        // Guards are Cassy's fail-closed boundary; an agy worker with no hook
        // group installed runs ungoverned, so a failed install refuses launch.
        let dir = cas_pty::agy_config_dir()
            .ok_or_else(|| Error::pty("refusing to launch agy: HOME is not set"))?;
        cas_pty::ensure_agy_cas_config_in(&dir)
            .map_err(|error| Error::pty(format!("refusing to launch agy: {error}")))?;
        // A pane with no human parks on agy's onboarding and workspace-trust
        // prompts, so both are settled before launch.
        let state = cas_pty::agy_state_dir()
            .ok_or_else(|| Error::pty("refusing to launch agy: HOME is not set"))?;
        cas_pty::ensure_agy_workspace_ready_in(&state, cwd)
            .map_err(|error| Error::pty(format!("refusing to launch agy: {error}")))?;
        Ok(())
    }

    fn turn_cancel_bytes(&self) -> &'static [u8] {
        // Esc stops the stream. A second Ctrl+C exits agy, so Ctrl+C is unsafe
        // if a cancel is ever sent twice.
        &[0x1b]
    }
}
