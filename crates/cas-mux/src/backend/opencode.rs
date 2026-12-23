use super::{
    Backend, SupervisorLaunchConfig, WorkerLaunchConfig, finish_supervisor_config,
    finish_worker_config,
};
use crate::Effort;
use crate::harness::{CapabilityState, HarnessCapabilities};
use crate::opencode::{
    OpenCodeProjectionSpec, OpenCodeRole, merge_opencode_projection, opencode_plugin_path,
    persist_opencode_plugin,
};
use crate::pty::PtyConfig;

pub(crate) static OPENCODE: OpenCode = OpenCode;

pub(crate) struct OpenCode;

impl Backend for OpenCode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            // OpenCode 2.6.7 loaded the plugin and recorded the session,
            // busy, tool and idle signals live (cas-d849e785).
            supports_hooks: CapabilityState::Supported,
            // Keep subagents disabled: the gated matrix did not request or
            // attribute a child OpenCode agent.
            supports_subagents: CapabilityState::Unknown,
            // Cancelling is a key sequence, so wait for the screen to settle
            // before the follow-up.
            supports_textbox_submit: false,
            // 2.6.7 took a 33-line prompt exactly, written raw in one go.
            requires_bracketed_paste_injection: false,
            tool_prefix: "cas_",
        }
    }

    fn effort_arg(&self, effort: Effort) -> &'static str {
        // Preserve the caller's requested spelling. Model-aware validation is
        // owned by the spawn/policy layer; this adapter must not silently map
        // one effort to another.
        effort.as_str()
    }

    fn build_worker_config(&self, launch: WorkerLaunchConfig<'_>) -> PtyConfig {
        let projection = projection_inputs(
            launch.name,
            OpenCodeRole::Worker,
            &launch.cwd,
            launch.cas_root,
            launch.model,
            launch.effort,
        );
        let mut config = PtyConfig::opencode(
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
        apply_live_projection(&mut config, projection);
        finish_worker_config(
            &mut config,
            launch.supervisor_cli,
            launch.active_workers,
            None,
            launch.cas_root,
        );
        config
    }

    fn build_supervisor_config(&self, launch: SupervisorLaunchConfig<'_>) -> PtyConfig {
        let projection = projection_inputs(
            launch.name,
            OpenCodeRole::Supervisor,
            &launch.cwd,
            launch.cas_root,
            launch.model,
            launch.effort,
        );
        let mut config = PtyConfig::opencode(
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
        apply_live_projection(&mut config, projection);
        finish_supervisor_config(&mut config, self.name(), launch.worker_names);
        config
    }

    fn settle_launch(&self, config: &mut PtyConfig) -> crate::error::Result<()> {
        cas_pty::settle_opencode_launch(config)
            .map_err(|reason| crate::error::Error::pty(format!("refusing to launch opencode: {reason}")))
    }

    /// 2.x cancels on a second Esc; Ctrl+C now quits it. With an empty composer
    /// a cancel also puts the old prompt back there some time later, on top of
    /// whatever was typed next, so a character stands in it meanwhile. The arm
    /// that a first Esc sets can expire under the second (its timer runs from
    /// an earlier cancel), hence the third. Live on 2.6.7: 28 of 28 cancels.
    fn turn_cancel_bytes(&self) -> &'static [u8] {
        b"\x1b"
    }

    fn turn_cancel_follow_up(&self) -> &'static [&'static [u8]] {
        &[b".\x1b", b"\x1b", b"\x7f"]
    }

    /// Select to the start (Shift+Home), then Backspace: an operator's own Esc
    /// Esc leaves the cancelled prompt in the composer.
    fn composer_clear_bytes(&self) -> &'static [u8] {
        b"\x1b[1;2H\x7f"
    }

    /// The footer names the agent only once the configured agents have loaded.
    /// A prompt sent earlier runs as OpenCode's own `build` agent.
    fn ready_marker(&self, kind: &crate::PaneKind) -> Option<&'static str> {
        match kind {
            crate::PaneKind::Worker => Some("Cassy-Worker"),
            crate::PaneKind::Supervisor => Some("Cassy-Supervisor"),
            _ => None,
        }
    }
}

fn projection_inputs(
    name: &str,
    role: OpenCodeRole,
    cwd: &std::path::Path,
    cas_root: Option<&std::path::PathBuf>,
    model: Option<&str>,
    effort: Option<&str>,
) -> (OpenCodeProjectionSpec, std::path::PathBuf) {
    let cas_root = cas_root.cloned().unwrap_or_else(|| cwd.join(".cas"));
    let plugin_path = opencode_plugin_path(&cas_root);
    let mut spec = OpenCodeProjectionSpec::new(
        role,
        name,
        "pending-pty-session-id",
        &cas_root,
        cwd,
        &plugin_path,
    );
    if let Some(model) = model {
        spec = spec.with_model(model);
    }
    if let Some(effort) = effort {
        spec = spec.with_variant(effort);
    }
    (spec, plugin_path)
}

fn apply_live_projection(
    config: &mut PtyConfig,
    (mut spec, plugin_path): (OpenCodeProjectionSpec, std::path::PathBuf),
) {
    spec.cas_session_id = config
        .env
        .iter()
        .find_map(|(key, value)| (key == "CAS_SESSION_ID").then(|| value.clone()))
        .expect("OpenCode PTY config must carry CAS_SESSION_ID");
    persist_opencode_plugin(&plugin_path).unwrap_or_else(|error| {
        panic!(
            "OpenCode launch could not persist lifecycle plugin at {}: {error}",
            plugin_path.display()
        )
    });
    let inline = config
        .env
        .iter_mut()
        .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        .expect("OpenCode PTY config must carry OPENCODE_CONFIG_CONTENT");
    inline.1 = merge_opencode_projection(&inline.1, &spec)
        .expect("OpenCode PTY and lifecycle projections must be valid JSON");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_launch_persists_plugin_and_merges_hosted_provider_projection() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let temp = std::env::temp_dir().join(format!(
            "cas-mux-opencode-launch-{}-{nonce}",
            std::process::id()
        ));
        let cwd = temp.join("repo");
        let cas_root = cwd.join(".cas");
        std::fs::create_dir_all(&cwd).expect("temporary repository");

        let config = OpenCode.build_worker_config(WorkerLaunchConfig {
            name: "opencode-test",
            cwd: cwd.clone(),
            cas_root: Some(&cas_root),
            supervisor_name: "supervisor",
            supervisor_cli: crate::harness::SupervisorCli::Codex,
            model: Some("qwencloud/qwen3.8-max"),
            effort: Some("xhigh"),
            config_dir: None,
            config_dir_source: None,
            secure_storage_dir: None,
            teams: None,
            active_workers: None,
        });

        let inline = config
            .env
            .iter()
            .find_map(|(key, value)| (key == "OPENCODE_CONFIG_CONTENT").then_some(value))
            .expect("inline OpenCode config");
        let inline: serde_json::Value = serde_json::from_str(inline).expect("valid config JSON");
        assert_eq!(
            inline["providers"]["qwencloud"]["settings"]["baseURL"],
            "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(inline["agent"]["cassy-worker"]["variant"], "xhigh");
        assert!(inline["agent"]["cassy-supervisor"].is_object());

        let plugin_path = opencode_plugin_path(&cas_root);
        assert!(plugin_path.join("index.mjs").is_file(), "installed lifecycle plugin");
        assert_eq!(inline["plugins"][0], plugin_path.to_string_lossy().as_ref());

        std::fs::remove_dir_all(&temp).expect("remove temporary OpenCode launch root");
    }
}
