use super::*;

#[test]
fn cas_569f_claude_role_options_and_cas_only_scope() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--name,--remote-control,--fallback-model,--autocompact,--mcp-config,--strict-mcp-config");
    env.set("CAS_FACTORY_NICE_WORKER", "0");
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory.claude]\nremote_control = true\nfallback_model = 'sonnet'\n").unwrap();
    let source = project.path().join(".mcp.json");
    let original = serde_json::json!({"mcpServers": {
        "cas": {"command": "fixture-cas", "env": {"KEEP": "yes"}},
        "external": {"command": "must-not-discover"}
    }}).to_string();
    std::fs::write(&source, &original).unwrap();
    let configs = Mux::factory_pane_configs(&MuxConfig {
        cwd: project.path().into(), cas_root: Some(root.clone()),
        workers: 1, worker_cli: SupervisorCli::Claude,
        supervisor_cli: SupervisorCli::Claude, include_director: false,
        ..Default::default()
    });
    for (name, pane) in &configs {
        assert!(env_value(pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_none());
        let value = |flag| pane.args.windows(2).find(|pair| pair[0] == flag).map(|pair| pair[1].as_str());
        assert_eq!(value("--name"), Some(name.as_str()));
        assert_eq!(value("--fallback-model"), Some("sonnet"));
        assert_eq!(value("--autocompact"), Some("400000"), "a release cannot move the size Cassy's limits derive from");
        if env_value(pane, "CAS_AGENT_ROLE") == Some("worker") {
            assert!(!pane.args.iter().any(|arg| arg == "--remote-control"));
            assert!(pane.args.iter().any(|arg| arg == "--strict-mcp-config"));
            let path = value("--mcp-config").unwrap();
            let document: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let servers = document["mcpServers"].as_object().unwrap();
            assert_eq!(servers.keys().collect::<Vec<_>>(), vec!["cas"]);
            assert_eq!(servers["cas"]["command"], "fixture-cas");
            assert_eq!(servers["cas"]["env"]["KEEP"], "yes");
            #[cfg(unix)] {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
            }
        } else {
            assert_eq!(value("--remote-control"), Some(name.as_str()));
            assert!(!pane.args.iter().any(|arg| arg == "--strict-mcp-config"));
            assert!(env_value(pane, "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC").is_none());
        }
    }
    assert_eq!(std::fs::read_to_string(source).unwrap(), original);
}

#[test]
fn cas_569f_claude_unsupported_and_denied_launches_refuse_before_spawn() {
    let mut env = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    for (flags, options, worker_error, supervisor_error) in [
        ("", "", true, false),
        ("--mcp-config", "", true, false),
        ("--strict-mcp-config", "", true, false),
        ("--mcp-config,--strict-mcp-config", "[factory.claude]\nremote_control=true", false, true),
        ("--mcp-config,--strict-mcp-config", "[factory.claude]\nfallback_model='sonnet'", true, true),
        ("--mcp-config,--strict-mcp-config", "[factory]\nsupervisor_only_mcp=['cas']", true, false),
        ("--mcp-config,--strict-mcp-config", "[factory.claude]\nremote_control='invalid'", true, true),
    ] {
        env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", flags);
        std::fs::write(root.join("config.toml"), options).unwrap();
        let configs = Mux::factory_pane_configs(&MuxConfig {
            cwd: project.path().into(), cas_root: Some(root.clone()), workers: 1,
            worker_cli: SupervisorCli::Claude, supervisor_cli: SupervisorCli::Claude,
            include_director: false, ..Default::default()
        });
        for (_, pane) in configs {
            let is_worker = env_value(&pane, "CAS_AGENT_ROLE") == Some("worker");
            let should_refuse = if is_worker {worker_error} else {supervisor_error};
            assert_eq!(env_value(&pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_some(), should_refuse,
                "flags={flags}, options={options}, worker={is_worker}");
            if should_refuse {
                assert!(crate::pty::Pty::spawn("refused-before-discovery", pane).is_err());
            }
        }
    }
}

#[test]
fn cas_569f_defaults_and_native_cas_preserve_environment_denials() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--mcp-config,--strict-mcp-config");
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nsupervisor_only_env=['CAS_ROOT']").unwrap();
    let configs = Mux::factory_pane_configs(&MuxConfig {
        cwd: project.path().into(), cas_root: Some(root.clone()), workers: 1,
        worker_cli: SupervisorCli::Claude, supervisor_cli: SupervisorCli::Claude,
        include_director: false, ..Default::default()
    });
    for (_, pane) in configs {
        assert!(env_value(&pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_none());
        for absent in ["--name", "--remote-control", "--fallback-model", "--autocompact"] {
            assert!(!pane.args.contains(&absent.to_string()));
        }
        if env_value(&pane, "CAS_AGENT_ROLE") == Some("worker") {
            let document: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("worker-mcp/worker-1.json")).unwrap()).unwrap();
            let server = &document["mcpServers"]["cas"];
            assert_eq!(server["command"], "cas");
            assert_eq!(server["args"], serde_json::json!(["serve"]));
            assert!(server["env"].get("CAS_ROOT").is_none());
            assert!(pane.env_remove.contains(&"CAS_ROOT".into()));
            assert_eq!(env_value(&pane, "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"), Some("1"));
        }
    }
}

#[test]
fn cas_569f_dynamic_claude_launch_keeps_account_team_and_factory_identity() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--name,--fallback-model,--mcp-config,--strict-mcp-config");
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory.claude]\nfallback_model='haiku'\n").unwrap();
    let account = env.home().join("selected-account");
    std::fs::create_dir_all(&account).unwrap();
    let teams = crate::pty::TeamsSpawnConfig {
        team_name: "fixture-team".into(), agent_id: "dynamic@fixture-team".into(),
        agent_name: "dynamic".into(), agent_color: "blue".into(),
        agent_type: "general-purpose".into(), parent_session_id: Some("lead-session".into()),
        lead_session_id: None, settings_path: Some("fixture-settings.json".into()),
    };
    let config = MuxConfig { factory_session: Some("factory-569f".into()), ..Default::default() };
    let mux = Mux::factory_state_for_test(&config);
    let spec = WorkerSpec { config_dir: Some(account.display().to_string()), ..WorkerSpec::builtin_default() };
    let pane = mux.build_add_worker_config("dynamic", project.path().into(), Some(&root), "supervisor", Some(&teams), Some(spec));
    assert!(env_value(&pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_none());
    for (flag, value) in [("--name", "dynamic"), ("--fallback-model", "haiku"),
        ("--team-name", "fixture-team"), ("--settings", "fixture-settings.json"),
        ("--disallowedTools", "AskUserQuestion,Workflow,ScheduleWakeup,ReportFindings,ListAgents"),
        ("--permission-mode", "bypassPermissions")] {
        assert!(pane.args.windows(2).any(|pair| pair == [flag, value]), "missing {flag} {value}");
    }
    assert!(pane.args.contains(&"--strict-mcp-config".into()));
    assert_eq!(env_value(&pane, "CLAUDE_CONFIG_DIR"), account.to_str());
    assert_eq!(env_value(&pane, "CAS_FACTORY_SESSION"), Some("factory-569f"));
    assert_eq!(env_value(&pane, "CAS_SUPERVISOR_NAME"), Some("supervisor"));
}

#[test]
fn cas_940c_worker_mcp_modes_preserve_supervisor_and_codex_launches() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--mcp-config,--strict-mcp-config");
    for mode in [None, Some("cas_only"), Some("inherit")] {
        for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
            let project = tempfile::tempdir().unwrap();
            let root = project.path().join(".cas");
            std::fs::create_dir_all(&root).unwrap();
            if let Some(mode) = mode {
                std::fs::write(root.join("config.toml"), format!("[factory.claude]\nworker_mcp='{mode}'\n")).unwrap();
            }
            let original = serde_json::json!({"mcpServers": {
                "cas": {"command": "cas-fixture"},
                "additional": {"command": "additional-fixture"}
            }}).to_string();
            std::fs::write(project.path().join(".mcp.json"), &original).unwrap();
            let configs = Mux::factory_pane_configs(&MuxConfig {
                cwd: project.path().into(), cas_root: Some(root.clone()), workers: 1,
                worker_cli: cli, supervisor_cli: SupervisorCli::Claude,
                include_director: false, ..Default::default()
            });
            for (_, pane) in configs {
                assert!(env_value(&pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_none(), "{mode:?} {cli:?}");
                let strict = cli == SupervisorCli::Claude && mode != Some("inherit") && env_value(&pane, "CAS_AGENT_ROLE") == Some("worker");
                for flag in ["--strict-mcp-config", "--mcp-config"] {
                    assert_eq!(pane.args.contains(&flag.to_string()), strict, "mode={mode:?} cli={cli:?} flag={flag}");
                }
                if env_value(&pane, "CAS_AGENT_ROLE") == Some("worker") {
                    let path = root.join("worker-mcp/worker-1.json");
                    assert_eq!(path.exists(), strict, "mode={mode:?} cli={cli:?}");
                    if strict {
                        let document: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                        assert_eq!(document["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["cas"]);
                    }
                }
            }
            assert_eq!(std::fs::read_to_string(project.path().join(".mcp.json")).unwrap(), original);
        }
    }
}

/// Claude's `--mcp-config` is variadic: a bare prompt after it is read as a
/// config path and the worker exits at launch. Only the terminator ends it.
#[test]
fn startup_prompt_follows_the_option_terminator_on_a_real_worker_tail() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--mcp-config,--strict-mcp-config");
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(project.path().join(".mcp.json"), r#"{"mcpServers":{"cas":{"command":"cas-fixture"}}}"#).unwrap();
    let assignment = "Assigned task cas-abcd";
    let mut mux = Mux::new(24, 80);
    mux.set_worker_startup_prompt("worker", Some(assignment.into()));
    for cli in [SupervisorCli::Claude, SupervisorCli::Grok] {
        let spec = WorkerSpec { cli, ..WorkerSpec::builtin_default() };
        let config = mux.build_add_worker_config("worker", project.path().into(), Some(&root), "supervisor", None, Some(spec));
        assert!(env_value(&config, "CAS_FACTORY_WORKER_LAUNCH_ERROR").is_none());
        assert_eq!(config.args[config.args.len() - 2], "--", "{cli:?}: {:?}", config.args);
        assert_eq!(env_value(&config, "CAS_INTERNAL_WORKER_STARTUP_BRIEF"), Some(assignment));
        assert_eq!(config.args.contains(&"--mcp-config".to_string()), cli == SupervisorCli::Claude);
    }
}

#[test]
fn cas_940c_inherit_refuses_denials_and_needs_no_strict_capability() {
    let mut env = TestEnvGuard::temp_home();
    // Inherit must also work on a CLI without strict/config options.
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "");
    for (policy, refused) in [
        ("", false),
        ("worker_credential_env=['CAS_940C_ALLOWED']", false),
        ("supervisor_only_mcp=['external']", true),
        ("supervisor_only_env=['PRIVATE_FIXTURE']", true),
    ] {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), format!("[factory]\n{policy}\n[factory.claude]\nworker_mcp='inherit'\n")).unwrap();
        let mut pane = Mux::new(24, 80).build_add_worker_config("worker", project.path().into(), Some(&root), "supervisor", None, None);
        let error = env_value(&pane, "CAS_FACTORY_WORKER_LAUNCH_ERROR");
        assert_eq!(error.is_some(), refused, "policy={policy}: {error:?}");
        assert!(!root.join("worker-mcp/worker.json").exists());
        assert!(!pane.args.contains(&"--strict-mcp-config".into()));
        if refused {
            let message = error.unwrap();

            pane.command = "/bin/sh".into();
            pane.args = vec!["-c".into(), "exit 0".into()];
            assert!(crate::pty::Pty::spawn("inherit-refused-before-discovery", pane).is_err());
        }
    }
}

/// cas-1163: each worker is launched with its own port range; a recycle of the
/// same worker gets the same range back.
#[test]
fn workers_launch_with_disjoint_port_ranges_cas_1163() {
    let _env = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let mux = Mux::new(24, 80);
    let range = |name: &str| {
        let pane = mux.build_add_worker_config(name, project.path().into(), Some(&root), "supervisor", None, None);
        let base: u16 = env_value(&pane, crate::port_slots::BASE_ENV).unwrap().parse().unwrap();
        let count: u16 = env_value(&pane, crate::port_slots::COUNT_ENV).unwrap().parse().unwrap();
        base..base + count
    };
    let (first, second) = (range("worker-a"), range("worker-b"));
    assert!(first.end <= second.start || second.end <= first.start, "{first:?} overlaps {second:?}");
    assert_eq!(range("worker-a"), first);
}
