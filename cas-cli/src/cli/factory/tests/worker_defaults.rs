use super::*;

/// cas-2567 (AC1): a project that defaults its workers to Codex still
/// launches Claude workers when the operator asks for Claude explicitly.
#[test]
fn cas_2567_explicit_claude_overrides_a_codex_project_default() {
    let stock_model = cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude);
    let stock_effort = cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude);
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    std::fs::write(&config, "[factory.defaults]\ncli = \"codex\"\n").unwrap();
    let sources = |explicit| ConfigSources {
        cli_flag: worker_cli_cascade_flag(cas_mux::SupervisorCli::Claude, explicit),
        user_config: Some(project.path().join("absent-user-config.toml")),
        project_config: Some(config.clone()),
        ..Default::default()
    };
    let explicit = resolve_initial_worker_specs(2, &sources(true), &Default::default()).unwrap();
    assert!(
        explicit
            .iter()
            .all(|spec| spec.cli == cas_mux::SupervisorCli::Claude
                && spec.model.as_deref() == Some(stock_model)
                && spec.effort == Some(stock_effort)),
        "{explicit:?}"
    );
    let implicit = resolve_specs(2, sources(false)).unwrap();
    assert!(
        implicit
            .iter()
            .all(|spec| spec.cli == cas_mux::SupervisorCli::Codex),
        "without the flag the project default still decides: {implicit:?}"
    );

    std::fs::write(
        &config,
        "[[factory.workers]]\nmodel = 'claude-sonnet-5-6'\neffort = 'low'\n\
         [[factory.workers]]\ncli = 'codex'\nmodel = 'gpt-6.2-sol'\neffort = 'high'\n",
    )
    .unwrap();
    let llm = toml::from_str("harness = 'claude'").unwrap();
    let mixed = resolve_initial_worker_specs(3, &sources(false), &llm).unwrap();
    assert_eq!(mixed[0].model.as_deref(), Some("claude-sonnet-5-6"));
    assert_eq!(mixed[0].effort, Some(cas_mux::Effort::Low));
    assert_eq!(mixed[1].model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(mixed[1].effort, Some(cas_mux::Effort::High));
    assert_eq!(mixed[2].model.as_deref(), Some(stock_model));
    assert_eq!(mixed[2].effort, Some(stock_effort));
}

#[test]
fn cli_and_commander_initial_workers_use_the_stock_model_under_every_supervisor() {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};

    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    for cli in [Codex, Claude, Grok, Agy, OpenCode] {
        let stock = default_spec_for_harness(cli, true).unwrap();
        let name = cli.backend().name();
        let direct = parse_factory_flags(&["--supervisor-cli", name]);
        let (effective, _, explicit) = apply_config_cli_defaults(&direct, Some(&root));
        assert!(!explicit);
        assert_eq!(effective.worker_cli_or_default(), "claude");

        let args = crate::hub::server::factory_daemon_args(project.path(), "demo", 2, cli);
        let flags: Vec<_> = args[1..].iter().map(|arg| arg.to_str().unwrap()).collect();
        let Some(FactoryCommands::Daemon { supervisor_cli, worker_cli, .. }) =
            parse_factory_flags(&flags).command else { panic!("expected daemon") };
        assert_eq!(supervisor_cli.as_deref(), Some(name));
        assert_eq!(worker_cli, None);
        let mut sources = ConfigSources {
            project_config: Some(root.join("config.toml")),
            cli_flag: Some(cli),
            ..Default::default()
        };
        let mut supervisor = resolve_supervisor_spec(sources.clone()).unwrap();
        normalize_supervisor_spec(&mut supervisor, &sources).unwrap();
        assert_eq!(supervisor.cli, cli);
        assert_eq!((supervisor.model, supervisor.effort), (stock.model, stock.effort));

        sources.cli_flag = worker_cli.as_deref().map(parse_supervisor_cli).transpose().unwrap();
        let workers = resolve_initial_worker_specs(2, &sources, &Default::default()).unwrap();
        for spec in workers {
            assert_eq!(spec.cli, Claude, "{name}");
            assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(Claude)));
            assert_eq!(spec.effort, Some(cas_factory::default_worker_effort_for_cli(Claude)));
        }
    }
}

/// One settings edit makes a model Cassy has never heard of the next default,
/// on every launch path, and an explicit pin still wins.
#[test]
fn an_unknown_model_in_settings_is_the_next_default_everywhere_cas_010f0() {
    use crate::mcp::tools::service::factory_ops::build_spawn_spec_json_with_project_config as mcp_spec;
    use cas_mux::Effort;
    use cas_mux::SupervisorCli::{Agy, Claude, Codex};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let host = env.home().join(".cas");
    std::fs::create_dir_all(&host).unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");

    // Each pass rewrites the settings under the same running process.
    for (cli, model) in [
        (Claude, "claude-nova-7"),
        (Claude, "claude-opus-9-9-preview"),
        (Codex, "gpt-9-nova"),
        (Agy, "gemini-9-nova"),
    ] {
        std::fs::write(
            host.join("config.toml"),
            format!("[llm.worker]\nmodel = \"{model}\"\n[llm.supervisor]\nmodel = \"{model}\"\nreasoning_effort = \"low\"\n"),
        )
        .unwrap();
        let effort = Some(cas_factory::default_worker_effort_for_cli(cli));
        let sources = ConfigSources { project_config: Some(config.clone()), ..Default::default() };
        let llm = Config::load(&root).unwrap().llm();
        let direct = resolve_initial_worker_specs(1, &sources, &llm).unwrap().remove(0);
        let mcp: cas_mux::WorkerSpec =
            serde_json::from_str(&mcp_spec(None, None, None, Some(config.clone())).unwrap()).unwrap();
        for spec in [direct, mcp] {
            assert_eq!((spec.cli, spec.model.as_deref(), spec.effort), (cli, Some(model), effort));
        }

        // Commander preselects this harness and passes it as --supervisor-cli.
        let commander = llm.harness_for_role("supervisor").parse().unwrap();
        for cli_flag in [None, Some(commander)] {
            let sources = ConfigSources { cli_flag, ..sources.clone() };
            let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
            normalize_supervisor_spec(&mut spec, &sources).unwrap();
            assert_eq!((spec.cli, spec.model.as_deref(), spec.effort), (cli, Some(model), Some(Effort::Low)));
        }

        let pin: cas_mux::WorkerSpec =
            serde_json::from_str(&mcp_spec(None, Some("claude-opus-5"), None, Some(config.clone())).unwrap()).unwrap();
        assert_eq!((pin.cli, pin.model.as_deref()), (Claude, Some("claude-opus-5")));
    }
}

#[test]
fn claude_supervisor_repairs_inherited_codex_recipe() {
    let sources = ConfigSources {
        user_config: Some(std::path::PathBuf::from(
            "/nonexistent/user/.cas/config.toml",
        )),
        project_config: Some(std::path::PathBuf::from(
            "/nonexistent/project/.cas/config.toml",
        )),
        cli_flag: Some(cas_mux::SupervisorCli::Claude),
        model_flag: Some("gpt-5.6-luna".to_string()),
        effort_flag: Some(cas_mux::Effort::XHigh),
        ..ConfigSources::default()
    };
    let mut spec = resolve_supervisor_spec(sources.clone()).unwrap();
    normalize_supervisor_spec(&mut spec, &sources).unwrap();

    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model, default_spec_for_harness(cas_mux::SupervisorCli::Claude, true).unwrap().model);
    assert_eq!(spec.effort, Some(cas_mux::Effort::XHigh));
}
