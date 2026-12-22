// app-test #[test]
pub fn limit_notice_reports_reset_once_without_switch_even_after_daemon_restart() {
    use cas_observe::transcripts::UsageLimitEvidence;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "provision-test");
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("supervisor-id".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.factory_session = Some("provision-test".into());
    agents.register(&supervisor).unwrap();
    for cli in ["claude", "codex"] {
        let mut worker = cas_types::Agent::new_with_role(cli.into(), cli.into(), cas_types::AgentRole::Worker);
        worker.factory_session = Some("provision-test".into());
        worker.metadata.insert("worker_cli".into(), cli.into());
        let account = env.home().join(format!(".{cli}-limited"));
        worker.metadata.insert("worker_account_dir".into(), account.to_string_lossy().into());
        std::fs::create_dir_all(account.join("sessions")).unwrap();
        if cli == "codex" {
            std::fs::write(account.join("sessions/rollout.jsonl"), serde_json::json!({
                "payload": {"rate_limits": {"primary": {
                    "used_percent": 100.0, "window_minutes": 300,
                    "resets_at": 4071038400i64
                }}}
            }).to_string()).unwrap();
        }
        agents.register(&worker).unwrap();
        let mut task = cas_types::Task::new(format!("cas-{cli}"), "held task".into());
        task.assignee = Some(cli.into());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    }
    for _restart in 0..2 {
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        for stamp in ["first", "first", "next"] {
            daemon.decide_usage_limited_workers(0, ["claude", "codex"].into_iter().map(|cli| (
                cli.into(), cli.into(), UsageLimitEvidence::Limited { first_evidence: stamp.into() }
            )).collect());
            daemon.drain_relay_jobs();
        }
        drop(daemon);
        // The fixture listeners leave their socket files after drop.
        for socket in ["test.sock", "gui.sock"] {
            std::fs::remove_file(root.join(socket)).unwrap();
        }
    }
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    assert_eq!(rows.len(), 4, "one notice for each provider and distinct episode, including restart: {rows:?}");
    for row in rows {
        // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
        assert_eq!(row.target, "supervisor");
        // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
        assert!(row.prompt.contains("limited"), "account must be named: {}", row.prompt);
        // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
        if row.prompt.contains("Worker codex") {
            let reset = chrono::DateTime::from_timestamp(4071038400, 0).unwrap()
                .with_timezone(&chrono::Local).format("%Y-%m-%d %I:%M %p %Z").to_string();
            // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
            assert!(row.prompt.contains(&reset), "absolute local reset missing: {}", row.prompt);
        } else {
            // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
            assert!(row.prompt.contains("reset time unavailable"), "{}", row.prompt);
        }
        // pin: the supervisor notice must identify account/reset availability and retain recovery guidance.
        assert!(row.prompt.contains("reassign or recover"), "{}", row.prompt);
    }
    assert!(crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap().is_empty());
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    for cli in ["claude", "codex"] {
        assert_eq!(agents.get(cli).unwrap().metadata["worker_account_dir"],
            env.home().join(format!(".{cli}-limited")).to_string_lossy());
        for stamp in ["first", "next"] {
            let episode = cas_observe::usage_limits::episode_key("provision-test", cli, stamp);
            assert!(queue.limit_episode(&episode).unwrap().unwrap().0.is_none());
        }
    }
    // A repeated report replays the stored notice; only a legacy switch row
    // (one with a request id) is re-described under the report-only policy.
    let episode = cas_observe::usage_limits::episode_key("provision-test", "codex", "first");
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    db.execute("UPDATE usage_limit_episodes SET detail='stored notice' WHERE episode=?", [&episode]).unwrap();
    let repeat = || cas_observe::usage_limits::record_usage_limit(&root, "codex", &episode).unwrap();
    assert_eq!(repeat(), "stored notice");
    db.execute("UPDATE usage_limit_episodes SET detail='old switch', request_id=73 WHERE episode=?", [&episode]).unwrap();
    assert!(repeat().contains("No restart queued"), "a legacy switch notice must not be replayed");
    // A queued 3.84 switch must also be inert after upgrading.
    let mut legacy = serde_json::to_value(cas_mux::WorkerSpec::builtin_default()).unwrap();
    legacy["limit_recycle"] = serde_json::json!({
        "agent_id":"codex", "episode":"old", "session":"provision-test",
        "old_account":"/old", "task_ids":["cas-codex"], "cwd":"/kept"
    });
    let id = queue.enqueue_recycle("codex", Some(&legacy.to_string()), Some("provision-test")).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&root);
    daemon.enqueue_spawn_requests().unwrap();
    assert!(daemon.pending_spawns.is_empty(), "legacy limit switches must never reach the stop/respawn path");
    assert!(queue.peek(10).unwrap().is_empty(), "legacy row was consumed");
    // recent_spawn_lifecycle only exposes action=spawn, so read the
    // persisted recycle outcome directly, as the shutdown tests do.
    let state: String = rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row("SELECT spawn_state FROM spawn_queue WHERE id=?", [id], |row| row.get(0)).unwrap();
    assert_eq!(state, cas_store::SpawnLifecycleState::Failed.as_str());
}

/// cas-e8ac: Antigravity (`agy`) usage-limit relays succeed without erroring,
/// and auth-failure relays switch remedies between Home Gateway / hub
/// diagnostics (`factory.gateway.enabled = true`) and local login commands
/// (`factory.gateway.enabled = false`, negative control).
// app-test #[test]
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
