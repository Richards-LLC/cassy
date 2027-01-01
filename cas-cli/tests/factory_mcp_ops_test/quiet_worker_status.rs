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
        env.register_worker_in_session(name, "refusal-session");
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
