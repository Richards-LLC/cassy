use super::*;

#[test]
fn spawn_spec_cli_claude_without_model_effort_uses_safe_floor() {
    let _home = TestEnvGuard::temp_home();
    let json = build_spawn_spec_json(Some("claude"), None, None).unwrap();
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(spec.effort, Some(cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude)));
}

#[test]
fn spawn_uses_selected_fable_recipe_when_effort_is_omitted_gh_2513() {
    let home = TestEnvGuard::temp_home();
    std::fs::write(
        home.home().join(".cas/config.toml"),
        "[llm.worker]\nharness = \"claude\"\nmodel = \"claude-opus-5-5\"\nreasoning_effort = \"xhigh\"\n",
    )
    .unwrap();
    let model = "claude-fable-5-2";
    let spec =
        decoded_spawn_spec(&build_spawn_spec_json(Some("claude"), Some(model), None).unwrap());
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some(model));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
    assert!(build_spawn_spec_json(Some("claude"), Some(model), Some("minimal")).is_err());
}

/// cas-7eed: connect request resolution, queue serialization, receipt,
/// launcher construction and registration metadata under a Claude default.
#[test]
fn codex_spawn_routes_match_launcher_receipt_and_registration() {
    let mut env = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    let mut cases = Vec::new();
    for configured in ["claude", "codex"] {
        std::fs::write(
            &config,
            format!("[llm.worker]\nharness = \"{configured}\"\n"),
        )
        .unwrap();
        for (label, cli, workers) in [
            ("explicit", Some("codex"), None),
            (
                "per-worker",
                Some("claude"),
                Some(r#"[{"cli":"codex","model":"gpt-5.6-luna","effort":"xhigh"}]"#),
            ),
        ] {
            let specs = build_spawn_specs_with_project_config(
                1,
                cli,
                None,
                None,
                None,
                workers,
                Some(config.clone()),
            )
            .unwrap();
            cases.push((format!("{label}/configured-{configured}"), specs));
        }
        if configured == "codex" {
            cases.push((
                "config-default".into(),
                build_spawn_specs_with_project_config(
                    1,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(config.clone()),
                )
                .unwrap(),
            ));
        }
    }
    for lane in ["light"] {
        let (specs, _, _) = build_lane_spawn_specs(
            1,
            lane,
            None,
            None,
            &cas_factory::CapabilitySnapshot::default(),
        )
        .unwrap();
        cases.push((lane.into(), specs));
    }
    let mut mux = cas_mux::Mux::new(24, 80);
    mux.set_default_worker_spec(cas_mux::WorkerSpec::builtin_default());
    mux.set_worker_spec("probe", cas_mux::WorkerSpec::builtin_default());
    for (label, specs) in cases {
        let receipt = spawn_specs_summary(&specs, &[]);

        // Queue producers serialize the fully resolved spec. The daemon
        // must hand that same spec to the dynamic launcher.
        let queued = serde_json::to_string(&specs[0]).unwrap();
        let spec: cas_mux::WorkerSpec = serde_json::from_str(&queued).unwrap();
        let launch = mux.build_add_worker_config(
            "probe",
            project.path().into(),
            None,
            "supervisor",
            None,
            Some(spec),
        );
        let launched_cli = if launch.command == "nice" {
            launch.args[2].as_str()
        } else {
            launch.command.as_str()
        };
        assert_eq!(launched_cli, "codex", "{label}");
        let registered_cli = launch
            .args
            .iter()
            .find_map(|arg| arg.strip_prefix("mcp_servers.cs.env.CAS_FACTORY_WORKER_CLI="))
            .expect("Codex MCP registration must receive the launched CLI");
        let registered_cli: String = serde_json::from_str(registered_cli).unwrap();
        assert_eq!(registered_cli, launched_cli, "{label}");
        env.set("CAS_FACTORY_WORKER_CLI", &registered_cli);
        env.set("CAS_AGENT_ROLE", "worker");
        let mut agent = cas_types::Agent::new("codex-probe".into(), "probe".into());
        crate::daemon::apply_factory_worker_metadata(&mut agent, None);
        assert_eq!(
            worker_cli_from_agent(&agent),
            cas_mux::SupervisorCli::Codex,
            "{label}"
        );
        assert_eq!(agent.metadata["worker_cli"], launched_cli, "{label}");
    }
}

#[test]
fn spawn_receipt_links_worker_accounts_and_records_real_items() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let mut specs = Vec::new();
    let mut expected = String::new();
    for (provider, cli) in [
        (crate::accounts::Provider::Claude, cas_mux::SupervisorCli::Claude),
        (crate::accounts::Provider::Codex, cas_mux::SupervisorCli::Codex),
    ] {
        for item in ["agents", "skills"] {
            std::fs::create_dir_all(provider.base_dir(h).join(item)).unwrap();
        }
        let label = format!("{}w@x.com", provider.prefix());
        std::fs::create_dir_all(h.join(&label).join("agents")).unwrap();
        std::fs::write(h.join(&label).join(provider.credentials()), "{}").unwrap();
        // An explicit account and the same account inherited (as ~/...).
        let spec = cas_mux::WorkerSpec {
            name: None,
            cli,
            model: None,
            effort: None,
            config_dir: Some(h.join(&label).to_string_lossy().into_owned()),
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        specs.push(spec.clone());
        let inherited = cas_mux::WorkerSpec {
            config_dir: None,
            requester_config_dir: Some(format!("~/{label}")),
            ..spec
        };
        specs.push(inherited);
        let base = format!("~/.cas/{}-base", provider.name());
        expected.push_str(&format!(
            "\nAccount links: Linked 1 shared item in ~/{label} from {base}\nAccount links: Warning: 1 shared item in ~/{label} not linked to {base}: agents. Fix: cas doctor --fix --yes"
        ));
    }
    assert_eq!(spawn_account_links_notice(&specs, h), expected);
    for provider in crate::accounts::Provider::ALL {
        let account = h.join(format!("{}w@x.com", provider.prefix()));
        assert_eq!(std::fs::read_link(account.join("skills")).unwrap(), provider.base_dir(h).join("skills"));
        assert!(!account.join("agents").is_symlink(), "real items are never replaced at spawn");
    }
}

#[test]
fn configured_worker_account_overrides_recommendation_cas_8c58() {
    let home = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    crate::config::meta::registry().validate("factory.codex_home", "~/.codex-support").unwrap();
    config.set("factory.codex_home", "~/.codex-support").unwrap();
    config.save(project.path()).unwrap();
    let config = crate::config::Config::load(project.path()).unwrap();
    assert_eq!(config.get("factory.codex_home").as_deref(), Some("~/.codex-support"));
    assert!(config.list().contains(&("factory.codex_home".into(), "~/.codex-support".into())));
    let support = home.home().join(".codex-support");
    let explicit = home.home().join(".codex-explicit");
    for path in [&support, &explicit] { std::fs::create_dir(path).unwrap(); }
    let now = "2026-10-27T12:00:00Z".parse().unwrap();
    for lane in [false, true] {
        let mut specs = build_spawn_specs_with_project_config(4, Some("codex"), None, None, None,
            Some(r#"[{},{},{"config_dir":"~/.codex-explicit"},{"cli":"claude"}]"#), None).unwrap();
        specs[1].requester_config_dir = Some("/fixture/.codex-personal".into());
        let receipt = recommend_spawn_accounts(&mut specs, lane, &config.factory(), &Default::default(), now, |provider| {
            Ok(vec![crate::account_selection::tests::row(provider, "personal", 6, 0.0, 0.0)])
        }).unwrap();
        assert_eq!(specs[0].config_dir.as_deref(), Some("~/.codex-support"));
        assert_eq!(specs[1].config_dir, specs[0].config_dir);
        assert_eq!(specs[2].config_dir.as_deref(), Some("~/.codex-explicit"));
        assert_eq!(specs[3].config_dir.as_deref(), Some("/fixture/.claude-personal"));
        // The config key is a machine identifier for selection provenance.
        assert!(receipt.contains("factory.codex_home"));
        crate::account_registry::resolve_worker_accounts(&mut specs[..3], home.home()).unwrap();
        assert_eq!(specs[0].config_dir.as_deref(), support.to_str());
    }
    let mut config = config;
    config.set("factory.codex_home", "").unwrap();
    assert!(config.factory().codex_home.is_none());
    assert!(crate::config::Config::load(tempfile::tempdir().unwrap().path()).unwrap().factory().codex_home.is_none());
}

/// The Nov 13 and Nov 17 replays (cas-2820): the soonest-reset default put
/// workers on an 85%-used account while a 6%-used one sat idle. The default
/// policy picks the most headroom on the binding window.
#[test]
fn codex_spawn_picks_most_binding_headroom_by_default_cas_2820() {
    let now: chrono::DateTime<chrono::Utc> = "2026-10-27T12:00:00Z".parse().unwrap();
    let mut specs = build_spawn_specs_with_project_config(1, Some("codex"), None, None, None, None, None).unwrap();
    let receipt = recommend_spawn_accounts(&mut specs, false, &Default::default(), &Default::default(), now, |provider| {
        let row = crate::account_selection::tests::row;
        let support = row(provider, "support", 2, 85.0, 0.0);
        let daniel = row(provider, "daniel", 150, 3.0, 40.0);
        let pippenz = row(provider, "pippenz", 120, 6.0, 0.0);
        Ok(vec![support, daniel, pippenz])
    }).unwrap();
    assert_eq!(specs[0].config_dir.as_deref(), Some("/fixture/.codex-pippenz"), "{receipt}");
}

#[test]
fn spawn_specs_keep_per_worker_harness_and_account_overrides() {
    let specs = build_spawn_specs_with_project_config(
        2,
        Some("claude"),
        None,
        Some("high"),
        Some("/accounts/batch"),
        Some(
            r#"[
                    {"name":"codex-research","cli":"codex","model":"gpt-5.6","config_dir":"/accounts/codex"},
                    {"name":"claude-review","config_dir":"/accounts/claude"}
                ]"#,
        ),
        None,
    )
    .expect("per-worker specs resolve");

    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].name.as_deref(), Some("codex-research"));
    assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(specs[0].config_dir.as_deref(), Some("/accounts/codex"));
    assert_eq!(specs[1].name.as_deref(), Some("claude-review"));
    assert_eq!(specs[1].cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(specs[1].config_dir.as_deref(), Some("/accounts/claude"));
    assert_eq!(specs[1].effort, Some(cas_mux::Effort::High));
}

#[test]
fn spawn_specs_reject_more_worker_entries_than_spawn_slots() {
    let err = build_spawn_specs_with_project_config(
        1,
        None,
        None,
        None,
        None,
        Some(r#"[{"cli":"claude"},{"cli":"codex"}]"#),
        None,
    )
    .expect_err("excess worker entries must not be silently ignored");
}

#[test]
fn spawn_spec_explicit_model_and_effort_are_unchanged() {
    let _home = TestEnvGuard::temp_home();
    let json = build_spawn_spec_json(Some("claude"), Some("opus"), Some("high")).unwrap();
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
}

#[test]
fn lane_spawn_specs_use_registry_recipe_and_preserve_slot_metadata() {
    let snapshot = cas_factory::CapabilitySnapshot::default();
    let specs = build_lane_spawn_specs(
        2,
        "light",
        Some("~/.claude-alt"),
        Some(r#"[{"name":"research"},{"name":"review"}]"#),
        &snapshot,
    )
    .expect("lane should resolve");

    assert_eq!(specs.0.len(), 2);
    assert_eq!(specs.1, "codex_sol_6_2_medium");
    assert_eq!(specs.0[0].name.as_deref(), Some("research"));
    assert_eq!(specs.0[1].name.as_deref(), Some("review"));
    assert_eq!(specs.0[0].config_dir.as_deref(), Some("~/.claude-alt"));
    assert_eq!(specs.0[0].model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(specs.0[0].effort, Some(cas_mux::Effort::Medium));
    assert!(specs.2.is_empty(), "static primary should not warn");
}

#[test]
fn taste_lane_spawn_specs_use_fable_5_2_and_explicit_fable_5_1_remains_valid() {
    let _home = TestEnvGuard::temp_home();
    let (specs, recipe, warnings) = build_lane_spawn_specs(
        2,
        "taste",
        Some("~/.claude-alt"),
        Some(r#"[{"name":"taste-a"},{"name":"taste-b"}]"#),
        &cas_factory::CapabilitySnapshot::default(),
    )
    .unwrap();
    assert_eq!(recipe, "claude_fable_5_2_high");
    assert!(warnings.is_empty());
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].name.as_deref(), Some("taste-a"));
    assert_eq!(specs[1].name.as_deref(), Some("taste-b"));
    for spec in specs {
        assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(spec.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(spec.effort, Some(cas_mux::Effort::High));
        assert_eq!(spec.config_dir.as_deref(), Some("~/.claude-alt"));
    }
    assert_eq!(
        cli_for_model_slug("claude-fable-5-1"),
        Some(cas_mux::SupervisorCli::Claude)
    );
    for cli in [None, Some("claude")] {
        for effort in ["medium", "high"] {
            let json =
                build_spawn_spec_json(cli, Some("claude-fable-5-1"), Some(effort)).unwrap();
            let spec = decoded_spawn_spec(&json);
            assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
            assert_eq!(spec.model.as_deref(), Some("claude-fable-5-1"));
            assert_eq!(
                spec.effort,
                Some(effort.parse::<cas_mux::Effort>().unwrap())
            );
        }
    }
    for cli in ["codex", "grok", "opencode"] {
        let error =
            build_spawn_spec_json(Some(cli), Some("claude-fable-5-1"), Some("medium"))
                .unwrap_err();
    }
    let error =
        build_spawn_spec_json(Some("claude"), Some("claude-fable-5-1"), Some("ultra"))
            .unwrap_err();
}

#[test]
fn lane_spawn_specs_name_fallback_in_the_spawn_receipt_warning() {
    let registry = cas_factory::embedded_registry().unwrap();
    let now = cas_factory::CapabilitySnapshot::now_ms();
    let fallback = &registry.lanes["taste"].fallbacks[0];
    let mut snapshot = cas_factory::CapabilitySnapshot::default();
    snapshot.record(
        cas_factory::recipe_route_identity(
            &registry.recipes["claude_fable_5_2_high"],
            "default",
        ),
        cas_factory::CapabilityEvidence::new(
            cas_factory::CapabilityAvailability::Unavailable,
            now,
        )
        .with_reason("Claude Fable account unavailable"),
    );
    snapshot.record(
        cas_factory::recipe_route_identity(
            &registry.recipes[fallback],
            "default",
        ),
        cas_factory::CapabilityEvidence::new(
            cas_factory::CapabilityAvailability::Available,
            now,
        ),
    );

    let (specs, recipe, warnings) = build_lane_spawn_specs(
        1,
        "taste",
        None,
        None,
        &snapshot,
    )
    .expect("taste fallback should resolve");
    assert_eq!(&recipe, fallback);
    assert_eq!(specs[0].model.as_ref(), Some(&registry.recipes[fallback].model));
    assert_eq!(specs[0].effort, Some(registry.recipes[fallback].default_effort));
    assert!(!warnings.is_empty());
}

#[test]
fn lane_spawn_specs_reject_explicit_worker_recipe_fields() {
    let snapshot = cas_factory::CapabilitySnapshot::default();
    let error = build_lane_spawn_specs(
        1,
        "standard",
        None,
        Some(r#"[{"model":"gpt-5.6-sol"}]"#),
        &snapshot,
    )
    .expect_err("lane must not accept a partial explicit recipe");

}

#[test]
fn lane_spawn_specs_reject_empty_or_zero_slot_requests() {
    let snapshot = cas_factory::CapabilitySnapshot::default();
    let error = build_lane_spawn_specs(0, "light", None, None, &snapshot)
        .expect_err("lane must name a real worker slot");
}


#[test]
fn spawn_spec_rejects_claude_model_on_explicit_codex_cli() {
    let _home = TestEnvGuard::temp_home();
    let err = build_spawn_spec_json(Some("codex"), Some("claude-opus-4-5"), None)
        .expect_err("codex + claude slug must be rejected at enqueue");

    assert!(err.contains("claude-opus-4-5"), "{err}");
}

#[test]
fn spawn_spec_rejects_codex_model_on_explicit_claude_cli() {
    let _home = TestEnvGuard::temp_home();
    let err = build_spawn_spec_json(Some("claude"), Some("gpt-5.6-luna"), None)
        .expect_err("claude + codex slug must be rejected at enqueue");

    assert!(err.contains("gpt-5.6-luna"), "{err}");
}

#[test]
fn spawn_spec_rejects_haiku() {
    let _home = TestEnvGuard::temp_home();
    for cli in [None, Some("claude")] {
        for model in ["haiku", "claude-haiku-4-5-20251001"] {
            build_spawn_spec_json(cli, Some(model), Some("low"))
                .expect_err("Haiku may not reach the spawn queue");
        }
    }
}

#[test]
fn spawn_spec_rejects_suspended_terra_model() {
    let _home = TestEnvGuard::temp_home();
    let err = build_spawn_spec_json(Some("codex"), Some("gpt-5.6-terra"), None)
        .expect_err("suspended Terra must not reach the spawn queue");

    assert!(err.contains("gpt-5.6-terra"), "{err}");

    assert!(err.contains("gpt-5.6-luna"), "{err}");

    assert!(err.contains("codex_luna"), "{err}");
}

#[test]
fn spawn_spec_accepts_the_stock_models_efforts_and_rejects_minimal() {
    let _home = TestEnvGuard::temp_home();
    for effort in [
        cas_mux::Effort::Low,
        cas_mux::Effort::Medium,
        cas_mux::Effort::High,
        cas_mux::Effort::XHigh,
        cas_mux::Effort::Max,
    ] {
        let json = build_spawn_spec_json(
            Some("claude"),
            Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)),
            Some(&effort.to_string()),
        )
        .unwrap();
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
        assert_eq!(spec.effort, Some(effort));
    }
    assert!(
        build_spawn_spec_json(Some("claude"), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)), Some("minimal"))
            .is_err()
    );
}

/// The live #71 case: no `cli=` at all. The model slug is unambiguous, so
/// the model determines the harness.
#[test]
fn spawn_spec_omitted_cli_follows_an_explicit_claude_model() {
    let _home = TestEnvGuard::temp_home();
    for (model, effort) in [
        ("claude-opus-5", cas_mux::Effort::High),
        ("claude-opus-5-5", cas_mux::Effort::High),
        (cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude), cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude)),
        ("claude-sonnet-5-6", cas_mux::Effort::High),
    ] {
        let json = build_spawn_spec_json(None, Some(model), None).unwrap();
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(spec.model.as_deref(), Some(model));
        assert_eq!(spec.effort, Some(effort), "{model}");
    }
}

#[test]
fn spawn_spec_omitted_cli_follows_an_explicit_grok_model() {
    let _home = TestEnvGuard::temp_home();
    let json = build_spawn_spec_json(None, Some("grok-4.5"), None).unwrap();
    let spec = decoded_spawn_spec(&json);
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Grok);
}

#[test]
fn opencode_spawn_preserves_full_provider_model_selector_and_omits_effort() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    let json = build_spawn_spec_json(Some("opencode"), Some("local/qwen3.8"), None)
        .expect("OpenCode selector should resolve without a hard-coded model default");
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(spec.effort, None);
}

#[test]
fn opencode_model_selector_infers_opencode_when_cli_is_omitted() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    let json = build_spawn_spec_json(None, Some("local/qwen3.8"), None)
        .expect("provider/model selector should identify OpenCode");
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(spec.effort, None);
}

#[test]
fn opencode_spawn_without_a_model_uses_deepseek_flash() {
    let _env = TestEnvGuard::temp_home();
    for (cli, workers) in [(Some("opencode"), None), (None, Some(r#"[{"cli":"opencode"}]"#))] {
        let (specs, sources, _) =
            resolve_spawn_specs_with_project_config(1, cli, None, None, None, workers, None).unwrap();
        assert_eq!(specs[0].cli, cas_mux::SupervisorCli::OpenCode);
        assert_eq!(specs[0].model.as_deref(), Some("deepseek/deepseek-flash"), "{sources}");
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::High), "{sources}");
    }
}

#[test]
fn opencode_rejects_effort_outside_endpoint_accepted_set_without_remapping() {
    let mut env = TestEnvGuard::temp_home();
    env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "low,medium,xhigh");
    let err = build_spawn_spec_json(Some("opencode"), Some("local/qwen3.8"), Some("high"))
        .expect_err("unsupported local endpoint effort must fail before spawn");

    assert!(err.contains("local/qwen3.8"), "{err}");
}

#[test]
fn opencode_hosted_route_preserves_selector_and_uses_hosted_efforts() {
    let mut env = TestEnvGuard::temp_home();
    env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "minimal,high");
    for effort in [None, Some("low"), Some("medium"), Some("xhigh")] {
        let json = build_spawn_spec_json(Some("opencode"), Some("alibaba/qwen3.8-max"), effort)
            .unwrap_or_else(|error| panic!("hosted effort {effort:?} should resolve: {error}"));
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
        assert_eq!(spec.model.as_deref(), Some("alibaba/qwen3.8-max"));
        assert_eq!(
            spec.effort.map(|value| value.to_string()),
            effort.map(str::to_string)
        );
    }
}

#[test]
fn opencode_token_plan_route_is_explicit_and_separate_from_payg() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    for selector in ["qwencloud/qwen3.8-max", "hosted-token-plan/qwen3.8-max"] {
        let json = build_spawn_spec_json(Some("opencode"), Some(selector), Some("medium"))
            .unwrap_or_else(|error| panic!("Token Plan selector should resolve: {error}"));
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.model.as_deref(), Some(selector));
        assert_eq!(spec.effort, Some(cas_mux::Effort::Medium));
    }
    let json = build_spawn_spec_json(
        Some("opencode"),
        Some("alibaba/qwen3.8-max"),
        Some("medium"),
    )
    .expect("pay-as-you-go selector should remain available");
    assert_eq!(
        decoded_spawn_spec(&json).model.as_deref(),
        Some("alibaba/qwen3.8-max")
    );
}

#[test]
fn opencode_registered_recipe_runs_registry_policy_before_route_preflight() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    let error = build_spawn_spec_json(
        Some("opencode"),
        Some("qwencloud/qwen3.8-max"),
        Some("high"),
    )
    .expect_err("the registered Token Plan recipe must reject high before route preflight");

}

#[test]
fn opencode_routes_that_cannot_run_are_refused_before_queueing() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    env.remove(crate::opencode_preflight::DASHSCOPE_API_KEY_ENV);
    let bin = tempfile::tempdir().unwrap();
    env.set("PATH", format!("{}:/usr/bin:/bin", bin.path().display()));
    let settings = r#"[{"info":{"providers":{"local":{"settings":{"baseURL":"http://127.0.0.1:1/v1"}}}}}]"#;
    let install = |refused: &str| {
        use std::os::unix::fs::PermissionsExt;
        let opencode = bin.path().join("opencode");
        let answer: String = refused.split(' ').map(|flag| format!("echo '  Unrecognized flag: {flag} in command opencode' >&2\n")).collect();
        std::fs::write(&opencode, format!("#!/bin/sh\n[ \"$1\" = --version ] && echo 9.9.9 && exit 0\n[ \"$1\" = debug ] && echo '{settings}' && exit 0\n{answer}exit 1\n")).unwrap();
        std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    // A broken upgrade is named as one, ahead of the missing receipt or server.
    for broken in [false, true] {
        install(if broken { "--standalone --cassy-flag-check" } else { "--cassy-flag-check" });
        for (selector, reason) in [("local/qwen3.8", "127.0.0.1:1"), ("alibaba/qwen3.8-max", "pending-conformance"), ("cloud/qwen3.8-max", "no address")] {
            let reason = if broken { "--standalone," } else { reason };
            let json = build_spawn_spec_json(Some("opencode"), Some(selector), None)
                .expect("selector remains syntactically valid");
            let spec = decoded_spawn_spec(&json);
            let error = preflight_opencode_specs(&[spec])
                .expect_err("the spawn must fail before queue insertion");
            assert!(error.contains(reason), "{error}");
        }
    }
}

#[test]
fn opencode_hosted_route_rejects_openai_effort_remaps() {
    let mut env = TestEnvGuard::temp_home();
    env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "minimal,high");
    for effort in ["minimal", "high"] {
        let error =
            build_spawn_spec_json(Some("opencode"), Some("alibaba/qwen3.8-max"), Some(effort))
                .expect_err("hosted Qwen must reject OpenAI compatibility remaps");
    }
}

#[test]
fn opencode_hosted_route_requires_supported_explicit_provider() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    for selector in ["qwen3.8-max", "alibaba/other-model"] {
        let error = build_spawn_spec_json(Some("opencode"), Some(selector), None)
            .expect_err("unsupported OpenCode route must fail before spawn");
    }
}

#[test]
fn opencode_accepts_operator_configured_effort_set() {
    let mut env = TestEnvGuard::temp_home();
    env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "minimal,high");
    let json = build_spawn_spec_json(Some("opencode"), Some("local/qwen3.8"), Some("high"))
        .expect("local endpoint effort set should be configurable");
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
}

#[test]
fn opencode_accepts_project_configured_effort_set() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    let tmp = tempfile::tempdir().expect("temp project config");
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
[factory.defaults]
opencode_accepted_efforts = ["minimal", "high"]
"#,
    )
    .unwrap();

    let json = build_spawn_spec_json_with_project_config(
        Some("opencode"),
        Some("local/qwen3.8"),
        Some("high"),
        Some(config),
    )
    .expect("project endpoint effort set should be configurable");
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
}

#[test]
fn opencode_factory_default_model_is_config_driven() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    let tmp = tempfile::tempdir().expect("temp project config");
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
[llm]
local_only = true
[llm.local]
harnesses = ["opencode"]
models = ["local/qwen3.8", "deepseek/deepseek-flash"]
[factory.defaults]
cli = "opencode"
model = "local/qwen3.8"
"#,
    )
    .unwrap();

    let json = build_spawn_spec_json_with_project_config(None, None, None, Some(config.clone()))
        .expect("OpenCode defaults should come from factory config");
    let spec = decoded_spawn_spec(&json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(spec.model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(spec.effort, None);
    for cli in ["claude", "codex", "agy"] {
        let error = build_spawn_spec_json_with_project_config(Some(cli), None, None, Some(config.clone())).unwrap_err();
        assert!(error.contains("llm.worker.harness") && error.contains(cli), "{error}");
    }
    for model in ["local/unlisted", "deepseek/deepseek-flash"] {
        let error = build_spawn_spec_json_with_project_config(Some("opencode"), Some(model), None, Some(config.clone())).unwrap_err();
        assert!(error.contains("llm.worker.model") && error.contains(model), "{error}");
    }
}

#[test]
fn opencode_spawn_does_not_inherit_codex_worker_role_defaults() {
    let mut env = TestEnvGuard::temp_home();
    env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
    std::fs::write(
        env.home().join(".cas/config.toml"),
        "[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"high\"\n",
    ).unwrap();
    // Cover explicit, model-inferred and per-slot harness selection. The
    // real user config exists here deliberately, inside the isolated HOME.
    for (cli, model, workers, expected_model) in [
        (
            Some("opencode"),
            Some("local/qwen3.8"),
            None,
            "local/qwen3.8",
        ),
        (None, Some("local/qwen3.8"), None, "local/qwen3.8"),
        (
            None,
            None,
            Some(r#"[{"cli":"opencode","model":"local/qwen3.8"}]"#),
            "local/qwen3.8",
        ),
    ] {
        let (specs, sources, _) =
            resolve_spawn_specs_with_project_config(1, cli, model, None, None, workers, None)
                .unwrap();
        assert_eq!(specs[0].cli, cas_mux::SupervisorCli::OpenCode);
        assert_eq!(specs[0].model.as_deref(), Some(expected_model));
        assert_eq!(specs[0].effort, None, "{sources}");
        assert!(sources.contains("effort=registry"), "{sources}");
        assert!(!sources.contains("llm config"), "{sources}");
    }
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    std::fs::write(
        &config,
        "[factory.defaults]\ncli = \"opencode\"\nmodel = \"local/qwen3.8\"\n",
    )
    .unwrap();
    let (specs, sources, _) =
        resolve_spawn_specs_with_project_config(1, None, None, None, None, None, Some(config))
            .unwrap();
    assert_eq!(specs[0].cli, cas_mux::SupervisorCli::OpenCode);
    assert_eq!(specs[0].model.as_deref(), Some("local/qwen3.8"));
    assert_eq!(specs[0].effort, None);
    assert!(
        sources.contains("cli=factory config, model=factory config, effort=registry"),
        "{sources}"
    );
}

#[test]
fn opencode_inherits_worker_role_defaults_for_matching_or_unset_harness() {
    let mut env = TestEnvGuard::temp_home();
    env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "low");
    for harness in ["harness = \"opencode\"\n", ""] {
        std::fs::write(
            env.home().join(".cas/config.toml"),
            format!(
                "[llm.worker]\n{harness}model = \"local/qwen3.8\"\nreasoning_effort = \"low\"\n"
            ),
        )
        .unwrap();
        let (specs, sources, _) = resolve_spawn_specs_with_project_config(
            1,
            Some("opencode"),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(specs[0].model.as_deref(), Some("local/qwen3.8"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::Low));
        assert!(
            sources.contains("cli=explicit, model=llm config, effort=llm config"),
            "{sources}"
        );
    }
}

/// Matching pairs and unrecognized slugs must stay untouched — validation
/// rejects known-bad combinations, it does not police the model catalog.
#[test]
fn spawn_spec_accepts_matching_and_unknown_model_slugs() {
    let _home = TestEnvGuard::temp_home();
    for (cli, model) in [
        ("claude", "claude-opus-5"),
        ("claude", "opus"),
        ("codex", "gpt-6.1-sol"),
        ("codex", "gpt-6-sol"),
        ("grok", "grok-4.5"),
        ("codex", "some-unreleased-slug"),
    ] {
        let json = build_spawn_spec_json(Some(cli), Some(model), None)
            .unwrap_or_else(|e| panic!("cli={cli} model={model} must be accepted: {e}"));
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.model.as_deref(), Some(model));
    }
}

#[test]
fn model_slug_families_are_classified_conservatively() {
    use cas_mux::SupervisorCli;
    assert_eq!(
        cli_for_model_slug("claude-opus-5"),
        Some(SupervisorCli::Claude)
    );
    assert_eq!(cli_for_model_slug("opus"), Some(SupervisorCli::Claude));
    assert_eq!(cli_for_model_slug("SONNET"), Some(SupervisorCli::Claude));
    assert_eq!(
        cli_for_model_slug("gpt-5.6-sol"),
        Some(SupervisorCli::Codex)
    );
    assert_eq!(
        cli_for_model_slug("gpt-5.6-terra"),
        Some(SupervisorCli::Codex)
    );
    assert_eq!(
        cli_for_model_slug("local/qwen3.8"),
        Some(SupervisorCli::OpenCode)
    );
    assert_eq!(cli_for_model_slug("grok-4.5"), Some(SupervisorCli::Grok));
    assert_eq!(
        cli_for_model_slug("gemini-4-neon-xhigh"),
        Some(SupervisorCli::Agy)
    );
    assert_eq!(
        cli_for_model_slug("GEMINI-3-FLASH"),
        Some(SupervisorCli::Agy)
    );
    assert_eq!(
        cli_for_model_slug("mystery-model-9"),
        None,
        "unknown slugs must not be guessed into a harness"
    );

    let _home = TestEnvGuard::temp_home();
    let inferred = decoded_spawn_spec(&build_spawn_spec_json(None, Some("gemini-4-neon-xhigh"), None).unwrap());
    assert_eq!(inferred.cli, SupervisorCli::Agy);
    assert_eq!(inferred.model.as_deref(), Some("gemini-4-neon-xhigh"));
    for wrong in ["claude", "codex", "grok", "opencode"] {
        assert!(
            build_spawn_spec_json(Some(wrong), Some("gemini-4-neon-xhigh"), None).is_err(),
            "gemini-* must be rejected on cli={wrong}"
        );
    }
    let agy_gemini = decoded_spawn_spec(&build_spawn_spec_json(Some("agy"), Some("gemini-4-neon-xhigh"), None).unwrap());
    assert_eq!(agy_gemini.cli, SupervisorCli::Agy);
    let agy_claude = decoded_spawn_spec(&build_spawn_spec_json(Some("agy"), Some("claude-opus-5-5"), None).unwrap());
    assert_eq!(agy_claude.cli, SupervisorCli::Agy);
    assert_eq!(agy_claude.model.as_deref(), Some("claude-opus-5-5"));
}

#[test]
fn spawn_spec_omitted_cli_uses_the_stock_model_under_every_supervisor() {
    let _home = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    for supervisor in ["codex", "claude", "agy", "grok", "opencode"] {
        std::fs::write(&config, format!("[llm.supervisor]\nharness = '{supervisor}'")).unwrap();
        let json = build_spawn_spec_json_with_project_config(None, None, None, Some(config.clone())).unwrap();
        let spec = decoded_spawn_spec(&json);
        assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude, "{supervisor}");
        assert_eq!(spec.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
        assert_eq!(spec.effort, Some(cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude)));
    }
}

#[test]
fn spawn_defaults_honor_worker_llm_config_and_report_actual_sources() {
    let _home = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    for (section, harness, model, effort) in [
        ("llm", "codex", "gpt-6.1-sol", "high"),
        ("llm.worker", "codex", "gpt-6.1-sol", "high"),
        ("llm.worker", "codex", "gpt-6-sol", "low"),
        ("llm.worker", "claude", "opus", "high"),
    ] {
        std::fs::write(&config, format!(
            "[{section}]\nharness = \"{harness}\"\nmodel = \"{model}\"\nreasoning_effort = \"{effort}\"\n",
        )).unwrap();
        let (specs, sources, _) = resolve_spawn_specs_with_project_config(
            1,
            None,
            None,
            None,
            None,
            None,
            Some(config.clone()),
        )
        .unwrap();
        assert_eq!(specs[0].cli, parse_spawn_cli(Some(harness)).unwrap().unwrap());
        assert_eq!(specs[0].model.as_deref(), Some(model));
        assert_eq!(specs[0].effort, Some(effort.parse().unwrap()));
        // Same as stock is still configured; re-reading a changed file
        // must affect the very next request, without a daemon restart.
        assert!(
            sources.contains("cli=llm config, model=llm config, effort=llm config"),
            "{sources}"
        );
    }
    std::fs::write(&config, "").unwrap();
    let (specs, sources, _) =
        resolve_spawn_specs_with_project_config(1, None, None, None, None, None, Some(config))
            .unwrap();
    assert_eq!(specs[0].model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(specs[0].effort, Some(cas_mux::Effort::Medium));
    assert!(
        sources.contains("cli=registry, model=registry, effort=registry"),
        "{sources}"
    );
}

#[test]
fn spawn_worker_llm_defaults_merge_user_project_and_role_fields() {
    let _home = TestEnvGuard::temp_home();
    let user_dir = dirs::home_dir().unwrap().join(".cas");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("config.toml"),
        "[llm]\nharness = \"claude\"\nmodel = \"opus\"\nreasoning_effort = \"high\"\n[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6-sol\"\n",
    ).unwrap();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    std::fs::write(&config,
        "[llm]\nmodel = \"sonnet\"\n[llm.worker]\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"low\"\n",
    ).unwrap();
    let specs =
        build_spawn_specs_with_project_config(1, None, None, None, None, None, Some(config))
            .unwrap();
    assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(specs[0].model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(specs[0].effort, Some(cas_mux::Effort::Low));
    let user_specs =
        build_spawn_specs_with_project_config(1, None, None, None, None, None, None).unwrap();
    assert_eq!(user_specs[0].model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(user_specs[0].effort, Some(cas_mux::Effort::High));
}

#[test]
fn spawn_factory_and_explicit_recipes_override_worker_llm_defaults() {
    let _home = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    std::fs::write(&config,
        "[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"high\"\n[factory.defaults]\ncli = \"codex\"\nmodel = \"gpt-6-sol\"\neffort = \"medium\"\n",
    ).unwrap();
    let (specs, sources, _) = resolve_spawn_specs_with_project_config(
        1,
        None,
        None,
        None,
        None,
        None,
        Some(config.clone()),
    )
    .unwrap();
    assert_eq!(specs[0].model.as_deref(), Some("gpt-6-sol"));
    assert_eq!(specs[0].effort, Some(cas_mux::Effort::Medium));
    assert!(
        sources.contains("cli=factory config, model=factory config, effort=factory config"),
        "{sources}"
    );
    let (specs, sources, _) = resolve_spawn_specs_with_project_config(
        2,
        Some("codex"),
        Some("gpt-6.1-sol"),
        Some("low"),
        None,
        Some(r#"[{"cli":"claude","model":"opus","effort":"high"}]"#),
        Some(config),
    )
    .unwrap();
    assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(specs[0].model.as_deref(), Some("opus"));
    assert_eq!(specs[0].effort, Some(cas_mux::Effort::High));
    assert_eq!(specs[1].model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(specs[1].effort, Some(cas_mux::Effort::Low));
    assert!(
        sources.contains("slot 1: cli=explicit, model=explicit, effort=explicit"),
        "{sources}"
    );
    assert!(
        sources.contains("slot 2: cli=explicit, model=explicit, effort=explicit"),
        "{sources}"
    );
}

#[test]
fn spawn_explicit_harness_repairs_incompatible_worker_role_model() {
    let _home = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let config = project.path().join("config.toml");
    std::fs::write(&config,
        "[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"low\"\n",
    ).unwrap();
    let (specs, sources, _) = resolve_spawn_specs_with_project_config(
        1,
        Some("claude"),
        None,
        None,
        None,
        None,
        Some(config),
    )
    .unwrap();
    assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(specs[0].model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(specs[0].effort, Some(cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude)));
}



#[test]
fn omitted_fields_warning_names_resolved_policy_default_spec() {
    let _home = TestEnvGuard::temp_home();
    let json = build_spawn_spec_json(None, None, None).unwrap();
    let spec = decoded_spawn_spec(&json);
    let warning = spawn_spec_warning(false, false, &json);
    assert!(!warning.is_empty());
    assert!(warning.contains(spec.model.as_deref().unwrap()), "{warning}");
}

#[test]
fn omitted_fields_warning_survives_multi_worker_specs() {
    let _home = TestEnvGuard::temp_home();
    let specs = [
        decoded_spawn_spec(&build_spawn_spec_json(None, None, None).unwrap()),
        decoded_spawn_spec(&build_spawn_spec_json(Some("claude"), None, None).unwrap()),
    ];
    let warning = spawn_specs_warning(false, false, &specs);
    for spec in &specs {
        assert!(warning.contains(spec.model.as_deref().unwrap()), "{warning}");
    }
}

#[test]
fn lane_recipe_does_not_emit_omitted_model_or_effort_warning() {
    let _home = TestEnvGuard::temp_home();
    let json =
        build_spawn_spec_json(Some("claude"), Some("claude-opus-5"), Some("high")).unwrap();
    let spec = decoded_spawn_spec(&json);

    let warning = spawn_warning_for_request(true, false, false, true, &json, &[spec]);

    assert!(warning.is_empty(), "lane recipes are complete: {warning}");
}

#[test]
fn spawn_spec_omitted_cli_respects_project_factory_default() {
    let _home = TestEnvGuard::temp_home();
    let tmp = tempfile::tempdir().expect("temp project config");
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
[factory.defaults]
cli = "claude"
model = "sonnet"
effort = "high"
"#,
    )
    .unwrap();

    let json =
        build_spawn_spec_json_with_project_config(None, None, None, Some(config)).unwrap();
    let spec = decoded_spawn_spec(&json);
    let warning = spawn_spec_warning(false, false, &json);

    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some("sonnet"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
}

#[test]
fn spawn_spec_project_defaults_can_force_frontier_and_warning_nags() {
    let _home = TestEnvGuard::temp_home();
    let tmp = tempfile::tempdir().expect("temp project config");
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        r#"
[factory.defaults]
model = "opus"
effort = "high"
"#,
    )
    .unwrap();

    let json =
        build_spawn_spec_json_with_project_config(Some("claude"), None, None, Some(config))
            .unwrap();
    let spec = decoded_spawn_spec(&json);
    let warning = spawn_spec_warning(false, false, &json);

    assert_eq!(spec.model.as_deref(), Some("opus"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
    assert!(warning.contains("frontier-tier"), "{warning}");
}

/// Run the real unavailable-Codex probe in a dedicated process. PATH is
/// process-global, so changing it inside this parallel lib-test process
/// can make unrelated subprocess spawns intermittently fail with ENOENT.
/// Supplying PATH/HOME on this one child command preserves the end-to-end
/// probe coverage without exposing the temporary environment to peers.
#[test]
fn resolved_codex_spec_falls_back_to_claude_when_codex_unavailable() {
    const CHILD_TEST: &str = "tools::service::factory_ops::tests::spawn_spec_tests::\
            resolved_codex_spec_falls_back_to_claude_when_codex_unavailable_in_isolated_child";

    let home = tempfile::TempDir::new().expect("isolated child HOME");
    let empty_path = home.path().join("empty-path");
    std::fs::create_dir(&empty_path).expect("empty PATH directory");

    let output = crate::bounded_process::Command::new(
        std::env::current_exe().expect("current lib-test executable"),
    )
    .args(["--exact", CHILD_TEST, "--ignored", "--nocapture"])
    .env("CAS_CODEX_FALLBACK_ISOLATED_CHILD", "1")
    .env("HOME", home.path())
    .env("PATH", &empty_path)
    .output()
    .expect("spawn isolated unavailable-Codex child test");

    assert!(
        output.status.success(),
        "isolated unavailable-Codex child failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), CHILD_TEST);
}

#[test]
#[ignore = "subprocess helper for the isolated unavailable-Codex probe"]
fn resolved_codex_spec_falls_back_to_claude_when_codex_unavailable_in_isolated_child() {
    assert_eq!(
        std::env::var("CAS_CODEX_FALLBACK_ISOLATED_CHILD").as_deref(),
        Ok("1"),
        "helper must run only through its isolated parent"
    );
    assert!(
        !cas_factory::probe::codex_binary_present(),
        "controlled child PATH must make the real Codex binary probe fail"
    );

    let home = std::path::PathBuf::from(
        std::env::var_os("HOME").expect("isolated child HOME must be set"),
    );
    for auth_present in [false, true] {
        let auth_path = home.join(".codex/auth.json");
        if auth_present {
            std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
            std::fs::write(&auth_path, "{}").unwrap();
        } else if auth_path.exists() {
            std::fs::remove_file(&auth_path).unwrap();
        }

        let json = build_spawn_spec_json(Some("codex"), None, None).unwrap();
        let mut spec = decoded_spawn_spec(&json);
        assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);

        let claude_default_model = default_worker_model_for_cli(cas_mux::SupervisorCli::Claude);
        let notices = cas_factory::apply_codex_fallback(
            std::slice::from_mut(&mut spec),
            false,
            Some(claude_default_model),
        )
        .unwrap();

        assert_eq!(
            spec.cli,
            cas_mux::SupervisorCli::Claude,
            "controlled missing binary must fall back with auth_present={auth_present}"
        );
        assert_eq!(spec.model.as_deref(), Some(claude_default_model));
        assert_eq!(notices.len(), 1);
    }
}
