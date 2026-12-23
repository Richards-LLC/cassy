/// cas-e8ac: Antigravity (`agy`) usage-limit relays succeed without erroring,
/// and auth-failure relays switch remedies between Home Gateway / hub
/// diagnostics (`factory.gateway.enabled = true`) and local login commands
/// (`factory.gateway.enabled = false`, negative control).
#[test]
pub fn gateway_auth_failure_remedies_and_agy_usage_limit_relay_cas_e8ac() {
    use cas_observe::transcripts::UsageLimitEvidence;
    use crate::factory_auth_health::AuthFailureEvidence;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-e8ac-test");
    env.remove(cas_mux::gateway::ROUTE_ENV);

    let run_auth_relay = |gateway_enabled: bool, cli: &str, account_dir: Option<&str>| -> String {
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("[factory.gateway]\nenabled = {gateway_enabled}\n"),
        )
        .unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut supervisor = cas_types::Agent::new_with_role(
            "sup-id".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("relay-e8ac-test".into());
        agents.register(&supervisor).unwrap();

        let worker_name = format!("{cli}-worker");
        let mut worker = cas_types::Agent::new_with_role(
            format!("{cli}-id"),
            worker_name.clone(),
            cas_types::AgentRole::Worker,
        );
        worker.factory_session = Some("relay-e8ac-test".into());
        worker.metadata.insert("worker_cli".into(), cli.into());
        if let Some(dir) = account_dir {
            worker.metadata.insert("worker_account_dir".into(), dir.into());
        }
        agents.register(&worker).unwrap();

        let mut task = cas_types::Task::new(format!("cas-auth-{cli}"), "assigned task".into());
        task.assignee = Some(worker_name.clone());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();

        let mut daemon = super::super::provisioning_tests::daemon(&root);
        daemon.decide_auth_failed_workers(
            0,
            vec![(
                worker,
                AuthFailureEvidence::Failed {
                    message: "401 Unauthorized: token rejected".into(),
                    occurrence: "2026-12-18T14:10:00Z".into(),
                },
            )],
        );
        daemon.drain_relay_jobs();
        drop(daemon);
        for socket in ["test.sock", "gui.sock"] {
            let _ = std::fs::remove_file(root.join(socket));
        }
        // Held task is released back to open in both modes.
        let reloaded = crate::store::open_task_store(&root)
            .unwrap()
            .get(&format!("cas-auth-{cli}"))
            .unwrap();
        assert_eq!(reloaded.assignee, None, "held task must be released");
        let rows = crate::store::open_prompt_queue_store(&root)
            .unwrap()
            .peek_all(10)
            .unwrap();
        assert_eq!(rows.len(), 1, "one auth-failure relay: {rows:?}");
        rows[0].prompt.clone()
    };

    // Gateway enabled: Claude, Codex and Agy point to Home Gateway / hub diagnostics.
    for (cli_name, cli, dir) in [
        ("claude", cas_mux::SupervisorCli::Claude, Some("~/.cas/claude-base")),
        ("codex", cas_mux::SupervisorCli::Codex, Some("~/.cas/codex-base")),
        ("agy", cas_mux::SupervisorCli::Agy, None),
    ] {
        let prompt = run_auth_relay(true, cli_name, dir);
        let expected_gw = crate::factory_auth_health::auth_failure_remedy_for_route(cli, dir, true);
        let direct_remedy = crate::factory_auth_health::auth_failure_remedy_for_route(cli, dir, false);
        assert!(
            prompt.contains("factory.gateway") && prompt.contains(&expected_gw),
            "gateway=on {cli_name}: {prompt}"
        );
        assert!(
            !prompt.contains(&direct_remedy)
                && !prompt.contains("CLAUDE_CONFIG_DIR")
                && !prompt.contains("CODEX_HOME"),
            "gateway=on {cli_name} must not emit local-login remedy: {prompt}"
        );
    }

    // Negative control: direct mode (gateway disabled) preserves local login guidance.
    let direct_claude = run_auth_relay(false, "claude", Some("~/.claude-work"));
    assert!(
        direct_claude.contains("CLAUDE_CONFIG_DIR=~/.claude-work")
            && direct_claude.contains(&crate::factory_auth_health::auth_failure_remedy(
                cas_mux::SupervisorCli::Claude,
                Some("~/.claude-work"),
            ))
            && !direct_claude.contains("factory.gateway"),
        "direct claude: {direct_claude}"
    );
    let direct_codex = run_auth_relay(false, "codex", Some("~/.codex-work"));
    assert!(
        direct_codex.contains("CODEX_HOME=~/.codex-work")
            && direct_codex.contains(&crate::factory_auth_health::auth_failure_remedy(
                cas_mux::SupervisorCli::Codex,
                Some("~/.codex-work"),
            ))
            && !direct_codex.contains("factory.gateway"),
        "direct codex: {direct_codex}"
    );

    // Antigravity usage-limit relay produces a clean notice (no unsupported-provider error).
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role(
        "sup-agy".into(),
        "supervisor".into(),
        cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("relay-e8ac-test".into());
    agents.register(&supervisor).unwrap();
    let mut agy = cas_types::Agent::new_with_role(
        "agy-id".into(),
        "agy-worker".into(),
        cas_types::AgentRole::Worker,
    );
    agy.factory_session = Some("relay-e8ac-test".into());
    agy.metadata.insert("worker_cli".into(), "agy".into());
    agy.metadata.insert("worker_transport".into(), "gateway".into());
    agents.register(&agy).unwrap();
    let mut task = cas_types::Task::new("cas-agy-held".into(), "held agy task".into());
    task.assignee = Some("agy-worker".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();

    let mut daemon = super::super::provisioning_tests::daemon(&root);
    daemon.decide_usage_limited_workers(
        0,
        vec![(
            "agy-id".into(),
            "agy-worker".into(),
            UsageLimitEvidence::Limited {
                first_evidence: "2026-12-18T14:15:00Z".into(),
            },
        )],
    );
    daemon.drain_relay_jobs();
    drop(daemon);
    for socket in ["test.sock", "gui.sock"] {
        let _ = std::fs::remove_file(root.join(socket));
    }
    let rows = crate::store::open_prompt_queue_store(&root)
        .unwrap()
        .peek_all(10)
        .unwrap();
    assert_eq!(rows.len(), 1, "one agy usage-limit notice: {rows:?}");
    let notice = &rows[0].prompt;
    assert!(
        notice.contains("Worker agy-worker (antigravity (Home Gateway))")
            && notice.contains("cas-agy-held")
            && !notice.contains("unsupported usage-limit provider"),
        "{notice}"
    );
}
