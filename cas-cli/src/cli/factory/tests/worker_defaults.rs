use super::*;

/// cas-2567 (AC1): a project that defaults its workers to Codex still
/// launches Claude workers when the operator asks for Claude explicitly.
#[test]
fn cas_2567_explicit_claude_overrides_a_codex_project_default() {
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
                && spec.model.as_deref() == Some("claude-opus-5-6")
                && spec.effort == Some(cas_mux::Effort::Medium)),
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
    assert_eq!(mixed[2].model.as_deref(), Some("claude-opus-5-6"));
    assert_eq!(mixed[2].effort, Some(cas_mux::Effort::Medium));
}

#[test]
fn cli_and_commander_initial_workers_use_opus_under_every_supervisor() {
    use cas_mux::Effort::{High, Medium, XHigh};
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};

    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    for (cli, model, effort) in [
        (Codex, "gpt-6.3-astra", High),
        (Claude, "claude-opus-5-6", XHigh),
        (Grok, "grok-4.5", High),
        (Agy, "gemini-4-neon-xhigh", XHigh),
        (OpenCode, "qwencloud/qwen3.8-max", Medium),
    ] {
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
        assert_eq!(supervisor.model.as_deref(), Some(model));
        assert_eq!(supervisor.effort, Some(effort));

        sources.cli_flag = worker_cli.as_deref().map(parse_supervisor_cli).transpose().unwrap();
        let workers = resolve_initial_worker_specs(2, &sources, &Default::default()).unwrap();
        for spec in workers {
            assert_eq!(spec.cli, Claude, "{name}");
            assert_eq!(spec.model.as_deref(), Some("claude-opus-5-6"));
            assert_eq!(spec.effort, Some(Medium));
        }
    }
}
