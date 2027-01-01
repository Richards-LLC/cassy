use super::*;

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
    let explicit = resolve_initial_worker_specs(2, &sources(true)).unwrap();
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
        "[llm.worker]\nharness = 'claude'\n[[factory.workers]]\nmodel = 'claude-sonnet-5-6'\neffort = 'low'\n\
         [[factory.workers]]\ncli = 'codex'\nmodel = 'gpt-6.2-sol'\neffort = 'high'\n",
    )
    .unwrap();
    let mixed = resolve_initial_worker_specs(3, &sources(false)).unwrap();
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
        let name = cli.backend().name();
        let direct = parse_factory_flags(&["--supervisor-cli", name]);
        let (effective, _, explicit) = apply_config_cli_defaults(&direct, Some(&root)).unwrap();
        assert!(!explicit);
        assert_eq!(effective.worker_cli_or_default(), "claude");

        let args = crate::hub::server::factory_daemon_args(project.path(), "demo", 2, cli.into());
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
        let supervisor = resolve_supervisor_launch(&sources).unwrap();
        assert_eq!(supervisor.cli, cli);
        // OpenCode's stock model is hosted, so a supervisor never takes it.
        let stock = (cli != OpenCode).then(|| default_spec_for_harness(cli, true).unwrap());
        assert_eq!((supervisor.model, supervisor.effort), stock.map_or((None, None), |stock| (stock.model, stock.effort)));

        sources.cli_flag = worker_cli.as_deref().map(parse_supervisor_cli).transpose().unwrap();
        let workers = resolve_initial_worker_specs(2, &sources).unwrap();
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
        let direct = resolve_initial_worker_specs(1, &sources).unwrap().remove(0);
        let mcp: cas_mux::WorkerSpec =
            serde_json::from_str(&mcp_spec(None, None, None, Some(config.clone())).unwrap()).unwrap();
        for spec in [direct, mcp] {
            assert_eq!((spec.cli, spec.model.as_deref(), spec.effort), (cli, Some(model), effort));
        }

        // Commander preselects this harness and passes it as --supervisor-cli.
        let commander = resolve_supervisor_spec(ConfigSources {
            user_config: Some(host.join("config.toml")),
            ..Default::default()
        })
        .unwrap()
        .cli;
        for cli_flag in [None, Some(commander)] {
            let sources = ConfigSources { cli_flag, ..sources.clone() };
            let spec = resolve_supervisor_launch(&sources).unwrap();
            assert_eq!((spec.cli, spec.model.as_deref(), spec.effort), (cli, Some(model), Some(Effort::Low)));
        }

        let pin: cas_mux::WorkerSpec =
            serde_json::from_str(&mcp_spec(None, Some("claude-opus-5"), None, Some(config.clone())).unwrap()).unwrap();
        assert_eq!((pin.cli, pin.model.as_deref()), (Claude, Some("claude-opus-5")));
    }

    // A malformed default is refused by the setting it came from.
    std::fs::write(
        host.join("config.toml"),
        "[llm.worker]\nmodel = \"claude-nova\"\n[factory.supervisor]\nmodel = \"claude-nova\"\n",
    )
    .unwrap();
    let sources = ConfigSources { project_config: Some(config.clone()), ..Default::default() };
    let direct = resolve_initial_worker_specs(1, &sources).unwrap_err().to_string();
    let mcp = mcp_spec(None, None, None, Some(config)).unwrap_err();
    for refused in [direct, mcp] {
        assert!(refused.contains("llm.worker.model"), "{refused}");
    }
    let refused = resolve_supervisor_launch(&sources).unwrap_err().to_string();
    assert!(refused.contains("llm.supervisor.model"), "{refused}");
}

#[test]
fn claude_supervisor_repairs_inherited_codex_recipe() {
    let project = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(project.path(), "[llm.supervisor]\nharness = \"codex\"\nmodel = \"gpt-5.6-luna\"\n").unwrap();
    let sources = ConfigSources {
        user_config: Some(std::path::PathBuf::from(
            "/nonexistent/user/.cas/config.toml",
        )),
        project_config: Some(project.path().to_path_buf()),
        cli_flag: Some(cas_mux::SupervisorCli::Claude),
        ..ConfigSources::default()
    };
    let spec = resolve_supervisor_launch(&sources).unwrap();

    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model, default_spec_for_harness(cas_mux::SupervisorCli::Claude, true).unwrap().model);
    assert_eq!(spec.effort, Some(cas_mux::Effort::XHigh));
}

#[test]
fn explicit_supervisor_cli_claude_is_distinguishable_from_omission_cas_ef1d() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let host_cas = env.home().join(".cas");
    std::fs::create_dir_all(&host_cas).unwrap();
    std::fs::write(
        host_cas.join("config.toml"),
        "[llm.supervisor]\nharness = \"codex\"\nmodel = \"gpt-6.3-astra\"\n",
    )
    .unwrap();
    let project = tempfile::tempdir().unwrap();
    let project_cas = project.path().join(".cas");
    std::fs::create_dir_all(&project_cas).unwrap();

    let omitted = parse_factory_flags(&[]);
    assert_eq!(omitted.supervisor_cli, None);
    assert!(!omitted.supervisor_cli_is_explicit());
    assert_eq!(omitted.supervisor_cli_or_default(), "claude");
    let (effective_omitted, from_cli_omitted, _) =
        apply_config_cli_defaults(&omitted, Some(&project_cas)).unwrap();
    assert!(!from_cli_omitted);
    assert_eq!(effective_omitted.supervisor_cli.as_deref(), Some("codex"));

    let explicit = parse_factory_flags(&["--supervisor-cli", "claude"]);
    assert_eq!(explicit.supervisor_cli.as_deref(), Some("claude"));
    assert!(explicit.supervisor_cli_is_explicit());
    let (effective_explicit, from_cli_explicit, _) =
        apply_config_cli_defaults(&explicit, Some(&project_cas)).unwrap();
    assert!(from_cli_explicit);
    assert_eq!(effective_explicit.supervisor_cli.as_deref(), Some("claude"));

    let config = project_cas.join("config.toml");
    std::fs::write(&config, r#"
[llm]
local_only = true
[llm.local]
harnesses = ["opencode"]
models = ["local/build"]
[llm.supervisor]
harness = "opencode"
model = "local/build"
"#).unwrap();
    let error = apply_config_cli_defaults(&explicit, Some(&project_cas)).unwrap_err();
    assert!(error.to_string().contains("llm.supervisor.harness=\"claude\""), "{error}");
    let (local, _, _) = apply_config_cli_defaults(&omitted, Some(&project_cas)).unwrap();
    assert_eq!(local.supervisor_cli.as_deref(), Some("opencode"));

    // A spec override or factory harness beats the harness a lower model implies.
    for (settings, spec) in [
        ("[llm.supervisor]\nmodel = \"grok-4.5\"\n", Some(r#"{"cli":"claude","model":"claude-opus-5"}"#)),
        ("[llm.supervisor]\nmodel = \"grok-4.5\"\n[factory.supervisor]\ncli = \"claude\"\n", None),
    ] {
        std::fs::write(&config, settings).unwrap();
        let args = FactoryArgs { supervisor_spec: spec.map(String::from), ..FactoryArgs::default() };
        let (effective, _, _) = apply_config_cli_defaults(&args, Some(&project_cas)).unwrap();
        assert_eq!(effective.supervisor_cli.as_deref(), Some("claude"), "{settings}");
    }
    std::fs::remove_file(&config).unwrap();

    let sources = ConfigSources {
        cli_flag: from_cli_explicit.then_some(cas_mux::SupervisorCli::Claude),
        user_config: Some(host_cas.join("config.toml")),
        project_config: Some(project_cas.join("config.toml")),
        ..ConfigSources::default()
    };
    let spec = resolve_supervisor_launch(&sources).unwrap();
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model, default_spec_for_harness(cas_mux::SupervisorCli::Claude, true).unwrap().model);
    assert_eq!(spec.effort, Some(cas_mux::Effort::XHigh));
}

#[test]
fn every_reader_follows_one_model_precedence_cas_73f74() {
    use crate::mcp::tools::service::factory_ops::build_spawn_spec_json_with_project_config as mcp_spec;

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let host = env.home().join(".cas");
    std::fs::create_dir_all(&host).unwrap();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    let stock = |role| match role {
        "supervisor" => default_spec_for_harness(cas_mux::SupervisorCli::Claude, true).unwrap().model.unwrap(),
        "reviewer" => String::new(),
        _ => cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude).to_string(),
    };
    let (low, high, gpt) = ("claude-opus-5", "claude-opus-5-5", "gpt-6.3-astra");
    let model = |section: &str, model: &str| format!("[{section}]\nmodel = \"{model}\"\n");
    // ROLE is the reader's own section; the reviewer reads no other one.
    for (user, project, expected, reviewer) in [
        (model("llm", low), String::new(), Some(low), false),
        (model("llm", low) + &model("llm.ROLE", high), String::new(), Some(high), true),
        (model("llm.ROLE", low) + &model("factory.defaults", high), String::new(), Some(high), false),
        (model("llm.ROLE", low), model("llm", high), Some(high), false),
        (model("llm.ROLE", low), model("llm.ROLE", high), Some(high), true),
        (model("factory.defaults", low), model("llm", high), Some(high), false),
        (model("factory.defaults", low), model("llm.ROLE", high), Some(high), false),
        // The model comes from the harness's file or a higher one: refused.
        (String::new(), "[llm.ROLE]\nharness = \"claude\"\n".to_string() + &format!("model = \"{gpt}\"\n"), None, true),
        (String::new(), model("llm", gpt) + "[llm.ROLE]\nharness = \"claude\"\n", None, false),
        ("[llm.ROLE]\nharness = \"claude\"\n".into(), model("llm.ROLE", gpt), None, true),
        // The harness's file does not inherit a lower file's model.
        (model("llm.ROLE", gpt), "[llm.ROLE]\nharness = \"claude\"\n".into(), Some("stock"), true),
    ] {
        for role in ["worker", "supervisor", "reviewer"] {
            if role == "reviewer" && !reviewer {
                continue;
            }
            std::fs::write(host.join("config.toml"), user.replace("ROLE", role)).unwrap();
            std::fs::write(&config, project.replace("ROLE", role)).unwrap();
            let sources = ConfigSources { project_config: Some(config.clone()), ..Default::default() };
            let results = match role {
                "worker" => vec![
                    resolve_initial_worker_specs(1, &sources)
                        .map(|mut specs| specs.remove(0).model.unwrap())
                        .map_err(|error| error.to_string()),
                    mcp_spec(None, None, None, Some(config.clone())).map(|json| {
                        serde_json::from_str::<cas_mux::WorkerSpec>(&json).unwrap().model.unwrap()
                    }),
                ],
                "supervisor" => vec![
                    resolve_supervisor_launch(&sources)
                        .map(|spec| spec.model.unwrap())
                        .map_err(|error| error.to_string()),
                ],
                _ => vec![
                    cas_factory::configured_reviewer(&sources)
                        .map(|(_, model, _)| model.unwrap_or_default())
                        .map_err(|error| error.to_string()),
                ],
            };
            for result in results {
                let row = format!("{role}\nuser:\n{user}project:\n{project}");
                match expected {
                    Some("stock") => assert_eq!(result.unwrap(), stock(role), "{row}"),
                    Some(expected) => assert_eq!(result.unwrap(), expected, "{row}"),
                    None => {
                        let refused = result.expect_err(&row);
                        assert!(refused.contains(".model") && refused.contains(".harness"), "{row}{refused}");
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_refused_replacement_keeps_the_running_session_cas_73f74() {
    use crate::ui::factory::{SessionManager, create_metadata};
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("project");
    let root = crate::store::init_cas_dir(&project).unwrap();
    let mut daemon = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let metadata = create_metadata(
        "running-session", daemon.id(), "supervisor", &[], None, Some(&project.to_string_lossy()), None,
    );
    SessionManager::new().save_metadata(&metadata).unwrap();
    let preflight = FactoryPreflight {
        cas_root: root.clone(),
        supervisor_cli: cas_mux::SupervisorCli::Claude,
        worker_cli: cas_mux::SupervisorCli::Claude,
        lane_capability: Default::default(),
        enable_worktrees: false,
        notices: Vec::new(),
    };
    let args = FactoryArgs { workers: 1, ..Default::default() };
    let launch = || plan_then_replace(
        &args, &project, Some(&root), &preflight, None, false, false, Some("running-session"),
    );

    std::fs::write(root.join("config.toml"), "[llm.worker]\nharness = \"claude\"\nmodel = \"gpt-6.3-astra\"\n").unwrap();
    assert!(launch().is_err());
    assert!(daemon.try_wait().unwrap().is_none(), "the refused launch ended the session");

    std::fs::write(root.join("config.toml"), "[llm.worker]\nmodel = \"claude-opus-5\"\n").unwrap();
    let reaper = std::thread::spawn(move || daemon.wait().unwrap());
    let plan = launch().unwrap();
    assert_eq!(plan.resolved_worker_specs[0].model.as_deref(), Some("claude-opus-5"));
    assert!(!reaper.join().unwrap().success());
}

/// Bare `cas opencode` ran the hosted DeepSeek default on a machine whose
/// OpenCode is set to a local model.
#[cfg(unix)]
#[test]
fn an_opencode_supervisor_runs_the_model_opencode_is_set_to_cas_11b61be9() {
    use clap::Parser;
    use std::os::unix::fs::PermissionsExt;

    let _home = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = tempfile::tempdir().unwrap();
    let opencode = bin.path().join("opencode");
    // Nothing listens on port 1: a cold server does not change the choice.
    std::fs::write(&opencode, r#"#!/bin/sh
echo '[{"info":{"model":"lab/one","providers":{"lab":{"settings":{"baseURL":"http://127.0.0.1:1/v1"},"models":{"one":{},"two":{}}}}}}]'
"#).unwrap();
    std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
    let project = tempfile::tempdir().unwrap();
    let at = cas_mux::OpenCodeAt {
        folder: project.path().to_path_buf(),
        path: Some(format!("{}:/usr/bin:/bin", bin.path().display())),
        profile: None,
    };
    let config = project.path().join("config.toml");

    let codex = "[llm.supervisor]\nharness = \"codex\"\nmodel = \"gpt-6.3-astra\"\nreasoning_effort = \"high\"\n";
    let saved = "[llm.supervisor]\nharness = \"opencode\"\n";
    for (settings, flags, model) in [
        (codex, &["cas", "opencode"][..], "lab/one"),
        (codex, &["cas", "opencode", "--model", "lab/two"], "lab/two"),
        (saved, &["cas", "factory"], "lab/one"),
    ] {
        std::fs::write(&config, settings).unwrap();
        let args = match crate::cli::Cli::try_parse_from(flags).unwrap().command.unwrap() {
            crate::cli::Commands::OpenCode(args) => args.factory_args(),
            crate::cli::Commands::Factory(args) => args,
            _ => panic!("expected a launch"),
        };
        let sources = ConfigSources {
            cli_flag: args.supervisor_cli.as_deref().map(parse_supervisor_cli).transpose().unwrap(),
            supervisor_spec_json: args.supervisor_spec.clone(),
            project_config: Some(config.clone()),
            ..Default::default()
        };
        let spec = resolve_starting_supervisor(&sources, &at).unwrap();
        assert_eq!(
            (spec.cli, spec.model.as_deref(), spec.effort),
            (cas_mux::SupervisorCli::OpenCode, Some(model), None),
            "{flags:?}"
        );
        let worker = resolve_initial_worker_specs(1, &ConfigSources { cli_flag: None, supervisor_spec_json: None, ..sources }).unwrap();
        assert_eq!(worker[0].cli, cas_mux::SupervisorCli::Claude, "{flags:?}");
    }
}
