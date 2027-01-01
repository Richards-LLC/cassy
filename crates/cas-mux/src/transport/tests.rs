use super::*;
use crate::test_env_guard::TestEnvGuard;
use crate::{Pane, TeamsSpawnConfig};
use std::path::PathBuf;

fn worker(cli: SupervisorCli, root: &PathBuf, model: &str) -> PtyConfig {
    let none: Option<&TeamsSpawnConfig> = None;
    Pane::build_worker_config("acp-worker", root.parent().unwrap().into(), Some(root), "boss", SupervisorCli::Claude, cli,
        Some(model), None, None, None, None, none, None)
}

/// A terminal launch becomes the pane host in front of the harness's own ACP
/// server, and everything that asks which harness runs still gets its name.
#[test]
fn supported_harnesses_launch_their_acp_servers_by_default() {
    let env = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    for cli in [SupervisorCli::Agy, SupervisorCli::OpenCode, SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Grok] {
        let expected = if adapter(cli).is_some() { TransportKind::Acp } else { TransportKind::Pty };
        for location in [None, Some(root.as_path())] {
            assert_eq!(configured(location, cli).unwrap().kind(), expected, "{cli:?}");
        }
    }
    std::fs::write(root.join("config.toml"), "[factory]\n").unwrap();

    let agy = configured(Some(&root), SupervisorCli::Agy).unwrap();
    // The user's own Antigravity settings are neither read nor written.
    let hooks = env.home().join(".gemini/config/hooks.json");
    std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    std::fs::write(&hooks, "not json").unwrap();
    assert!(PtyTransport.prepare_workdir(SupervisorCli::Agy, project.path(), None).is_err());
    agy.prepare_workdir(SupervisorCli::Agy, project.path(), None).unwrap();
    let mut config = worker(SupervisorCli::Agy, &root, "gemini-4-neon-high");
    config.set_worker_startup_prompt("agy", "the brief");
    let brief = config.args.last().unwrap().clone();
    agy.prepare(SupervisorCli::Agy, &mut config).unwrap();
    let dir = root.join("agy/agents/acp-worker");
    let line = [vec![config.command.clone()], config.args.clone()].concat().join(" ");
    let expected = format!(
        "cas factory acp-host --harness agy --model gemini-4-neon-high --prompt {brief} -- agy acp --gemini-dir {0} --disable-telemetry --log-file {0}/acp.log",
        dir.display()
    );
    assert!(line.ends_with(&expected), "{line}");
    assert_eq!(config.effective_command(), "agy");
    assert_eq!(std::fs::read_to_string(&hooks).unwrap(), "not json");
    assert!(!env.home().join(".gemini/config/mcp_config.json").exists());
    let read = |path: &str| serde_json::from_slice::<serde_json::Value>(&std::fs::read(dir.join(path)).unwrap()).unwrap();
    assert!(read("config/hooks.json")["cas"]["PreToolUse"].is_array());
    assert_eq!(read("config/mcp_config.json")["mcpServers"].as_object().unwrap().len(), 1);
    assert_eq!(read("antigravity-cli/settings.json")["permissions"]["ask"][0], "write_file(*)");
    assert_eq!(dir.join("antigravity-cli/brain").canonicalize().unwrap(),
        env.home().join(".gemini/antigravity-cli/brain").canonicalize().unwrap(), "transcripts stay where readers look");

    let mut config = Pane::build_supervisor_config("boss", project.path().into(), Some(&root), SupervisorCli::Agy,
        SupervisorCli::Agy, &[], Some("default"), Some("low"), None);
    agy.prepare(SupervisorCli::Agy, &mut config).unwrap();
    assert!(config.args.windows(3).any(|args| args == ["--effort", "low", "--"]), "{:?}", config.args);
    let private = root.join("agy/agents/boss/config/hooks.json");
    std::fs::write(&private, "broken").unwrap();
    let mut mux = crate::Mux::new(24, 80);
    mux.set_supervisor_launch(crate::SupervisorLaunch {
        name: "boss".into(), cwd: project.path().into(), cas_root: Some(root.clone()),
        cli: SupervisorCli::Agy, worker_cli: SupervisorCli::Agy, model: None, effort: Some("low".into()), teams: None,
        gateway_routed: false,
    });
    let error = mux.preflight_supervisor_restart(&[]).unwrap_err().to_string();
    assert!(error.contains("hooks.json"), "{error}");
    assert_eq!(std::fs::read_to_string(private).unwrap(), "broken");

    let opencode = configured(Some(&root), SupervisorCli::OpenCode).unwrap();
    let mut config = worker(SupervisorCli::OpenCode, &root, "deepseek/deepseek-flash");
    opencode.prepare(SupervisorCli::OpenCode, &mut config).unwrap();
    assert!(config.args.ends_with(&["--".into(), "opencode".into(), "acp".into()]), "{:?}", config.args);
    assert_eq!(config.effective_command(), "opencode");
    let inline: serde_json::Value = serde_json::from_str(super::env(&config, "OPENCODE_CONFIG_CONTENT").unwrap()).unwrap();
    assert_eq!(inline["agent"]["cassy-worker"]["permission"]["edit"], "ask");

    std::fs::write(root.join("config.toml"), r#"
[harness.antigravity]
transport = "pty"
[harness.opencode]
transport = "pty"
[harness.claude]
transport = "acp"
"#).unwrap();
    for cli in [SupervisorCli::Agy, SupervisorCli::OpenCode] {
        assert_eq!(configured(Some(&root), cli).unwrap().kind(), TransportKind::Pty);
    }
    let refused = configured(Some(&root), SupervisorCli::Claude).err().unwrap().to_string();
    assert!(refused.contains("harness.claude.transport"), "{refused}");
    assert_eq!(configured(Some(&root), SupervisorCli::Codex).unwrap().kind(), TransportKind::Pty);
}
