#[test]
pub fn ct2_p3_operator_mirror_unchanged_transcript_is_not_read() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "status",
        "[cas #77 agent-authored] update",
        "Ready.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut state = MirrorScanState::default();
    let agents = store.list(None).unwrap();
    scan_supervisor_replies(&root, temp.path(), "factory-1", &queue, &agents, &mut state);
    assert_eq!(state.transcript_reads, 1);
    for status in [
        cas_types::AgentStatus::Idle,
        cas_types::AgentStatus::Shutdown,
    ] {
        let mut agent = store.get("supervisor-id").unwrap();
        agent.status = status;
        store.update(&agent).unwrap();
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            &mut state,
        );
    }
    assert_eq!(
        state.transcript_reads, 1,
        "unchanged polls must not read transcript tails"
    );
    assert_eq!(operator_replies(&queue).len(), 1);
}

#[test]
pub fn ct2_p3_operator_mirror_toggle_between_polls_excludes_private_turn() {
    let (temp, root, queue) = terminal_session(vec![]);
    let mut config = crate::config::Config::default();
    config
        .set("factory.commander_mirror_enabled", "false")
        .unwrap();
    config.save(&root).unwrap();
    // CLI saving false must record the floor without a daemon poll.
    assert!(
        root.join("commander-mirror/policy.disabled").exists(),
        "disable boundary must be durable"
    );
    let path = temp
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let now = Utc::now();
    for mut value in codex_turn_at("private", "Terminal question", "Private reply", now) {
        value["timestamp"] = serde_json::json!(now.to_rfc3339());
        writeln!(file, "{value}").unwrap();
    }
    queue
        .record_terminal_operator_turn("factory-1", "Terminal question")
        .unwrap();
    config
        .set("factory.commander_mirror_enabled", "true")
        .unwrap();
    config.save(&root).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(
        operator_replies(&queue).is_empty(),
        "no poll observed false; disabled replies must still stay private"
    );
    for value in codex_turn_at(
        "public",
        "[cas #78 agent-authored] update",
        "Public reply",
        Utc::now(),
    ) {
        writeln!(file, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message, "Public reply");
}

#[test]
pub fn ct2_p3_operator_mirror_resume_starts_at_config_save() {
    let (temp, root, queue) = terminal_session(vec![]);
    let mut config = crate::config::Config::default();
    config
        .set("factory.commander_mirror_enabled", "false")
        .unwrap();
    config.save(&root).unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    config
        .set("factory.commander_mirror_enabled", "true")
        .unwrap();
    config.save(&root).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(
            temp.path()
                .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl"),
        )
        .unwrap();
    let at = Utc::now();
    for mut value in codex_turn_at(
        "public-after-resume",
        "[cas #78 agent-authored] update",
        "Reply before first enabled poll.",
        at,
    ) {
        value["timestamp"] = serde_json::json!(at.to_rfc3339());
        writeln!(file, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(
        replies.len(),
        1,
        "resume starts at CLI save, not the later daemon poll"
    );
    assert_eq!(replies[0].message, "Reply before first enabled poll.");
}

#[test]
pub fn ct2_p3_operator_mirror_excludes_workers_and_other_sessions() {
    for (role, status, session) in [
        (AgentRole::Worker, cas_types::AgentStatus::Idle, "factory-1"),
        (
            AgentRole::Worker,
            cas_types::AgentStatus::Shutdown,
            "factory-1",
        ),
        (
            AgentRole::Supervisor,
            cas_types::AgentStatus::Active,
            "factory-other",
        ),
    ] {
        let (temp, root, queue) = terminal_session(codex_turn_at(
            "foreign",
            "[cas #77 agent-authored] update",
            "Foreign reply.",
            Utc::now(),
        ));
        let store = SqliteAgentStore::open(&root).unwrap();
        let mut agent = store.get("supervisor-id").unwrap();
        agent.role = role;
        agent.status = status;
        agent.factory_session = Some(session.into());
        store.update(&agent).unwrap();
        let mut state = MirrorScanState::default();
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            &mut state,
        );
        assert_eq!(state.transcript_reads, 0);
        assert!(
            operator_replies(&queue).is_empty(),
            "excluded {role:?}/{status}/{session}"
        );
    }
}

#[test]
pub fn ct2_p3_operator_mirror_defaults_on_when_unset() {
    let config: crate::config::Config = toml::from_str("[factory]\n").unwrap();
    assert_eq!(
        config.get("factory.commander_mirror_enabled").as_deref(),
        Some("true")
    );
    assert!(
        crate::config::Config::default()
            .factory()
            .commander_mirror_enabled
    );
}

#[test]
pub fn ct2_p3_operator_mirror_cursor_invalidates_on_source_and_file_changes() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "status",
        "[cas #77 agent-authored] update",
        "Ready.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    let store = SqliteAgentStore::open(&root).unwrap();
    let mut state = MirrorScanState::default();
    let scan = |state: &mut MirrorScanState| {
        scan_supervisor_replies(
            &root,
            temp.path(),
            "factory-1",
            &queue,
            &store.list(None).unwrap(),
            state,
        )
    };
    scan(&mut state);
    let first = temp
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let second = temp
        .path()
        .join("account2/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::copy(&first, &second).unwrap();
    let mut agent = store.get("supervisor-id").unwrap();
    agent.metadata.insert(
        "supervisor_account_dir".into(),
        temp.path().join("account2").to_string_lossy().into(),
    );
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 2,
        "account/path change must invalidate"
    );
    agent.cc_session_id = Some("new-harness-session".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 3,
        "harness session change must invalidate"
    );
    // Same length, changed mtime: edits/replacements are not only appends.
    std::fs::File::open(&second)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
        .unwrap();
    scan(&mut state);
    assert_eq!(state.transcript_reads, 4, "mtime change must invalidate");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&second)
        .unwrap();
    for value in codex_turn_at(
        "new-status",
        "[cas #78 agent-authored] update",
        "New reply.",
        Utc::now(),
    ) {
        writeln!(file, "{value}").unwrap();
    }
    scan(&mut state);
    assert_eq!(state.transcript_reads, 5, "length change must invalidate");
    scan(&mut state);
    assert_eq!(state.transcript_reads, 5);
    assert_eq!(operator_replies(&queue).len(), 2);
    let rotated = second.with_file_name("rollout-2026-10-10T12-00-01-terminal.jsonl");
    std::fs::rename(&second, &rotated).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 6,
        "removed path must be resolved again"
    );
    agent
        .metadata
        .insert("supervisor_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 6,
        "must not reuse Codex path for Claude"
    );
    agent
        .metadata
        .insert("supervisor_cli".into(), "codex".into());
    store.update(&agent).unwrap();
    scan(&mut state);
    assert_eq!(
        state.transcript_reads, 7,
        "harness change invalidates source"
    );
    assert_eq!(operator_replies(&queue).len(), 2);
}

#[test]
pub fn terminal_operator_prompt_is_captured_before_the_supervisor_finishes() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    for (cli, queued) in [
        (cas_mux::SupervisorCli::Codex, false),
        (cas_mux::SupervisorCli::Claude, false),
        (cas_mux::SupervisorCli::Claude, true),
    ] {
        let now = Utc::now();
        // cas-7cd1: a real typed message that pastes harness-shaped text
        // after its own words is still the operator's (cas-7aca: so is
        // one quoting a wake line mid-sentence).
        let question = "Message from lifecycle team: please check this capture, it said wake: status from w (msg 9) · state below\n<environment_context>\n  <shell>bash</shell>\n</environment_context>";
        let input = |id: &str, text: &str, at: DateTime<Utc>| match cli {
            cas_mux::SupervisorCli::Claude if queued => vec![serde_json::json!({
                "timestamp":at.to_rfc3339(),"type":"attachment","uuid":id,"userType":"external",
                "attachment":{"type":"queued_command","origin":{"kind":"human"},
                    "prompt":[{"type":"image","source":{}},{"type":"text","text":text}]}
            })],
            cas_mux::SupervisorCli::Claude => vec![serde_json::json!({
                "timestamp":at.to_rfc3339(),"type":"user","uuid":format!("uuid-{id}"),"promptId":id,
                "origin":{"kind":"human"},"promptSource":"typed","turnOrigin":"human","userType":"external",
                "message":{"role":"user","content":[{"type":"image","source":{}},{"type":"text","text":text}]}
            })],
            _ => vec![
                serde_json::json!({"timestamp":at.to_rfc3339(),"type":"event_msg","payload":{"type":"task_started","turn_id":id}}),
                serde_json::json!({"timestamp":at.to_rfc3339(),"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
            ],
        };
        let mut values = input("pending", question, now);
        // Reject explicit machine origins even with ordinary message text,
        // as well as legacy unmarked CAS/Commander envelopes.
        for (index, (field, provenance)) in [
            ("origin", serde_json::json!({"kind":"task-notification"})),
            ("promptSource", serde_json::json!("system")),
            ("turnOrigin", serde_json::json!("task_notification")),
            ("userType", serde_json::json!("internal")),
            ("machine_prompt_provenance", serde_json::json!({"origin":"agent_authored"})),
            ("isMeta", serde_json::json!(true)),
            ("isSidechain", serde_json::json!(true)),
        ].into_iter().enumerate() {
            let mut records = input(&format!("injected-{index}"), "Ordinary looking machine text", now);
            records.last_mut().unwrap()[field] = provenance;
            values.extend(records);
        }
        if queued {
            for (field, provenance) in [
                ("origin", serde_json::json!({"kind":"task-notification"})),
                ("isMeta", serde_json::json!(true)),
            ] {
                let mut records = input(field, "Ordinary looking queued machine text", now);
                records[0]["attachment"][field] = provenance;
                values.extend(records);
            }
        }
        for (index, text) in [
            "[cas #77 operator Daniel@Phone verified 0s first] Commander send",
            "<task-notification>completed</task-notification>",
            "CAS wake: message 7 from supervisor is in your inbox",
            "Plain prefix\n<teammate-message teammate_id=\"director\">agent text</teammate-message>",
            // cas-7cd1: Codex's own context and the daemon's pane deliveries.
            "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nrules\n</INSTRUCTIONS>\n<environment_context>\n  <shell>bash</shell>\n</environment_context>",
            "<environment_context>\n  <current_date>2026-10-30</current_date>\n</environment_context>",
            "Message from director: [cas #2 agent-authored 5s first]\n\nCodex supervisor startup: 0 current workers.",
            "Message from lifecycle-wake:delivery-watchdog: Cassy delivery watchdog: a normal supervisor message may be waiting",
            // cas-7aca: a typed supervisor wake line plus its snapshot.
            "wake: status from w (msg 78) · state below\n<cas-state>\nworkers: 1\n</cas-state>",
        ].into_iter().enumerate() {
            values.extend(input(&format!("envelope-{index}"), text, now));
        }
        if cli == cas_mux::SupervisorCli::Claude {
            // Same-turn text-only projection has a different UUID and no
            // provenance. It must not become another operator bubble.
            values.push(serde_json::json!({"timestamp":now.to_rfc3339(),"type":"user","uuid":"projection",
                "message":{"role":"user","content":[{"type":"text","text":question}]}}));
            values.push(serde_json::json!({"timestamp":now.to_rfc3339(),"type":"user","uuid":"tool-result",
                "message":{"role":"user","content":[{"type":"tool_result","content":"private output"},{"type":"text","text":"Generated tool context"}]}}));
        }
        let (temp, root, queue) = terminal_session(values.clone());
        env.set("CLAUDE_CONFIG_DIR", temp.path().join("account").to_str().unwrap());
        let agents = SqliteAgentStore::open(&root).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.metadata.insert("supervisor_cli".into(), cli.backend().name().to_owned());
        agents.update(&supervisor).unwrap();
        let path = if cli == cas_mux::SupervisorCli::Claude {
            let directory = temp.path().join("account/projects").join(crate::factory_context_reset::claude_project_slug(&temp.path().to_string_lossy()));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join("supervisor-id.jsonl");
            std::fs::write(&path, values.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
            path
        } else {
            temp.path().join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl")
        };
        let mut state = MirrorScanState::default();
        let scan = |state: &mut MirrorScanState| scan_supervisor_replies(
            &root, temp.path(), "factory-1", &queue, &agents.list(None).unwrap(), state,
        );
        scan(&mut state);
        scan(&mut state);
        assert_eq!(state.operator_messages.len(), 1, "{cli:?}: live input before final answer");
        assert_eq!(state.operator_messages[0].text, question);
        assert_eq!(state.operator_messages[0].operator_label.as_deref(), Some("Terminal"));
        assert_eq!(state.operator_messages[0].device_id, "terminal");
        assert_eq!(state.operator_messages[0].state, "delivered");
        assert!(!state.operator_messages[0].stamped);
        for device in ["phone", "desktop"] {
            let rows = queue.conversation_history("factory-1", device, None, 50).unwrap();
            assert_eq!(rows.len(), 1, "{cli:?}: terminal input is owed before any assistant answer");
            assert_eq!(rows[0].source, "terminal");
            assert_eq!(rows[0].prompt, question);
            assert_eq!(rows[0].created_at, now);
            assert!(rows[0].processed_at.is_some(), "history must never re-inject the prompt");
        }
        // A new turn with identical text is a distinct question; replaying
        // the transcript after a daemon restart still retains exactly two.
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for record in input("pending-again", question, now + chrono::Duration::seconds(1)) {
            writeln!(file, "{record}").unwrap();
        }
        scan(&mut state);
        assert_eq!(state.operator_messages.len(), 2);
        scan(&mut MirrorScanState::default());
        assert_eq!(queue.conversation_history("factory-1", "phone", None, 50).unwrap().len(), 2);
    }
}

#[test]
pub fn ct2_p3_operator_mirror_without_prior_send() {
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "unsolicited-status",
        "[cas #77 agent-authored] worker update",
        "The release is ready for review.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    assert_eq!(queue.first_operator_activity_at("factory-1").unwrap(), None);

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    for device in ["phone", "desktop"] {
        let rows = queue
            .conversation_history("factory-1", device, None, 50)
            .unwrap();
        assert_eq!(rows.len(), 1, "operator lane must not need a prior send");
        assert_eq!(rows[0].target, "operator");
        let reply: crate::factory::OperatorReplyPayload =
            serde_json::from_str(&rows[0].prompt).unwrap();

        assert_eq!(reply.kind, crate::factory::OperatorTurnKind::Status);
        assert_eq!(reply.reply_to, None);
        assert_eq!(reply.device_id, "*");
    }
}

#[test]
pub fn ct2_p3_operator_mirror_survives_supervisor_state_changes() {
    for status in [
        cas_types::AgentStatus::Idle,
        cas_types::AgentStatus::Stale,
        cas_types::AgentStatus::Shutdown,
    ] {
        let question = "Is the release ready?";
        let (temp, root, queue) = terminal_session(codex_turn_at(
            "final-before-idle",
            question,
            "Yes, it is ready.",
            Utc::now(),
        ));
        let terminal = queue
            .record_terminal_operator_turn("factory-1", question)
            .unwrap();
        let agents = SqliteAgentStore::open(&root).unwrap();
        let mut supervisor = agents.get("supervisor-id").unwrap();
        supervisor.status = status;
        agents.update(&supervisor).unwrap();

        mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
        mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

        let replies = operator_replies(&queue);
        assert_eq!(replies.len(), 1, "completed answer lost in {status}");
        assert_eq!(replies[0].message, "Yes, it is ready.");
        assert_eq!(replies[0].reply_to, Some(terminal));
    }
}

#[test]
pub fn ct2_p3_operator_mirror_opt_out_does_not_backfill_disabled_turns() {
    let question = "Keep this terminal turn private.";
    let (temp, root, queue) = terminal_session(codex_turn_at(
        "private-turn",
        question,
        "Private answer.",
        Utc::now() - chrono::Duration::seconds(10),
    ));
    queue
        .record_terminal_operator_turn("factory-1", question)
        .unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[factory]\ncommander_mirror_enabled = false\n",
    )
    .unwrap();
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(
        operator_replies(&queue).is_empty(),
        "explicit opt-out must stop mirroring"
    );

    std::fs::write(
        root.join("config.toml"),
        "[factory]\ncommander_mirror_enabled = true\n",
    )
    .unwrap();
    // The first enabled poll starts a new window. Even terminal-linked
    // answers from the disabled interval must not backfill into it.
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    assert!(operator_replies(&queue).is_empty());
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(
            temp.path()
                .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl"),
        )
        .unwrap();
    for value in codex_turn_at(
        "public-turn",
        "[cas #78 agent-authored] new update",
        "Public status.",
        Utc::now() + chrono::Duration::seconds(1),
    ) {
        writeln!(transcript, "{value}").unwrap();
    }
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].message, "Public status.");
}

/// cas-8069: a successor's ordinary pane reply (no explicit `reply_to`) closes
/// inherited open terminal and Commander asks in `commander_mirror` with
/// cross-session `reply_to_session`, while unrelated replies, non-final progress
/// readbacks, and unclaimed foreign-session asks remain untouched.
#[test]
pub fn cas_8069_commander_mirror_resolves_inherited_asks_on_ordinary_successor_reply() {
    let (temp, root, queue) = terminal_session(vec![]);
    let agents = SqliteAgentStore::open(&root).unwrap();
    let mut successor = agents.get("supervisor-id").unwrap();
    let machine = "mirror-machine-8069";
    let base = Utc::now() - chrono::Duration::minutes(5);

    let mut predecessor = Agent::new_with_role(
        "predecessor-id".into(),
        "predecessor-sup".into(),
        AgentRole::Supervisor,
    );
    predecessor.machine_id = Some(machine.into());
    predecessor.factory_session = Some("factory-prev".into());
    predecessor.registered_at = base;
    agents.register(&predecessor).unwrap();

    let stamp = OperatorStamp {
        operator: "Fixture".into(),
        device_id: "phone-1".into(),
        device_label: "Phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    let term_ask = queue
        .record_terminal_transcript_turn(
            "factory-prev",
            "pane-prev",
            "turn-prev-1",
            "Export the refund list.",
            base + chrono::Duration::seconds(10),
        )
        .unwrap();
    let cmd_ask = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "predecessor-sup",
            "Verify the invoice totals.",
            Some("factory-prev"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(cmd_ask).unwrap();
    // Unclaimed foreign session with the exact same ask text must remain isolated.
    let foreign_ask = queue
        .record_terminal_transcript_turn(
            "factory-foreign",
            "pane-foreign",
            "turn-foreign-1",
            "Export the refund list.",
            base + chrono::Duration::seconds(15),
        )
        .unwrap();

    agents.graceful_shutdown(&predecessor.id).unwrap();

    successor.machine_id = Some(machine.into());
    agents.update(&successor).unwrap();
    let successor = agents.get("supervisor-id").unwrap();
    let claimed = agents.claim_supervisor_handoffs(&successor).unwrap();
    assert_eq!(claimed.len(), 1);
    agents
        .mark_supervisor_handoff_queued(&claimed[0].id, &successor)
        .unwrap();

    let path = temp
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let now = Utc::now();
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for value in codex_turn_at(
        "neg-unrelated",
        "[cas #78 agent-authored] worker notice",
        "Merged worker branch for cas-9999.",
        now + chrono::Duration::seconds(1),
    )
    .into_iter()
    .chain(codex_turn_at(
        "neg-progress",
        "[cas #79 agent-authored] handoff check",
        "1. Export the refund list — still in progress.\n2. Verify the invoice totals — pending.",
        now + chrono::Duration::seconds(2),
    )) {
        writeln!(file, "{value}").unwrap();
    }
    drop(file);

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 2);
    assert!(
        replies
            .iter()
            .all(|r| r.kind == crate::factory::OperatorTurnKind::Status && r.reply_to.is_none()),
        "unrelated and non-final replies must not bind inherited asks: {replies:?}"
    );
    assert!(!queue.supervisor_answered("factory-prev", term_ask).unwrap());
    assert!(!queue.supervisor_answered("factory-prev", cmd_ask).unwrap());

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    for value in codex_turn_at(
        "ans-term",
        "[cas #80 agent-authored] handoff followup",
        "Exported the refund list to refunds.csv.",
        now + chrono::Duration::seconds(3),
    )
    .into_iter()
    .chain(codex_turn_at(
        "ans-cmd",
        "[cas #81 agent-authored] handoff followup",
        "Verified the invoice totals against the ledger.",
        now + chrono::Duration::seconds(4),
    )) {
        writeln!(file, "{value}").unwrap();
    }
    drop(file);

    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);
    mirror_supervisor_replies(&root, temp.path(), "factory-1", &queue);

    let replies = operator_replies(&queue);
    assert_eq!(replies.len(), 4, "{replies:?}");
    // conversation_history returns newest first (`ORDER BY id DESC`).
    let cmd_reply = &replies[0];
    assert_eq!(cmd_reply.kind, crate::factory::OperatorTurnKind::Answer);
    assert_eq!(cmd_reply.reply_to, Some(cmd_ask));
    assert_eq!(cmd_reply.reply_to_session.as_deref(), Some("factory-prev"));
    assert_eq!(cmd_reply.device_id, "phone-1");

    let term_reply = &replies[1];
    assert_eq!(term_reply.kind, crate::factory::OperatorTurnKind::Answer);
    assert_eq!(term_reply.reply_to, Some(term_ask));
    assert_eq!(term_reply.reply_to_session.as_deref(), Some("factory-prev"));
    assert_eq!(term_reply.device_id, "*");

    assert!(queue.supervisor_answered("factory-prev", term_ask).unwrap());
    assert!(queue.supervisor_answered("factory-prev", cmd_ask).unwrap());
    assert!(
        !queue.supervisor_answered("factory-foreign", foreign_ask).unwrap(),
        "unclaimed foreign-session ask must never be closed"
    );

    // Multi-ask cross-session ordinary reply (FC-12) + repeated retargeted ask
    // resolution (FC-3B): a retargeted unread Commander ask now in `factory-1`
    // (repeated as a newer row in `factory-1`) and an unretargeted terminal ask
    // still in `factory-prev2` are both answered in one ordinary pane reply.
    let (temp2, root2, queue2) = terminal_session(vec![]);
    let agents2 = SqliteAgentStore::open(&root2).unwrap();
    let mut successor2 = agents2.get("supervisor-id").unwrap();
    let machine2 = "mirror-machine-8069-multi";
    let mut prev2 = Agent::new_with_role(
        "prev2-id".into(),
        "prev2-sup".into(),
        AgentRole::Supervisor,
    );
    prev2.machine_id = Some(machine2.into());
    prev2.factory_session = Some("factory-prev2".into());
    prev2.registered_at = base;
    agents2.register(&prev2).unwrap();
    let multi_term = queue2
        .record_terminal_transcript_turn(
            "factory-prev2",
            "pane-prev2",
            "turn-prev2-1",
            "Trim old cache artifacts.",
            base + chrono::Duration::seconds(10),
        )
        .unwrap();
    let multi_cmd_old = queue2
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "prev2-sup",
            "Rotate the webhook secret.",
            Some("factory-prev2"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    agents2.graceful_shutdown(&prev2.id).unwrap();

    successor2.machine_id = Some(machine2.into());
    agents2.update(&successor2).unwrap();
    let successor2 = agents2.get("supervisor-id").unwrap();
    let claimed2 = agents2.claim_supervisor_handoffs(&successor2).unwrap();
    assert_eq!(claimed2.len(), 1);
    agents2
        .mark_supervisor_handoff_queued(&claimed2[0].id, &successor2)
        .unwrap();
    assert_eq!(
        queue2
            .retarget_operator_rows_to_successor(
                "prev2-sup",
                Some("factory-prev2"),
                &successor2.name,
                Some("factory-1"),
            )
            .unwrap(),
        vec![multi_cmd_old]
    );
    let multi_cmd_new = queue2
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            &successor2.name,
            "Rotate the webhook secret.",
            Some("factory-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();

    let path2 = temp2
        .path()
        .join("account/sessions/2026/10/10/rollout-2026-10-10T12-00-00-terminal.jsonl");
    let multi_msg =
        "Trimmed old cache artifacts and rotated the webhook secret on staging.";
    let multi_at = Utc::now() + chrono::Duration::seconds(2);
    // Also exercise the explicit-reply mirror_supervisor_turn reconciliation path
    // with a second cross-session terminal ask.
    let explicit_term = queue2
        .record_terminal_transcript_turn(
            "factory-prev2",
            "pane-prev2",
            "turn-prev2-2",
            "Check nightly digest logs.",
            base + chrono::Duration::seconds(20),
        )
        .unwrap();
    let _ = explicit_term;

    let mut file2 = std::fs::OpenOptions::new().append(true).open(&path2).unwrap();
    for value in codex_turn_at(
        "ans-multi",
        "[cas #90 agent-authored] handoff multi",
        multi_msg,
        multi_at,
    ) {
        writeln!(file2, "{value}").unwrap();
    }
    drop(file2);
    mirror_supervisor_replies(&root2, temp2.path(), "factory-1", &queue2);
    let replies2 = operator_replies(&queue2);
    assert_eq!(replies2.len(), 1, "{replies2:?}");
    assert_eq!(replies2[0].kind, crate::factory::OperatorTurnKind::Answer);
    assert_eq!(replies2[0].reply_to, Some(multi_cmd_new));
    assert_eq!(replies2[0].reply_to_session, None);
    assert!(replies2[0].answered_ids.contains(&multi_term), "{:?}", replies2[0]);
    assert!(replies2[0].answered_ids.contains(&multi_cmd_old), "{:?}", replies2[0]);
    assert!(queue2.supervisor_answered("factory-1", multi_cmd_new).unwrap());
    assert!(queue2.supervisor_answered("factory-1", multi_cmd_old).unwrap());
    assert!(
        queue2.supervisor_answered("factory-prev2", multi_term).unwrap(),
        "secondary cross-session ask in answered_ids must satisfy supervisor_answered"
    );
    assert!(!queue2.supervisor_answered("factory-other", multi_term).unwrap());

    // Explicit-reply reconciliation path: mirror_supervisor_turn must also record
    // secondary cross-session asks in commander_explicit_answers when primary is local.
    let explicit_payload = serde_json::json!({
        "schema_version": 2,
        "reply_to": multi_cmd_new,
        "answered_ids": [explicit_term],
        "message": "Explicit multi-session answer.",
        "summary": "Explicit multi-session answer.",
        "device_id": "phone-1",
        "kind": "answer"
    })
    .to_string();
    let explicit_at = Utc::now();
    queue2
        .enqueue_with_session("supervisor", "operator", &explicit_payload, "factory-1")
        .unwrap();
    assert!(
        queue2
            .mirror_supervisor_turn(
                "factory-1",
                "turn-explicit-multi",
                explicit_at - chrono::Duration::seconds(1),
                explicit_at + chrono::Duration::seconds(2),
                &explicit_payload,
                "Explicit multi-session answer.",
                "phone-1",
                "answer",
                &[],
            )
            .unwrap()
            .is_none()
    );
    assert!(
        queue2.supervisor_answered("factory-prev2", explicit_term).unwrap(),
        "commander_explicit_answers must link secondary cross-session asks"
    );
    assert!(!queue2.supervisor_answered("factory-other", explicit_term).unwrap());
}
