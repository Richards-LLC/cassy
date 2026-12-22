use super::*;
use crate::{Pane, SupervisorCli};
use std::io::{Read, Write};

const KEY: &str = "fixture-client-key-never-in-argv";

fn build(cli: SupervisorCli, cas_root: &Path, account: &Path) -> PtyConfig {
    let mut config = Pane::build_worker_config(
        "gw-probe",
        cas_root.parent().unwrap().to_path_buf(),
        Some(&cas_root.to_path_buf()),
        "supervisor",
        SupervisorCli::Claude,
        cli,
        None,
        None,
        Some(account.to_str().unwrap()),
        Some("explicit"),
        None,
        None,
        None,
    );
    // Each build mints a fresh session id; everything else must match.
    let session = config.env.iter().find(|(k, _)| k == "CAS_SESSION_ID").map(|(_, v)| v.clone());
    if let Some(session) = session {
        for value in config.env.iter_mut().map(|(_, v)| v).chain(config.args.iter_mut()) {
            *value = value.replace(&session, "SESSION");
        }
    }
    config
}

fn snapshot(config: &PtyConfig) -> (Vec<(String, String)>, Vec<String>, Vec<String>) {
    (config.env.clone(), config.args.clone(), config.env_remove.clone())
}

fn transport(config: &PtyConfig) -> Option<&str> {
    config.env.iter().rev().find_map(|(k, v)| (k == TRANSPORT_ENV).then_some(v.as_str()))
}

fn write_config(cas_root: &Path, gateway: &str) {
    std::fs::write(cas_root.join("config.toml"), format!("[factory.gateway]\n{gateway}")).unwrap();
}

/// A loopback hub that answers its model listing 200 only for `KEY`.
fn hub() -> String {
    hub_serving(r#"{"data":[{"id":"gpt-6.1-sol","object":"model"}]}"#)
}

fn hub_serving(body: &'static str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut buf = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let ok = request.starts_with("get /v1/models ")
                && request.contains(&format!("authorization: bearer {}", KEY.to_ascii_lowercase()));
            let status = if ok { "200 OK" } else { "401 Unauthorized" };
            let _ = stream.write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        }
    });
    endpoint
}

fn key_file(dir: &Path, name: &str, key: &str, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("{key}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

/// GH #2415: a Codex worker that routes through the hub has no local account
/// catalogue, so lane recipes are verified against the hub's model listing —
/// and only when the worker would really route there.
#[test]
fn codex_hub_models_are_offered_only_when_a_codex_worker_would_route_through_the_hub() {
    let temp = tempfile::tempdir().unwrap();
    let endpoint = hub();
    let good = key_file(temp.path(), "client.key", KEY, 0o600);
    let wrong = key_file(temp.path(), "wrong.key", "not-the-key", 0o600);
    let settings = |enabled: bool, key: &Path, clients: Option<&str>| FactoryGatewayConfig {
        enabled,
        endpoint: Some(endpoint.clone()),
        key_file: Some(key.to_string_lossy().into_owned()),
        clients: clients.map(|c| vec![c.to_string()]),
        ..Default::default()
    };
    let listed = |settings| codex_hub_models_with(&settings, models);
    assert_eq!(listed(settings(true, &good, None)), Some(vec!["gpt-6.1-sol".to_string()]));
    assert_eq!(listed(settings(true, &good, Some("codex"))), Some(vec!["gpt-6.1-sol".to_string()]));
    assert_eq!(listed(settings(false, &good, None)), None, "direct route");
    assert_eq!(listed(settings(true, &good, Some("claude"))), None, "codex not routed");
    assert_eq!(listed(settings(true, &wrong, None)), None, "hub refuses the key: no hub models offered");

    // Pre-enqueue verification and one-shot resolution fail closed when enabled
    // and return Ok(None) when disabled or when the client is not routed.
    assert_eq!(
        verify_worker_route_with(&settings(true, &good, None), "codex", None, WORKER_MODEL_SETTING, models),
        Ok(Some(vec!["gpt-6.1-sol".to_string()]))
    );
    assert_eq!(verify_worker_route_with(&settings(false, &good, None), "codex", None, WORKER_MODEL_SETTING, models), Ok(None));
    assert_eq!(verify_worker_route_with(&settings(true, &good, Some("claude")), "codex", None, WORKER_MODEL_SETTING, models), Ok(None));
    let refused = verify_worker_route_with(&settings(true, &wrong, None), "codex", None, WORKER_MODEL_SETTING, models).unwrap_err();
    assert!(refused.contains("401"), "{refused}");

    let oneshot = resolve_oneshot_with(&settings(true, &good, None), "codex", models).unwrap().unwrap();
    assert_eq!(oneshot.endpoint(), endpoint);
    assert_eq!(oneshot.key(), KEY);
    assert!(resolve_oneshot_with(&settings(false, &good, None), "codex", models).unwrap().is_none());
    assert!(resolve_oneshot_with(&settings(true, &good, Some("claude")), "codex", models).unwrap().is_none());
    let oneshot_err = resolve_oneshot_with(&settings(true, &wrong, None), "codex", models).unwrap_err();
    assert!(oneshot_err.contains("401"), "{oneshot_err}");
}

#[test]
fn absent_or_disabled_gateway_config_leaves_worker_launch_byte_identical() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    let account = temp.path().join("account");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
        let _ = std::fs::remove_file(cas_root.join("config.toml"));
        let absent = snapshot(&build(cli, &cas_root, &account));
        write_config(
            &cas_root,
            &format!("enabled = false\nendpoint = \"{}\"\nkey_file = \"{}\"\n", hub(), key.display()),
        );
        let disabled = snapshot(&build(cli, &cas_root, &account));
        assert_eq!(absent, disabled, "{cli:?}");
        assert!(!disabled.0.iter().any(|(k, _)| k == TRANSPORT_ENV || k == GATEWAY_KEY_FILE_ENV), "{cli:?}");
    }
}

#[test]
fn ready_hub_routes_the_worker_and_failed_readiness_fails_closed() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    let account = temp.path().join("account");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    let endpoint = hub();
    let good = key_file(temp.path(), "client.key", KEY, 0o600);
    let wrong = key_file(temp.path(), "wrong.key", "not-the-key", 0o600);
    let shared = key_file(temp.path(), "shared.key", KEY, 0o644);
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
        let _ = std::fs::remove_file(cas_root.join("config.toml"));
        let direct = snapshot(&build(cli, &cas_root, &account));

        write_config(&cas_root, &format!("enabled = true\nendpoint = \"{endpoint}/\"\nkey_file = \"{}\"\n", good.display()));
        let routed = build(cli, &cas_root, &account);
        assert_eq!(transport(&routed), Some("gateway"), "{cli:?}");
        // The recorded route (worker_transport, shown by worker_status) and the Codex MCP
        // forward never carry the hub's host or port; only the request config does.
        let address = endpoint.trim_start_matches("http://");
        let forwarded = routed.args.iter().find(|arg| arg.contains(&format!("mcp_servers.cs.env.{TRANSPORT_ENV}=")));
        assert!(transport(&routed).into_iter().chain(forwarded.map(String::as_str)).all(|value| !value.contains(address)), "{cli:?}");
        assert!(
            !routed.env.iter().any(|(_, v)| v.contains(KEY)) && !routed.args.iter().any(|a| a.contains(KEY)),
            "{cli:?}: the key must stay in its file until Pty::spawn"
        );
        let env = |key: &str| routed.env.iter().rev().find_map(|(k, v)| (k == key).then_some(v.as_str()));
        assert_eq!(env(GATEWAY_KEY_FILE_ENV), Some(good.to_str().unwrap()));
        // The native account still supplies hooks, MCP and sessions.
        for entry in &direct.0 {
            assert!(routed.env.contains(entry), "{cli:?} lost {entry:?}");
        }
        if cli == SupervisorCli::Codex {
            assert!(routed.args.contains(&"model_provider=\"cas_gateway\"".to_string()));
            let provider = routed.args.iter().find_map(|a| a.strip_prefix("model_providers.cas_gateway=")).unwrap();
            let provider: toml::Value = toml::from_str(&format!("p = {provider}")).unwrap();
            assert_eq!(provider["p"]["base_url"].as_str(), Some(format!("{endpoint}/v1").as_str()));
            assert_eq!(provider["p"]["env_key"].as_str(), Some(CODEX_GATEWAY_KEY_ENV));
            assert_eq!(env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE"), Some("cassy/gw-probe"));
        } else {
            assert_eq!(env("ANTHROPIC_BASE_URL"), Some(endpoint.as_str()));
            assert_eq!(env("CLAUDE_AGENT_SDK_CLIENT_APP"), Some("cassy/gw-probe"));
        }

        for (gateway, status) in [
            (format!("endpoint = \"{endpoint}\"\nkey_file = \"{}\"\n", wrong.display()), Some("401")),
            (format!("endpoint = \"{endpoint}\"\nkey_file = \"{}\"\n", shared.display()), None),
            (format!("endpoint = \"http://127.0.0.1:9\"\nkey_file = \"{}\"\n", good.display()), None),
        ] {
            write_config(&cas_root, &format!("enabled = true\n{gateway}"));
            let refused = build(cli, &cas_root, &account);
            let why = refusal(&refused).expect("gateway failure must fail closed, never start direct");
            if let Some(status) = status {
                assert!(why.contains(status), "{cli:?}: {why}");
            }
            assert!(!refused.env.iter().any(|(k, _)| k == GATEWAY_KEY_FILE_ENV || k == "ANTHROPIC_BASE_URL"), "{cli:?}");
            assert!(!refused.args.iter().any(|a| a.contains("cas_gateway")), "{cli:?}");
            assert!(ensure_served(&refused, cli.backend().name()).is_err(), "{cli:?}");
        }
    }
}

/// cas-8604 / cas-1d28: supervisors route through the hub when gateway mode is
/// enabled or pinned (without `CAS_FACTORY_SUPERVISOR_ROUTE`), fail closed when
/// the hub is down or no longer routes that client, and stay untouched when off.
#[test]
fn a_commander_routed_supervisor_goes_through_the_hub_or_refuses_cas_8604() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let endpoint = hub_serving(
        r#"{"data":[{"id":"gpt-6.1-sol"},{"id":"gemini-4-neon-xhigh"},{"id":"grok-4.7"}]}"#,
    );
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    let supervisor = |cli: SupervisorCli| {
        Pane::build_supervisor_config("supervisor", temp.path().to_path_buf(), Some(&cas_root), cli, cli, &[], None, None, None)
    };
    write_config(&cas_root, &format!("enabled = false\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\n", key.display()));
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Agy, SupervisorCli::Grok] {
        let direct = supervisor(cli);
        assert_eq!(transport(&direct), None, "{cli:?}: disabled gateway keeps direct supervisor");
        let mut routed = direct.clone();
        route_supervisor(&mut routed, Some(&cas_root), "supervisor");
        assert_eq!(transport(&routed), Some("gateway"), "{cli:?}");
        let env = |key: &str| routed.env.iter().rev().find_map(|(k, v)| (k == key).then_some(v.as_str()));
        assert_eq!(env(GATEWAY_KEY_FILE_ENV), Some(key.to_str().unwrap()), "{cli:?}");
        match cli {
            SupervisorCli::Codex => assert!(routed.args.contains(&"model_provider=\"cas_gateway\"".to_string())),
            SupervisorCli::Claude => assert_eq!(env("ANTHROPIC_BASE_URL"), Some(endpoint.as_str())),
            SupervisorCli::Agy => assert_eq!(env("AGY_LLM_GATEWAY_URL"), Some(endpoint.as_str())),
            SupervisorCli::Grok => {
                assert_eq!(env("GROK_MODELS_BASE_URL"), Some(format!("{endpoint}/v1").as_str()));
                assert!(env("GROK_AUTH_PROVIDER_COMMAND").is_some_and(|cmd| cmd.contains(&key.display().to_string())));
                assert!(routed.env_remove.iter().any(|k| k == "XAI_API_KEY"));
            }
            _ => unreachable!(),
        }
    }
    env.set(ROUTE_ENV, "gateway");
    let mut mux = crate::Mux::new(24, 80);
    mux.set_supervisor_launch(crate::SupervisorLaunch {
        name: "supervisor".into(), cwd: temp.path().into(), cas_root: Some(cas_root.clone()),
        cli: SupervisorCli::Claude, worker_cli: SupervisorCli::Claude, model: None, effort: None, teams: None,
        gateway_routed: true,
    });
    for (gateway, reason, expect_initial_refusal) in [
        (format!("endpoint = \"http://127.0.0.1:9\"\nkey_file = \"{}\"\n", key.display()), "the home gateway is not ready", true),
        (format!("endpoint = \"{endpoint}\"\nkey_file = \"{}\"\nclients = [\"codex\"]\n", key.display()), "no longer routes claude", false),
    ] {
        write_config(&cas_root, &format!("enabled = true\n{gateway}"));
        let initial = supervisor(SupervisorCli::Claude);
        if expect_initial_refusal {
            assert!(refusal(&initial).is_some_and(|why| why.contains(reason)), "{:?}", refusal(&initial));
            assert!(!initial.env.iter().any(|(k, _)| k == "ANTHROPIC_BASE_URL"), "never direct on the hub's address");
        } else {
            assert_eq!(transport(&initial), None, "initial launch excluded by factory.gateway.clients stays direct");
            assert_eq!(refusal(&initial), None, "{:?}", refusal(&initial));
        }
        let restart = mux.preflight_supervisor_restart(&[]).unwrap_err().to_string();
        assert!(restart.contains(reason), "{restart}");
    }

    write_config(
        &cas_root,
        &format!("enabled = false\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\nclients = [\"claude\"]\n", key.display()),
    );
    let direct_codex = supervisor(SupervisorCli::Codex);
    assert_eq!(transport(&direct_codex), None, "Commander routing=gateway with clients=[claude] keeps Codex supervisor direct");
    assert_eq!(refusal(&direct_codex), None);
    let routed_claude = supervisor(SupervisorCli::Claude);
    assert_eq!(transport(&routed_claude), Some("gateway"));

    let mut direct_mux = crate::Mux::new(24, 80);
    direct_mux.set_supervisor_launch(crate::SupervisorLaunch {
        name: "supervisor".into(), cwd: temp.path().into(), cas_root: Some(cas_root.clone()),
        cli: SupervisorCli::Codex, worker_cli: SupervisorCli::Claude, model: None, effort: None, teams: None,
        gateway_routed: false,
    });
    let direct_restart_cfg = Pane::build_supervisor_config_with_gateway_requirement(
        "supervisor", temp.path().to_path_buf(), Some(&cas_root),
        SupervisorCli::Codex, SupervisorCli::Claude, &[], None, None, None,
        direct_mux.supervisor_launch().unwrap().gateway_routed,
    );
    assert_eq!(transport(&direct_restart_cfg), None);
    assert!(ensure_served(&direct_restart_cfg, "codex").is_ok());

    let serialized = serde_json::to_string(mux.supervisor_launch().unwrap()).unwrap();
    let roundtrip: crate::SupervisorLaunch = serde_json::from_str(&serialized).unwrap();
    assert!(roundtrip.gateway_routed);
    let legacy_json = serialized.replace(",\"gateway_routed\":true", "");
    let legacy: crate::SupervisorLaunch = serde_json::from_str(&legacy_json).unwrap();
    assert!(!legacy.gateway_routed);
}

/// cas-1d28: global `[factory.gateway] enabled = true` routes CLI and Commander
/// supervisors for Claude, Codex, Agy, and Grok without `CAS_FACTORY_SUPERVISOR_ROUTE`,
/// honors explicit local `enabled = false` overrides, and fails closed when unreachable.
#[test]
fn supervisors_route_via_global_or_project_gateway_for_all_four_clis_and_fail_closed_cas_1d28() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let home_cas = env.home().join(".cas");
    std::fs::create_dir_all(&home_cas).unwrap();
    let project = tempfile::tempdir().unwrap();
    let cas_root = project.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let key = key_file(project.path(), "client.key", KEY, 0o600);
    let listing = r#"{"data":[{"id":"gpt-6.3-astra"},{"id":"gemini-4-neon-xhigh"},{"id":"grok-imagine-image"},{"id":"grok-4.7"},{"id":"claude-opus-5-5"}]}"#;
    let endpoint = hub_serving(listing);

    write_config(
        &home_cas,
        &format!("enabled = true\nendpoint = \"{endpoint}\"\nkey_file = \"{}\"\n", key.display()),
    );

    let option = session_route_option(&cas_root);
    assert_eq!(option.preselected, "gateway");
    assert!(option.available);
    assert_eq!(option.supervisor_clients, vec!["claude", "codex", "agy", "grok"]);

    let supervisor = |cli: SupervisorCli| {
        Pane::build_supervisor_config(
            "sup-cli",
            project.path().to_path_buf(),
            Some(&cas_root),
            cli,
            cli,
            &[],
            None,
            None,
            None,
        )
    };
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Agy, SupervisorCli::Grok] {
        let routed = supervisor(cli);
        assert_eq!(transport(&routed), Some("gateway"), "{cli:?}");
        assert!(ensure_served(&routed, cli.backend().name()).is_ok(), "{cli:?}");
        assert!(
            !routed.env.iter().any(|(_, v)| v.contains(KEY)) && !routed.args.iter().any(|a| a.contains(KEY)),
            "{cli:?}: key must stay out of config and argv"
        );
        let get_env = |name: &str| routed.env.iter().rev().find_map(|(k, v)| (k == name).then_some(v.as_str()));
        match cli {
            SupervisorCli::Claude => assert_eq!(get_env("ANTHROPIC_BASE_URL"), Some(endpoint.as_str())),
            SupervisorCli::Codex => assert!(routed.args.contains(&"model_provider=\"cas_gateway\"".to_string())),
            SupervisorCli::Agy => {
                assert_eq!(get_env("AGY_LLM_GATEWAY_URL"), Some(endpoint.as_str()));
                assert!(get_env("AGY_LLM_GATEWAY_MODELS").is_some_and(|m| m.contains("gemini-4-neon-xhigh")));
                assert!(routed.args.windows(2).any(|p| p == ["--model", "gemini-4-neon-xhigh"]));
            }
            SupervisorCli::Grok => {
                assert_eq!(get_env("GROK_MODELS_BASE_URL"), Some(format!("{endpoint}/v1").as_str()));
                assert!(get_env("GROK_AUTH_PROVIDER_COMMAND").is_some_and(|cmd| cmd.starts_with("cat '")));
                assert!(routed.env_remove.iter().any(|k| k == "XAI_API_KEY"));
                assert!(routed.env_remove.iter().any(|k| k == "GROK_CODE_XAI_API_KEY"));
                assert!(routed.args.windows(2).any(|p| p == ["--model", "grok-4.7"]));
            }
            _ => unreachable!(),
        }
    }

    write_config(&cas_root, "enabled = false\n");
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Agy, SupervisorCli::Grok] {
        let direct = supervisor(cli);
        assert_eq!(transport(&direct), None, "{cli:?}: local enabled=false overrides global true");
    }

    std::fs::remove_file(cas_root.join("config.toml")).unwrap();
    write_config(
        &home_cas,
        &format!("enabled = true\nendpoint = \"http://127.0.0.1:9\"\nkey_file = \"{}\"\n", key.display()),
    );
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex, SupervisorCli::Agy, SupervisorCli::Grok] {
        let refused = supervisor(cli);
        assert!(refusal(&refused).is_some(), "{cli:?}: unreachable hub must fail closed");
        assert!(ensure_served(&refused, cli.backend().name()).is_err(), "{cli:?}");
    }
}

/// agy has no Google sign-in under the hub, and its catalogue there is the hub's whole
/// listing, so an unpinned launch must land on a Gemini model; a hub with none is not
/// an agy route.
#[test]
fn agy_routes_through_the_hub_on_a_gemini_model_and_refuses_when_the_hub_has_none() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    let route = |hub: String, model: Option<&str>| {
        write_config(&cas_root, &format!("enabled = true\nendpoint = \"{hub}\"\nkey_file = \"{}\"\n", key.display()));
        let mut config = PtyConfig::agy(
            "gw-probe", "worker", temp.path().to_path_buf(), Some(&cas_root), Some("sup"), None, model, None, None,
        );
        apply(&mut config, Some(&cas_root), "gw-probe");
        config
    };
    let model_args = |config: &PtyConfig| -> Vec<String> {
        config.args.windows(2).filter(|pair| pair[0] == "--model").map(|pair| pair[1].clone()).collect()
    };
    let gemini = r#"{"data":[{"id":"gpt-6.1-sol"},{"id":"gemini-3.1-flash-image"},{"id":"gemini-3-flash"}]}"#;

    let endpoint = hub_serving(gemini);
    let routed = route(endpoint.clone(), None);
    let env = |key: &str| routed.env.iter().rev().find_map(|(k, v)| (k == key).then_some(v.as_str()));
    assert_eq!(transport(&routed), Some("gateway"));
    assert_eq!(env("AGY_LLM_GATEWAY_URL"), Some(endpoint.as_str()));
    assert_eq!(env(GATEWAY_KEY_FILE_ENV), Some(key.to_str().unwrap()));
    assert_eq!(model_args(&routed), ["gemini-3-flash"], "not the image model, not gpt");
    assert!(!routed.env.iter().any(|(_, v)| v.contains(KEY)) && !routed.args.iter().any(|a| a.contains(KEY)));
    assert_eq!(model_args(&route(hub_serving(gemini), Some("gemini-3-flash-xhigh"))), ["gemini-3-flash-xhigh"]);
    assert_eq!(refusal(&routed), None);

    let unserved = route(hub_serving(gemini), Some("gemini-4-neon-xhigh"));
    assert_eq!(refusal(&unserved), Some("hub does not serve agy model gemini-4-neon; it serves gemini-3-flash. Set llm.worker.model (or factory.defaults.model), or the model you asked for, to one it serves"));
    assert!(!unserved.env.iter().any(|(k, _)| k == "AGY_LLM_GATEWAY_URL"));
    let supervisor = Pane::build_supervisor_config(
        "gw-probe", temp.path().to_path_buf(), Some(&cas_root), SupervisorCli::Agy, SupervisorCli::Agy, &[], Some("gemini-4-neon-xhigh"), None, None,
    );
    assert!(refusal(&supervisor).is_some_and(|why| why.contains("gemini-4-neon;") && why.contains("llm.supervisor.model")));
    assert!(refusal(&route(hub(), Some("gemini-4-neon-xhigh"))).is_some_and(|why| why.contains("it serves no Gemini model")));

    let no_gemini = route(hub(), None);
    assert!(refusal(&no_gemini).is_some(), "agy with gateway enabled and no Gemini model must fail closed");
    assert!(!no_gemini.env.iter().any(|(k, _)| k == "AGY_LLM_GATEWAY_URL") && model_args(&no_gemini).is_empty());
    assert!(ensure_served(&no_gemini, "agy").is_err());
}

/// cas-a253: the hub's recorded listing has 96 models with gemini-4-neon-xhigh past
/// agy's 32-model limit, so agy rejected the override and ran Neon at its default tier.
#[test]
fn agy_gateway_catalogue_keeps_the_requested_tier_inside_agys_custom_model_limit() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    let listing = include_str!("gateway_hub_models.json");
    let ids: Vec<String> = serde_json::from_str::<serde_json::Value>(listing).unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect();
    assert!(ids.iter().position(|id| id == "gemini-4-neon-xhigh").unwrap() >= 32);
    let launch = |model: &str| {
        write_config(
            &cas_root,
            &format!("enabled = true\nendpoint = \"{}\"\nkey_file = \"{}\"\n", hub_serving(listing), key.display()),
        );
        let mut config = PtyConfig::agy(
            "gw-probe", "worker", temp.path().to_path_buf(), Some(&cas_root), Some("sup"), None, Some(model), None, None,
        );
        apply(&mut config, Some(&cas_root), "gw-probe");
        assert_eq!(transport(&config), Some("gateway"));
        let catalogue = config.env.iter().rev().find_map(|(k, v)| (k == "AGY_LLM_GATEWAY_MODELS").then(|| v.clone()));
        let launch_flags = config.args.iter().position(|arg| arg == "--dangerously-skip-permissions").unwrap() + 1;
        (config.args.split_off(launch_flags), catalogue.unwrap())
    };

    let (args, catalogue) = launch("gemini-4-neon-xhigh");
    assert_eq!(args, ["--model", "gemini-4-neon-xhigh"]);
    assert_eq!(
        catalogue,
        "gemini-4-neon-xhigh,gemini-3-flash,gemini-3.1-flash-lite,gemini-3.5-flash-lite,gemini-3.8-flash-tiered,\
         gemini-4-carbon,gemini-4-carbon-high,gemini-4-hydrogen,gemini-4-hydrogen-xhigh,gemini-4-neon"
    );
    assert_eq!(launch("claude-opus-5-5").1.split(',').next(), Some("claude-opus-5-5"));
}

#[test]
fn agy_gateway_default_model_carries_the_effort_in_its_id_and_never_beside_it() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(ROUTE_ENV);
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    let launch = |listing: &'static str, effort: Option<&str>| {
        write_config(
            &cas_root,
            &format!("enabled = true\nendpoint = \"{}\"\nkey_file = \"{}\"\n", hub_serving(listing), key.display()),
        );
        let mut config = PtyConfig::agy(
            "gw-probe", "worker", temp.path().to_path_buf(), Some(&cas_root), Some("sup"), None, Some("default"), effort, None,
        );
        apply(&mut config, Some(&cas_root), "gw-probe");
        assert_eq!(transport(&config), Some("gateway"));
        let launch_flags = config.args.iter().position(|arg| arg == "--dangerously-skip-permissions").unwrap() + 1;
        config.args.split_off(launch_flags)
    };
    let tiered = r#"{"data":[{"id":"gemini-4-neon-xhigh"}]}"#;
    let base = r#"{"data":[{"id":"gemini-3-flash"}]}"#;
    assert_eq!(launch(tiered, Some("high")), ["--model", "gemini-4-neon-xhigh"]);
    assert_eq!(launch(base, Some("high")), ["--model", "gemini-3-flash-high"]);
    assert_eq!(launch(base, Some("max")), ["--model", "gemini-3-flash", "--effort", "max"]);
    assert_eq!(launch(base, None), ["--model", "gemini-3-flash"]);
}

#[test]
fn only_loopback_and_tailnet_endpoints_are_accepted() {
    for accepted in [
        "http://127.0.0.1:8317",
        "http://localhost:8317/",
        "http://[::1]:8317",
        "http://100.66.32.70:8317",
        "https://soundwave-linux.tailf5a734.ts.net:8317",
    ] {
        assert!(validate_endpoint(accepted).is_ok(), "{accepted}");
    }
    for refused in [
        "",
        "https://api.anthropic.com",
        "http://192.168.1.5:8317",
        "http://100.128.0.1:8317",
        "https://evil.example/x.ts.net",
        "https://ts.net.evil.example",
        "http://user:pass@127.0.0.1:8317",
        "ftp://127.0.0.1:8317",
    ] {
        assert!(validate_endpoint(refused).is_err(), "{refused}");
    }
}

/// Commander pins a session's route on its daemon, so the project setting
/// read at each spawn can neither turn a direct session on nor a gateway one off.
#[test]
fn session_pin_overrides_the_project_setting_in_both_directions() {
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let hub = "endpoint = \"http://127.0.0.1:8317\"\nkey_file = \"/k\"\n";
    for (project, pin, routed) in [
        (true, Some("direct"), false),
        (false, Some("gateway"), true),
        (true, None, true),
        (false, None, false),
    ] {
        write_config(&cas_root, &format!("enabled = {project}\n{hub}"));
        let settings = load(Some(&cas_root), pin);
        assert_eq!(settings.enabled, routed, "project={project} pin={pin:?}");
        assert_eq!(settings.endpoint.is_some(), routed, "project={project} pin={pin:?}");
    }
}

/// A CLI-started daemon pins the project's route at startup; flipping the
/// project setting afterwards never changes what its next worker gets. Runs
/// in a child process because the pin is process environment.
#[test]
fn a_cli_started_daemon_keeps_its_startup_route_after_the_project_setting_flips() {
    const CHILD: &str = "CAS_TEST_GATEWAY_PIN_CHILD";
    const RAN: &str = "CAS_TEST_GATEWAY_PIN_RAN";
    let Ok(start) = std::env::var(CHILD) else {
        for start in ["true", "false"] {
            let marker = tempfile::tempdir().unwrap();
            let ran = marker.path().join("ran");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "gateway::tests::a_cli_started_daemon_keeps_its_startup_route_after_the_project_setting_flips", "--nocapture"])
                .env(CHILD, start)
                .env(RAN, &ran)
                .env_remove(ROUTE_ENV)
                .output()
                .unwrap();
            assert!(out.status.success(), "start={start}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert!(ran.exists(), "start={start}: the child must run the test body");
        }
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    let account = temp.path().join("account");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::create_dir_all(&account).unwrap();
    let endpoint = hub();
    let key = key_file(temp.path(), "client.key", KEY, 0o600);
    let hub_settings = format!("endpoint = \"{endpoint}/\"\nkey_file = \"{}\"\n", key.display());
    write_config(&cas_root, &format!("enabled = {start}\n{hub_settings}"));
    // The daemon starts (the same hook fork_first and app init call), then the project flips.
    pin_at_start(&cas_root);
    let flipped = if start == "true" { "false" } else { "true" };
    write_config(&cas_root, &format!("enabled = {flipped}\n{hub_settings}"));
    for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
        let worker = build(cli, &cas_root, &account);
        let routed = transport(&worker) == Some("gateway");
        assert_eq!(routed, start == "true", "{cli:?}: startup route must hold after the flip");
    }
    std::fs::write(std::env::var(RAN).unwrap(), "").unwrap();
}

/// An id the hub does not list is refused by name with the setting to change;
/// an unknown id it does list passes.
#[test]
fn an_unserved_model_is_refused_naming_its_setting_cas_010f0() {
    let listed = ["claude-nova-7", "claude-opus-4-5-20251101", "gpt-9-nova"].map(String::from);
    for (cli, model) in [
        ("claude", "claude-nova-7"), ("claude", "claude-nova-7[1m]"), ("claude", "claude-opus-4-5"),
        ("claude", "opus"), ("codex", "gpt-9-nova"),
    ] {
        assert_eq!(unserved_model(cli, model, &listed), None, "{model}");
    }
    assert_eq!(unserved_model("claude", "claude-nova-8", &[]), None, "an empty listing proves nothing");
    let temp = tempfile::tempdir().unwrap();
    let settings = FactoryGatewayConfig {
        enabled: true,
        endpoint: Some(hub()),
        key_file: Some(key_file(temp.path(), "client.key", KEY, 0o600).to_string_lossy().into_owned()),
        ..Default::default()
    };
    let refused = verify_worker_route_with(&settings, "codex", Some("gpt-9-nova"), WORKER_MODEL_SETTING, models).unwrap_err();
    assert!(refused.contains("codex model gpt-9-nova; it serves gpt-6.1-sol. Set llm.worker.model"), "{refused}");
}
