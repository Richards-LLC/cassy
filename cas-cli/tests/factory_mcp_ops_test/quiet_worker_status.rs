use super::*;
use cas::ui::factory::director::{Liveness, idle_worker_liveness};

/// cas-9f8e: `worker_status` applies the director's effort-scaled stall window,
/// and a worker waiting for CI on the tip it pushed is not stalled. All four
/// workers have been quiet for 700 s in an open turn; the base window is 300 s.
#[tokio::test]
async fn worker_status_does_not_call_a_quiet_xhigh_or_ci_waiting_worker_stalled() {
    let codex_home = tempfile::tempdir().expect("codex home");
    let clones = tempfile::tempdir().expect("clones");
    let _guard = EnvGuard::set_optional(&[
        ("CAS_FACTORY_SESSION", None),
        ("CODEX_HOME", Some(codex_home.path().to_str().unwrap())),
    ]);
    let env = FactoryTestEnv::new();
    let quiet_since = chrono::Utc::now() - chrono::Duration::seconds(700);
    let sessions = codex_home.path().join("sessions/2026/08/13");
    std::fs::create_dir_all(&sessions).unwrap();
    let tasks = env.task_store();
    let reminders = cas::store::open_reminder_store(&env.cas_root).unwrap();
    for (name, effort) in [
        ("quiet-xhigh", "xhigh"),
        ("quiet-low", "low"),
        ("ci-own", "low"),
        ("ci-other", "low"),
    ] {
        let clone = clones.path().join(name);
        std::fs::create_dir_all(&clone).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&clone)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            name,
        ]);
        git(&["update-ref", "refs/remotes/origin/factory/lane", "HEAD"]);
        let tip = git(&["rev-parse", "HEAD"]);

        let rollout = sessions.join(format!("rollout-2026-08-13T01-00-00-{name}.jsonl"));
        std::fs::write(
            &rollout,
            format!(
                "{}\n{}\n",
                serde_json::json!({"type": "session_meta", "payload": {
                "cwd": clone, "originator": "codex-tui", "source": "cli"}}),
                serde_json::json!({"timestamp": quiet_since.to_rfc3339(), "type": "event_msg",
                "payload": {"type": "task_started", "turn_id": name}}),
            ),
        )
        .unwrap();
        std::fs::File::options()
            .append(true)
            .open(&rollout)
            .unwrap()
            .set_modified(quiet_since.into())
            .unwrap();

        let id = env.register_worker_with_metadata(
            name,
            HashMap::from([
                ("worker_cli".to_string(), "codex".to_string()),
                ("worker_effort".to_string(), effort.to_string()),
                (
                    "clone_path".to_string(),
                    clone.to_str().unwrap().to_string(),
                ),
            ]),
        );
        let mut task = Task::new(format!("cas-{name}"), format!("Work of {name}"));
        task.status = TaskStatus::InProgress;
        task.assignee = Some(name.to_string());
        tasks.add(&task).unwrap();
        let sha = match name {
            "ci-own" => tip,
            "ci-other" => "a".repeat(40),
            _ => continue,
        };
        reminders
            .create(
                &id,
                Some(&id),
                "CI finished",
                cas_store::ReminderTriggerType::Event,
                None,
                Some("ci_completed"),
                Some(&serde_json::json!({"sha": sha})),
                604_800,
                None,
            )
            .unwrap();
    }

    let result = env
        .service
        .factory_request(Parameters(factory_req("worker_status")))
        .await
        .unwrap();
    let text = get_text(&result);
    for (name, state, stalled) in [
        ("quiet-xhigh", "executing", false),
        ("quiet-low", "stalled", true),
        ("ci-own", "executing", false),
        ("ci-other", "stalled", true),
    ] {
        let block = worker_status_block(&text, name).expect(name);
        assert!(
            text.contains(&format!("liveness: {state} | {name} ")),
            "{name}:\n{text}"
        );
        // The director's reader gives the same answer, and never calls an open
        // turn ended: that would let a wake type into a working pane.
        let director = idle_worker_liveness(&env.cas_root, name).expect("director observation");
        let expected = match stalled {
            true => Liveness::Stalled,
            false => Liveness::Executing,
        };
        assert_eq!(director.state, expected, "{name}: {}", director.evidence);
        assert_eq!(block.contains("⚠ STALLED"), stalled, "{name}:\n{block}");
        assert_eq!(
            block.contains("waiting on reminder"),
            name == "ci-own",
            "{name}:\n{block}"
        );
    }
}

#[tokio::test]
async fn worker_status_shows_a_refusal_streak_under_its_worker_only() {
    let _guard = EnvGuard::set_optional(&[
        ("CAS_FACTORY_SESSION", Some("refusal-session")),
        ("CAS_AGENT_ROLE", Some("supervisor")),
    ]);
    let env = FactoryTestEnv::new();
    for (name, refusals) in [("looping", 3), ("working", 2)] {
        let id = env.register_worker_in_session(name, "refusal-session");
        for _ in 0..refusals {
            cas_runtime::config::operator_policy::append_factory_session_event_with_context(
                &env.cas_root,
                "workspace_contract_rejection",
                "refusal-session",
                Some(name),
                Some("worker"),
                &[
                    ("matched_rule", "unresolved shell variable"),
                    ("evaluated_path", "$TMPDIR/out.log"),
                    ("agent_id", id.as_str()),
                ],
            )
            .expect("log refusal");
        }
    }
    let line = "⚠ REFUSED 3 tool calls in 5m; rule: unresolved shell variable; last path: $TMPDIR/out.log";
    for (summary, full) in [(false, false), (false, true), (true, false)] {
        let mut status = factory_req("worker_status");
        status.summary = Some(summary);
        status.full = Some(full);
        let text = get_text(&env.service.factory_request(Parameters(status)).await.unwrap());
        assert_eq!(text.matches("⚠ REFUSED").count(), 1, "{text}");
        if summary {
            assert!(text.contains(&format!("looping: {line}")), "{text}");
        } else {
            assert!(worker_status_block(&text, "looping").unwrap().contains(line), "{text}");
        }
    }
}

#[tokio::test]
async fn status_separates_rejected_starts_from_a_busy_background_worker() {
    const TEST: &str = "quiet_worker_status::status_separates_rejected_starts_from_a_busy_background_worker";
    if run_authenticated_recycle_child(TEST) { return; }
    let env = factory_env_in_isolated_codex_child(TEST);
    let _session = EnvGuard::set_optional(&[("CAS_FACTORY_SESSION", Some("fixture"))]);
    let root = &env.cas_root;
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"staffing\"\n[factory]\nmax_workers = 4\nstall_threshold_secs = 3600\n",
    )
    .unwrap();
    let mut supervisor = Agent::new("test-agent-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("fixture".into());
    env.agent_store().register(&supervisor).unwrap();

    let tasks = env.task_store();
    let add = |id: &str, origin: Option<&str>| {
        let mut task = Task::new(id.into(), format!("Work of {id}"));
        task.origin_project = origin.map(str::to_owned);
        tasks.add(&task).unwrap();
    };
    add("cas-local", None);
    add("cas-idle", None);
    add("cas-hidden", None);
    add("cas-foreign", Some("elsewhere"));
    add("cas-accepted", Some("elsewhere"));
    cas_store::record_accepted_proposal_target(root, "cas-accepted", "proposal", "staffing").unwrap();
    let ledger = cas::cloud::SyncQueue::open(root).unwrap();
    ledger.init().unwrap();
    for (id, reason) in [
        ("cas-hidden", "unattributed cloud row"),
        ("cas-accepted", "task deserialize error (id=cas-accepted): invalid type: null, expected string or map"),
    ] {
        ledger.quarantine_row(cas::cloud::QUARANTINE_TASK, id, reason).unwrap();
    }

    let account = tempfile::tempdir().unwrap();
    let project = account.path().join("projects/-fixture");
    std::fs::create_dir_all(&project).unwrap();
    let busy = env.register_worker_in_session("busy", "fixture");
    let mut agent = env.agent_store().get(&busy).unwrap();
    agent.metadata.insert("worker_cli".into(), "claude".into());
    agent.metadata.insert("worker_account_dir".into(), account.path().display().to_string());
    env.agent_store().update(&agent).unwrap();
    let now = chrono::Utc::now();
    let records = [
        serde_json::json!({"timestamp": now, "type": "assistant", "message": {"stop_reason": "tool_use", "content": [
            {"type": "tool_use", "id": "shell", "name": "Bash", "input": {"command": "tests", "run_in_background": true}}]}}),
        serde_json::json!({"timestamp": now, "type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "shell", "content": "Command running in background with ID: job-42."}]}}),
        serde_json::json!({"timestamp": now, "type": "assistant", "message": {"stop_reason": "end_turn"}}),
    ];
    std::fs::write(project.join(format!("{busy}.jsonl")), records.map(|record| format!("{record}\n")).concat()).unwrap();

    let mut req = coord_req("staff_ready");
    req.task_ids = Some(["cas-local", "cas-foreign", "cas-hidden", "cas-accepted"].map(String::from).to_vec());
    req.lane = Some("missing-fixture-lane".into());
    let rows = get_text(&env.service.factory(Parameters(req)).await.unwrap());
    for expected in [
        "cas-local refused — ",
        "cas-accepted refused — ",
        "cas-foreign held — project: belongs to another project",
        "cas-hidden held — status: task is open but hidden from the task board",
    ] {
        assert!(rows.contains(expected), "missing {expected} in {rows}");
    }
    assert!(env.spawn_queue().peek(10).unwrap().is_empty());
    cas::state_snapshot::record_approved(root, "fixture", &["cas-idle".into()]).unwrap();
    let blocker = cas::store::open_prompt_queue_store(root)
        .unwrap()
        .enqueue_with_session(
            "busy",
            "supervisor",
            &cas_factory_ops::prompt_revalidation::attach_blocker_envelope("Need the key", "busy", None),
            "fixture",
        )
        .unwrap();

    for summary in [None, Some(true)] {
        let mut req = factory_req("worker_status");
        req.summary = summary;
        let text = get_text(&env.service.factory_request(Parameters(req)).await.unwrap());
        let line = |label: &str| text.lines().find(|line| line.starts_with(label)).unwrap_or_else(|| panic!("no {label} in {text}"));
        assert!(line("asks: 1").contains(&format!("msg {blocker}")), "{text}");
        // The fast poll plans nothing: saved clocks, and no held rows.
        let (ready, starts) = match summary {
            None => ("1 approved ready with capacity · oldest cas-idle", "not started: 4"),
            Some(_) => ("1 approved ready with capacity at the last check · oldest cas-idle", "not started: 2"),
        };
        assert!(text.contains(ready), "{text}");
        let starts = line(starts);
        assert!(starts.contains("cas-accepted refused: ") && starts.contains("cas-local refused: "), "{starts}");
        let workers: Vec<_> = text.lines().filter(|line| line.contains("executing")).collect();
        assert!(workers.iter().any(|line| line.contains("busy")), "{text}");
        assert!(!workers.iter().any(|line| line.contains("cas-local")), "{text}");
    }

    let at = |minutes| {
        cas::state_snapshot::host::render_at(root, "fixture", "supervisor", now + chrono::Duration::minutes(minutes)).unwrap()
    };
    let prompts = cas::store::open_prompt_queue_store(root).unwrap();
    for n in 0..4 {
        let ask = cas::supervisor_message_wakes::attach_waking_kind(&format!("question {n}"), "ask");
        prompts.enqueue_with_session(&format!("long-worker-name{n}"), "supervisor", &ask, "fixture").unwrap();
    }
    let (first, later) = (at(8), at(11));
    // The tenth minute pushes the last ask off the line.
    assert!(!first.text.contains("more: msg") && later.text.contains("and 1 more: msg"), "{}\n{}", first.text, later.text);
    assert_eq!(first.hash, later.hash, "{}\n{}", first.text, later.text);
    assert!(later.text.contains("workers: 1 executing · 0 idle"), "{}", later.text);

    add("cas-first", None);
    tasks.add_dependency(&cas_types::Dependency::new("cas-local".into(), "cas-first".into(), cas_types::DependencyType::RequiresStart)).unwrap();
    let mut req = coord_req("staff_ready");
    req.task_ids = Some(vec!["cas-local".into()]);
    get_text(&env.service.factory(Parameters(req)).await.unwrap());
    let held = at(11);
    assert_eq!(held.attention.matches("cas-local").count(), 1, "{}", held.attention);
    assert!(held.attention.contains("not started: 4") && !held.attention.contains("cas-local refused"), "{}", held.attention);
    let mut started = tasks.get("cas-local").unwrap();
    started.status = TaskStatus::InProgress;
    started.assignee = Some("busy".into());
    tasks.update(&started).unwrap();
    let after = at(8);
    assert_ne!(after.hash, later.hash);
    assert!(!after.attention.contains("cas-local"), "{}", after.attention);

    // A leased worker whose turn ended in an error, on its first CPU sample.
    use std::os::unix::process::CommandExt;
    let _harness = std::process::Command::new("/bin/sh")
        .arg0("codex")
        .args(["-c", "read line"])
        .env("CAS_AGENT_NAME", "failed")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let clone = tempfile::tempdir().unwrap();
    let sessions = account.path().join("sessions/2027/01/01");
    std::fs::create_dir_all(&sessions).unwrap();
    let failed = env.register_worker_in_session("failed", "fixture");
    let rollout = [
        serde_json::json!({"type": "session_meta", "payload": {"cwd": clone.path(), "originator": "codex-tui", "source": "cli"}}),
        serde_json::json!({"timestamp": now, "type": "event_msg", "payload": {"type": "task_complete", "error": {"message": "stream disconnected"}}}),
    ];
    std::fs::write(
        sessions.join(format!("rollout-2027-01-01T01-00-00-{failed}.jsonl")),
        rollout.map(|record| format!("{record}\n")).concat(),
    )
    .unwrap();
    let mut agent = env.agent_store().get(&failed).unwrap();
    agent.active_tasks = 1;
    agent.metadata.insert("worker_cli".into(), "codex".into());
    agent.metadata.insert("worker_account_dir".into(), account.path().display().to_string());
    agent.metadata.insert("clone_path".into(), clone.path().display().to_string());
    env.agent_store().update(&agent).unwrap();
    assert_eq!(env.agent_store().get(&failed).unwrap().active_tasks, 1);
    let state = at(1);
    assert!(state.text.contains("workers: 1 executing · 0 idle · 0 blocked · 1 stalled"), "{}", state.text);
    let mut req = factory_req("worker_status");
    req.summary = Some(true);
    let summary = get_text(&env.service.factory_request(Parameters(req)).await.unwrap());
    assert!(summary.contains("liveness: stalled | failed"), "{summary}");
    assert!(summary.contains("liveness: executing | busy"), "{summary}");
}
