use super::*;

#[test]
fn grok_sessions_dir_comes_from_the_workers_environment_not_ours_cas_3254() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("GROK_HOME", "/supervisor/grok");

    assert_eq!(
        grok_sessions_dir_from_environ(b"PATH=/bin\0GROK_HOME=/worker/grok\0HOME=/home/w\0"),
        Some(std::path::PathBuf::from("/worker/grok/sessions")),
    );
    assert_eq!(
        grok_sessions_dir_from_environ(b"HOME=/home/w\0"),
        Some(std::path::PathBuf::from("/home/w/.grok/sessions")),
        "no GROK_HOME in the worker's environment: its HOME, never ours"
    );
    assert_eq!(grok_sessions_dir_from_environ(b"GROK_HOME=\0PATH=/bin\0"), None);
}

/// cas-8a55: the seam between the pure scanner and a registered worker.
#[test]
fn a_registered_codex_worker_whose_first_turn_was_unauthorized_reads_as_an_account_failure() {
    // The seam between the pure scanner and a real registered worker: the
    // agent's spawn-time CODEX_HOME has to reach the rollout, and the
    // rollout's terminal turn has to reach the supervisor as evidence.
    let clone = "/tmp/cas-8a55-unauthorized-worker";
    let rel = "2026/09/03/rollout-2026-09-03T14-12-58-unauthorized.jsonl";
    let (account_home, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    let account_dir = account_home.path().to_str().expect("utf-8 account home");
    let rollout = sessions.join(rel);
    let mut contents = std::fs::read_to_string(&rollout).expect("fixture rollout");
    contents.push_str(
        "\n{\"timestamp\":\"2026-09-03T14:13:01.000Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{\"message\":\"Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.\",\"codex_error_info\":\"unauthorized\"}}}\n",
    );
    std::fs::write(&rollout, contents).expect("write rollout");

    let mut agent = cas_types::Agent::new(
        "codex-zen-eagle-20-session".to_string(),
        "zen-eagle-20".to_string(),
    );
    agent
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    agent
        .metadata
        .insert("clone_path".to_string(), clone.to_string());
    agent
        .metadata
        .insert("worker_account_dir".to_string(), account_dir.to_string());

    let evidence = worker_auth_failure_evidence(account_home.path(), &agent);
    let crate::factory_auth_health::AuthFailureEvidence::Failed { message, .. } = evidence
    else {
        panic!("a revoked-token first turn must read as an account failure: {evidence:?}");
    };
    assert!(message.contains("refresh token was revoked"), "{message}");
    assert_eq!(worker_account_dir(&agent).as_deref(), Some(account_dir));
}

#[test]
fn worker_status_activity_does_not_latch_onto_active_exec_rollout() {
    use std::io::Write;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let clone = "/tmp/codex-worker-active-exec";
    let worker_rel = "2026/07/28/rollout-2026-07-28T07-59-08-worker.jsonl";
    let exec_rel = "2026/07/28/rollout-2026-07-28T08-03-58-active-exec.jsonl";
    let (tmp, sessions) = fake_codex_sessions_dir_with_metadata(&[
        (worker_rel, clone, "codex-tui", "cli"),
        (exec_rel, clone, "codex_exec", "exec"),
    ]);
    let worker = sessions.join(worker_rel);
    let exec = sessions.join(exec_rel);
    let worker_mtime = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(2),
    );
    filetime::set_file_mtime(&worker, worker_mtime).unwrap();
    let mut active_exec = std::fs::OpenOptions::new()
        .append(true)
        .open(&exec)
        .unwrap();
    writeln!(
        active_exec,
        r#"{{"type":"response_item","payload":{{"type":"function_call","call_id":"exec-live","name":"shell"}}}}"#
    )
    .unwrap();

    env.set("CODEX_HOME", tmp.path());
    let path = worker_status_transcript_path(
        Some(clone),
        "codex-worker-cas-session",
        cas_mux::SupervisorCli::Codex,
    )
    .expect("the worker rollout must resolve despite the active exec child");
    assert_eq!(path, worker, "worker_status must not latch onto codex_exec");

    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "codex-worker-cas-session",
        10 * 60,
    )];
    let (age, _) = last_worker_activity_secs_with_transcript(
        &events,
        "codex-worker-cas-session",
        cas_mux::SupervisorCli::Codex,
        Some(&path),
    )
    .expect("the worker rollout mtime is activity evidence");
    assert!(
        age <= 5,
        "activity must track the live worker rollout: {age}"
    );
    assert!(
        !is_worker_stalled(true, Some(age), 300, false),
        "a worker active seconds ago must not be labelled STALLED"
    );
}

#[test]
fn worker_status_codex_rollout_drives_activity_and_in_flight_suppression() {
    use std::io::Write;

    let clone = "/tmp/codex-worker";
    let rel = "2026/07/28/rollout-2026-07-28T12-00-00-live.jsonl";
    let (_tmp, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
    let rollout = sessions.join(rel);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .unwrap();
    writeln!(
        file,
        r#"{{"type":"response_item","payload":{{"type":"function_call","call_id":"call-live","name":"apply_patch"}}}}"#
    )
    .unwrap();

    let path = resolve_worker_transcript_path_in(
        Some(&sessions),
        Some(clone),
        "codex-worker-live",
        cas_mux::SupervisorCli::Codex,
    )
    .expect("worker_status must resolve the live rollout");
    let events = vec![make_event(
        cas_types::EventType::WorkerGitCommit,
        "codex-worker-live",
        10 * 60,
    )];
    let (age, _) = last_worker_activity_secs_with_transcript(
        &events,
        "codex-worker-live",
        cas_mux::SupervisorCli::Codex,
        Some(&path),
    )
    .expect("rollout mtime is activity evidence");
    assert!(
        age <= 5,
        "fresh rollout must beat the stale Cassy event: {age}"
    );

    let in_flight = crate::tools::service::factory_ops::transcript_evidence::transcript_has_in_flight_tool_call(
        &path,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(in_flight, "unanswered Codex function call must be detected");
    assert!(
        !is_worker_stalled(true, Some(10 * 60), 300, in_flight),
        "in-flight rollout evidence must suppress the STALLED label"
    );
}

#[test]
fn hard_dead_codex_status_surfaces_cached_synthesized_and_ambiguous_salvage() {
    let empty = tempfile::tempdir().unwrap();
    let session_id = "codex-hard-dead-synthesized";
    let clone = "/tmp/codex-hard-dead";
    let synthesized = WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in(
            Some(empty.path()),
            Some(clone),
            session_id,
            cas_mux::SupervisorCli::Codex,
        ),
        base_dir_resolved: true,
    };
    let synthesized_output = hard_dead_worker_transcript_block(
        Some(&synthesized),
        Some(clone),
        session_id,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(synthesized_output.contains("Likely transcript:"));
    assert!(synthesized_output.contains(&format!("Session: {session_id}")));
    assert!(!synthesized_output.contains("unresolved Codex rollout"));

    let collision_id = "019f84af-3121-7950-ba14-b01db2dad6c7";
    let first_rel = format!("2026/07/28/rollout-first-{collision_id}.jsonl");
    let second_rel = format!("2026/07/29/rollout-second-{collision_id}.jsonl");
    let (_tmp, sessions) =
        fake_codex_sessions_dir(&[(&first_rel, clone), (&second_rel, clone)]);
    let ambiguous = WorkerStatusTranscriptResolution {
        resolution: worker_status_cached_transcript_resolution_in(
            Some(&sessions),
            Some(clone),
            collision_id,
            cas_mux::SupervisorCli::Codex,
        ),
        base_dir_resolved: true,
    };
    let ambiguous_output = hard_dead_worker_transcript_block(
        Some(&ambiguous),
        Some(clone),
        collision_id,
        cas_mux::SupervisorCli::Codex,
    );
    assert!(ambiguous_output.contains("Transcript candidates"));
    assert!(ambiguous_output.contains(&first_rel));
    assert!(ambiguous_output.contains(&second_rel));
    assert!(ambiguous_output.contains("Likely synthesized:"));
}

/// cas-ceeb, cas-b76b: a transcript over 256 KiB whose tail starts in the
/// middle of a UTF-8 character still reads. A Claude transcript ending in
/// the real "Login expired" refusal classifies as an account failure; a
/// Codex rollout ending in an out-of-credit turn classifies as limited.
#[test]
fn a_long_transcript_cut_mid_character_still_detects_the_logout() {
    const TAIL: usize = 256 * 1024;
    let dir = tempfile::tempdir().unwrap();
    // A '界' run whose 256 KiB tail starts one byte into a character.
    let long = |name: &str, record: &str| {
        let run = "界".repeat(100_000);
        let pad = (0..3)
            .find(|pad| (run.len() + pad + 1 + record.len() + 1 - TAIL) % 3 == 1)
            .unwrap();
        let body = format!("{run}{}\n{record}\n", "x".repeat(pad));
        assert!(!body.is_char_boundary(body.len() - TAIL), "the fixture must cut a character");
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        path
    };
    let claude = long(
        "session.jsonl",
        r#"{"type":"assistant","timestamp":"2026-10-20T16:42:04.720Z","message":{"model":"<synthetic>","role":"assistant","content":[{"type":"text","text":"Login expired · Please run /login"}]},"error":"authentication_failed","isApiErrorMessage":true}"#,
    );
    assert!(
        auth_failure_evidence_at(Some(&claude), cas_mux::SupervisorCli::Claude).failed(),
        "a logged-out supervisor with a long transcript must be detected"
    );
    let codex = long(
        "rollout.jsonl",
        r#"{"timestamp":"2026-10-20T19:00:00Z","type":"event_msg","payload":{"type":"task_complete","error":"You've hit your usage limit","rate_limits":{"credits":{"has_credits":false}}}}"#,
    );
    assert!(
        matches!(
            codex_rollout_usage_limit_evidence(Some(&codex), cas_mux::SupervisorCli::Codex),
            UsageLimitEvidence::Limited { .. }
        ),
        "an out-of-credit worker with a long rollout must be detected"
    );
    let agy_auth = long(
        "agy-auth.jsonl",
        r#"{"step_index":9,"source":"MODEL","type":"ERROR_MESSAGE","status":"ERROR","created_at":"2026-12-18T14:00:00Z","content":"UNAUTHENTICATED: Please sign in to Antigravity"}"#,
    );
    assert!(
        auth_failure_evidence_at(Some(&agy_auth), cas_mux::SupervisorCli::Agy).failed(),
        "an auth-failed Antigravity session with a long transcript must be detected"
    );
    let agy_limit = long(
        "agy-limit.jsonl",
        r#"{"step_index":9,"source":"MODEL","type":"ERROR_MESSAGE","status":"ERROR","created_at":"2026-12-18T14:05:00Z","content":"RESOURCE_EXHAUSTED: weekly limit reached"}"#,
    );
    assert_eq!(
        codex_rollout_usage_limit_evidence(Some(&agy_limit), cas_mux::SupervisorCli::Agy),
        UsageLimitEvidence::Limited {
            first_evidence: "2026-12-18T14:05:00Z".into(),
        }
    );
}

/// cas-e8ac: Antigravity (`agy`) sessions participate in both usage-limit and
/// auth-failure transcript scanners alongside Claude and Codex, ignoring
/// user/tool text and recovering on a subsequent healthy `PLANNER_RESPONSE`.
#[test]
fn registered_agy_worker_transcript_scans_usage_limit_auth_failure_and_recovery_cas_e8ac() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let state = env.home().join(".gemini/antigravity-cli");
    let conv_logs = state.join("brain/conv-e8ac/.system_generated/logs");
    std::fs::create_dir_all(&conv_logs).unwrap();
    let transcript = conv_logs.join("transcript.jsonl");
    let session = "agy-worker-e8ac-session";
    cas_pty::record_agy_conversation_in(&state, session, "conv-e8ac").unwrap();

    let mut agent = cas_types::Agent::new_with_role(
        session.into(),
        "agy-worker-e8ac".into(),
        cas_types::AgentRole::Worker,
    );
    agent.metadata.insert("worker_cli".into(), "agy".into());

    // User prose and failing tool output (GENERIC) quoting quota/auth errors must not fire.
    std::fs::write(
        &transcript,
        concat!(
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-18T14:00:00Z","content":"RESOURCE_EXHAUSTED and 401 unauthorized"}"#,
            "\n",
            r#"{"step_index":1,"source":"MODEL","type":"GENERIC","status":"ERROR","created_at":"2026-12-18T14:00:05Z","content":"Error: quota exceeded / Please sign in"}"#,
            "\n",
        ),
    )
    .unwrap();
    assert_eq!(
        worker_usage_limit_evidence(env.home(), &agent),
        UsageLimitEvidence::Recovered
    );
    assert_eq!(
        worker_auth_failure_evidence(env.home(), &agent),
        crate::factory_auth_health::AuthFailureEvidence::Unavailable
    );

    // Real harness usage-limit refusal records first_evidence from created_at.
    let refusal = r#"{"step_index":2,"source":"MODEL","type":"ERROR_MESSAGE","status":"ERROR","created_at":"2026-12-18T14:01:00Z","content":"RESOURCE_EXHAUSTED: quota exceeded"}"#;
    let repeat = refusal.replace("14:01:00Z", "14:02:00Z");
    std::fs::write(&transcript, format!("{refusal}\n{repeat}\n")).unwrap();
    assert_eq!(
        worker_usage_limit_evidence(env.home(), &agent),
        UsageLimitEvidence::Limited {
            first_evidence: "2026-12-18T14:01:00Z".into(),
        }
    );

    // Real harness auth refusal is detected through worker_auth_failure_evidence.
    let auth_err = r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"ERROR","created_at":"2026-12-18T14:03:00Z","error":"401 Unauthorized: invalid credentials"}"#;
    std::fs::write(&transcript, format!("{auth_err}\n")).unwrap();
    assert!(
        matches!(
            worker_auth_failure_evidence(env.home(), &agent),
            crate::factory_auth_health::AuthFailureEvidence::Failed { ref occurrence, .. }
                if occurrence == "2026-12-18T14:03:00Z"
        ),
        "agy auth failure must be detected"
    );

    // A later healthy PLANNER_RESPONSE recovers both scanners.
    let healthy = r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-18T14:04:00Z","content":"Continuing task."}"#;
    std::fs::write(&transcript, format!("{refusal}\n{auth_err}\n{healthy}\n")).unwrap();
    assert_eq!(
        worker_usage_limit_evidence(env.home(), &agent),
        UsageLimitEvidence::Recovered
    );
    assert_eq!(
        worker_auth_failure_evidence(env.home(), &agent),
        crate::factory_auth_health::AuthFailureEvidence::Healthy
    );
}

#[test]
fn worker_cli_from_agent_parses_grok_metadata() {
    let mut agent = cas_types::Agent::new("sess-1".to_string(), "grok-worker".to_string());
    agent
        .metadata
        .insert("worker_cli".to_string(), "grok".to_string());
    assert_eq!(worker_cli_from_agent(&agent), cas_mux::SupervisorCli::Grok);
}

/// cas-033a AC3: each harness's worker recipe round-trips from the env
/// its own MCP server sees, through the registry row, into the recycle
/// spec, and the routing policy accepts it.
#[test]
fn worker_recipe_round_trips_for_every_harness_cas_033a() {
    use cas_mux::SupervisorCli;
    for cli in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let model = cas_factory::default_worker_model_for_cli(cli);
        let effort = cas_factory::default_worker_effort_for_cli(cli);
        let account = format!("/accounts/{}", cli.backend().name());
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_AGENT_ROLE", "worker"),
            ("CAS_FACTORY_WORKER_CLI", cli.backend().name()),
            ("CAS_FACTORY_WORKER_MODEL", model),
            ("CAS_FACTORY_WORKER_EFFORT", effort.as_str()),
            ("CAS_FACTORY_WORKER_ACCOUNT_DIR", &account),
        ]);
        let mut agent = cas_types::Agent::new("sess".into(), format!("{cli:?}-worker"));
        agent.role = cas_types::AgentRole::Worker;
        crate::daemon::apply_factory_worker_metadata(&mut agent, None);
        let spec = worker_spec_from_agent(&agent);
        assert_eq!(spec.cli, cli);
        assert_eq!(spec.model.as_deref(), Some(model), "{cli:?}");
        assert_eq!(spec.effort, Some(effort), "{cli:?}");
        assert_eq!(spec.config_dir.as_deref(), Some(account.as_str()), "{cli:?}");
        cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
            .unwrap_or_else(|error| panic!("{cli:?} recipe must relaunch: {error}"));
    }
}

/// cas-033a AC1: a Claude worker whose row recorded the supervisor's
/// inherited default CLI (codex) next to its Claude model is recycled on
/// Claude, keeping its own model, effort and account.
#[test]
fn recycle_of_a_misrecorded_claude_worker_relaunches_on_claude_cas_033a() {
    let mut agent = cas_types::Agent::new("sess".into(), "clever-panther-60".into());
    for (key, value) in [
        ("worker_cli", "codex"),
        ("worker_model", "claude-opus-5-5"),
        ("worker_effort", "high"),
        ("worker_account_dir", "/home/u/.claude-support"),
    ] {
        agent.metadata.insert(key.into(), value.into());
    }
    let spec = worker_spec_from_agent(&agent);
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
    assert_eq!(spec.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(spec.effort, Some(cas_mux::Effort::High));
    assert_eq!(spec.config_dir.as_deref(), Some("/home/u/.claude-support"));
    cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
        .expect("the repaired recipe relaunches");

    // A record that agrees with its model is kept as recorded.
    agent.metadata.insert("worker_cli".into(), "codex".into());
    agent.metadata.insert("worker_model".into(), "gpt-6-luna".into());
    assert_eq!(worker_spec_from_agent(&agent).cli, cas_mux::SupervisorCli::Codex);

    // cas-9153: a Codex worker whose row lost `worker_cli` (read as the
    // Claude fallback) still relaunches on Codex.
    agent.metadata.remove("worker_cli");
    agent.metadata.insert("worker_model".into(), "gpt-6.1-sol".into());
    let spec = worker_spec_from_agent(&agent);
    assert_eq!(spec.cli, cas_mux::SupervisorCli::Codex);
    // cas-24f3: the Claude account came from the same foreign
    // registration; Codex has no hooks.json there, so the launch refused.
    assert_eq!(spec.config_dir, None, "a Codex relaunch must not use a Claude account");
    cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
        .expect("the repaired Codex recipe relaunches");
}

/// cas-9153: a Codex worker spawned, then recycled twice, keeps its
/// harness, model and effort on its row each time, even when a process in
/// its pane (a hook or a `cas` command) re-registers the same session.
#[test]
fn codex_worker_recycled_twice_keeps_its_harness_model_and_effort_cas_9153() {
    let temp = tempfile::tempdir().unwrap();
    let store = crate::store::open_agent_store(temp.path()).unwrap();
    let mut spec = cas_mux::WorkerSpec {
        name: Some("happy-spider-16".into()),
        cli: cas_mux::SupervisorCli::Codex,
        model: Some("gpt-6.1-sol".into()),
        effort: Some(cas_mux::Effort::High),
        config_dir: None,
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        ..Default::default()
    };
    for generation in 0..3 {
        let effort = spec.effort.map(|effort| effort.to_string());
        let pane = cas_pty::PtyConfig::codex(
            "happy-spider-16",
            "worker",
            temp.path().to_path_buf(),
            None,
            None,
            None,
            spec.model.as_deref(),
            effort.as_deref(),
            None,
        );
        let pane_value = |key: &str| {
            pane.env
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        let session = pane_value("CAS_SESSION_ID").expect("pane session");
        let pane_cli = pane_value("CAS_FACTORY_WORKER_CLI");
        let pane_model = pane_value("CAS_FACTORY_WORKER_MODEL");
        let pane_effort = pane_value("CAS_FACTORY_WORKER_EFFORT");
        // The pane's own registration, then a bare `cas` re-registration.
        for vars in [
            vec![
                ("CAS_AGENT_ROLE", Some("worker")),
                ("CAS_FACTORY_WORKER_CLI", pane_cli.as_deref()),
                ("CAS_FACTORY_WORKER_MODEL", pane_model.as_deref()),
                ("CAS_FACTORY_WORKER_EFFORT", pane_effort.as_deref()),
                ("CAS_FACTORY_WORKER_ACCOUNT_DIR", None),
            ],
            vec![
                ("CAS_AGENT_ROLE", Some("worker")),
                ("CAS_FACTORY_WORKER_CLI", None),
                ("CAS_FACTORY_WORKER_MODEL", None),
                ("CAS_FACTORY_WORKER_EFFORT", None),
                ("CAS_FACTORY_WORKER_ACCOUNT_DIR", None),
            ],
        ] {
            let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&vars);
            let mut agent = cas_types::Agent::new(session.clone(), "happy-spider-16".into());
            agent.role = cas_types::AgentRole::Worker;
            crate::daemon::apply_factory_worker_metadata(&mut agent, None);
            crate::daemon::register_with_role_reconciliation(
                store.as_ref(),
                &agent,
                Some(cas_types::AgentRole::Worker),
            )
            .unwrap();
        }
        let row = store.get(&session).unwrap();
        assert_eq!(
            row.metadata.get("worker_cli").map(String::as_str),
            Some("codex"),
            "generation {generation}"
        );
        assert_eq!(
            row.metadata.get("worker_effort").map(String::as_str),
            Some("high"),
            "generation {generation}"
        );
        spec = worker_spec_from_agent(&row);
        assert_eq!(
            spec.cli,
            cas_mux::SupervisorCli::Codex,
            "generation {generation}"
        );
        assert_eq!(
            spec.model.as_deref(),
            Some("gpt-6.1-sol"),
            "generation {generation}"
        );
        assert_eq!(
            spec.effort,
            Some(cas_mux::Effort::High),
            "generation {generation}"
        );
        cas_factory::validate_explicit(&spec, &cas_factory::CapabilitySnapshot::default())
            .unwrap_or_else(|error| {
                panic!("generation {generation} recipe must relaunch: {error}")
            });
    }
}
#[test]
fn worker_cli_from_agent_defaults_to_claude_when_missing_or_invalid() {
    let agent = cas_types::Agent::new("sess-1".to_string(), "legacy-worker".to_string());
    assert_eq!(
        worker_cli_from_agent(&agent),
        cas_mux::SupervisorCli::Claude,
        "no worker_cli metadata (legacy agent) must default to Claude"
    );

    let mut bad_agent = cas_types::Agent::new("sess-2".to_string(), "bad-worker".to_string());
    bad_agent
        .metadata
        .insert("worker_cli".to_string(), "not-a-real-cli".to_string());
    assert_eq!(
        worker_cli_from_agent(&bad_agent),
        cas_mux::SupervisorCli::Claude,
        "an unparseable worker_cli value must default to Claude, not panic"
    );
}

#[test]
fn render_transcript_block_resolved_contains_session_and_path() {
    let path = std::path::PathBuf::from("/home/u/.claude/projects/x/ses.jsonl");
    let got = render_transcript_block(
        &TranscriptResolution::Resolved(path.clone()),
        TEST_SESSION,
        true,
    );
    assert!(got.contains("Transcript: /home/u/.claude/projects/x/ses.jsonl"));
    assert!(got.contains(&format!("Session: {TEST_SESSION}")));
    assert!(!got.contains("Likely"));
}

#[test]
fn render_transcript_block_synthesized_labels_likely_and_surfaces_session() {
    let synth = "~/.claude/projects/-home-x/ses.jsonl".to_string();
    let got = render_transcript_block(
        &TranscriptResolution::Synthesized(synth.clone()),
        TEST_SESSION,
        true,
    );
    assert!(got.contains(&format!("Likely transcript: {synth}")));
    assert!(got.contains(&format!("Session: {TEST_SESSION}")));
}

#[test]
fn render_transcript_block_synthesized_no_home_notes_skipped_glob() {
    // cas-900b adversarial P3: distinguish home-dir failure from
    // clone-path failure.
    let synth = synthesized_unknown_clone_path(TEST_SESSION);
    let got = render_transcript_block(
        &TranscriptResolution::Synthesized(synth),
        TEST_SESSION,
        false,
    );
    assert!(got.contains("home dir unresolvable"));
    assert!(got.contains("glob skipped"));
}

#[test]
fn render_transcript_block_ambiguous_lists_candidates_with_session_and_fallback() {
    let matches = vec![
        std::path::PathBuf::from("/p/a/ses.jsonl"),
        std::path::PathBuf::from("/p/b/ses.jsonl"),
    ];
    let synthesized = "~/.claude/projects/-p-a/ses.jsonl".to_string();
    let got = render_transcript_block(
        &TranscriptResolution::Ambiguous {
            matches,
            synthesized: synthesized.clone(),
            truncated: false,
        },
        TEST_SESSION,
        true,
    );
    assert!(got.contains(&format!("candidates (session {TEST_SESSION})")));
    assert!(got.contains("- /p/a/ses.jsonl"));
    assert!(got.contains("- /p/b/ses.jsonl"));
    assert!(got.contains(&format!("Likely synthesized: {synthesized}")));
    assert!(!got.contains("truncated"));
}

#[test]
fn render_transcript_block_ambiguous_truncated_notes_cap() {
    let got = render_transcript_block(
        &TranscriptResolution::Ambiguous {
            matches: vec![std::path::PathBuf::from("/p/a/ses.jsonl")],
            synthesized: "<s>".to_string(),
            truncated: true,
        },
        TEST_SESSION,
        true,
    );
    assert!(got.contains("truncated"));
    assert!(got.contains(&format!("{MAX_TRANSCRIPT_CANDIDATES}")));
}
