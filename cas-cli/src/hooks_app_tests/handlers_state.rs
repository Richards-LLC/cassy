//! Hook tests from `crates/cas-hooks/src/handlers/handlers_state.rs` that need the `cas` application.

use crate::hooks::{HookInput, handle_session_end, handle_session_start};
use crate::store::open_agent_store;
use crate::types::{Agent, AgentRole};

/// GH #2519: an older supervisor's receipt was never claimed when the live
/// predecessor exits. The successor's SessionStart leads with the newest exit.
#[test]
fn successor_startup_leads_with_the_newest_supervisor_receipt() {
    let mut env = super::fixtures::home_env();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = open_agent_store(&root).unwrap();
    let machine = Agent::get_or_generate_machine_id();
    for id in ["crashed-id", "ending-id"] {
        let mut ending = Agent::new(id.into(), id.into());
        ending.role = AgentRole::Supervisor;
        ending.machine_id = Some(machine.clone());
        agents.register(&ending).unwrap();
        handle_session_end(&HookInput { session_id: id.into(),
            reason: Some("prompt_input_exit".into()), ..Default::default() }, Some(&root)).unwrap();
    }
    let ends = cas_store::SqliteAgentStore::open(&root).unwrap().recent_session_ends(&machine, 2).unwrap();
    assert_eq!(ends.iter().map(|end| end.agent_id.as_str()).collect::<Vec<_>>(), ["ending-id", "crashed-id"]);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "successor");
    let start = HookInput { session_id: "successor-id".into(), ..Default::default() };
    let output = serde_json::to_value(handle_session_start(&start, Some(&root)).unwrap()).unwrap();
    let context = output.pointer("/hookSpecificOutput/additionalContext").and_then(|v| v.as_str()).unwrap();
    let [newest, earlier] = [&ends[0], &ends[1]].map(|end| {
        let receipt = format!("{}.json", end.id);
        context.find(&receipt).unwrap_or_else(|| panic!("receipt {receipt} missing: {context}"))
    });
    assert!(newest < earlier, "the newest exit must lead: {context}");
    // An over-budget SessionStart compacts the handoff; the older unread
    // receipt's pointer must survive, or that handoff vanishes.
    let compact = crate::supervisor_continuity::compact_startup(context);
    for end in &ends {
        let receipt = format!("{}.json", end.id);
        assert!(compact.contains(&receipt), "compaction dropped {receipt}: {compact}");
    }
}

/// Replay a busy supervisor exiting before it sees phone or Violet mail.
/// A successor may keep its name but starts a new factory session.
#[test]
fn gated_operator_and_violet_messages_survive_supervisor_exit() {
    let mut env = super::fixtures::home_env();
    use cas_store::SurfacingSource;
    for (successor, next_session, source) in [
        ("successor", "new-session", SurfacingSource::ObservedWake),
        ("ending", "new-session", SurfacingSource::HookSurfaced),
        ("ending", "old-session", SurfacingSource::InboxPoll),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = open_agent_store(&root).unwrap();
        let mut ending = Agent::new("ending-id".into(), "ending".into());
        ending.role = AgentRole::Supervisor;
        ending.machine_id = Some(Agent::get_or_generate_machine_id());
        ending.factory_session = Some("old-session".into());
        agents.register(&ending).unwrap();
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let stamp = cas_store::OperatorStamp {
            operator: "Fixture operator".into(), device_id: "phone-1".into(),
            device_label: "Phone".into(), scopes: vec!["message:send".into()], verified: true,
        };
        let phone = queue.enqueue_operator_message("commander:fixture@Phone", "ending",
            "Go", Some("old-session"), None, None, false, None, &stamp).unwrap().id();
        let mut carried = vec![(phone, "Go".to_string())];
        let mut retained = Vec::new();
        for (key, target, session, trusted, seen) in [
            ("named", "ending", "old-session", true, false),
            ("alias", "supervisor", "old-session", true, false),
            ("seen", "supervisor", "old-session", true, true),
            ("foreign", "supervisor", "other-session", true, false),
            ("spoofed", "supervisor", "old-session", false, false),
        ] {
            let body = format!("<cas-violet-activity v=\"1\" channel=\"C_TEST\" kind=\"mention\">\nSlack message {key}: read its original thread.\n</cas-violet-activity>");
            let id = match queue.enqueue_idempotent("violet-activity:C_TEST", target, &body,
                Some(session), None, Some(cas_store::NotificationPriority::High), key,
                trusted.then_some(&cas_store::QueueOrigin::Daemon)).unwrap()
            {
                cas_store::EnqueueIdempotentResult::Created(id)
                | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
            };
            if seen {
                queue.record_recipient_surfaced(id, "ending", cas_store::SurfacingSource::HookSurfaced).unwrap();
            }
            if trusted && session == "old-session" && !seen {
                carried.push((id, body));
            } else { retained.push((id, target.to_string(), session.to_string())); }
        }
        for (id, _) in &carried {
            queue.park_for_busy_recipient(*id, Some("wake_declined_by_policy: no transcript evidence"),
                chrono::Utc::now() + chrono::Duration::hours(24)).unwrap();
            let report = queue.message_delivery_report(*id).unwrap().unwrap();
            assert_eq!(report.stage, cas_store::DeliveryStage::Gated);
        }
        // A busy pane received the transport but never confirmed a turn. An
        // explicit acknowledgement can also leave processed_at unset.
        let acked = queue.enqueue_operator_message("commander:fixture@Phone", "ending", "Already handled.",
            Some("old-session"), None, None, false, None, &stamp).unwrap().id();
        queue.ack(acked).unwrap();
        assert!(queue.queued_prompt(acked).unwrap().unwrap().processed_at.is_none());
        for (text, session, verified) in [("Other session", "other-session", true), ("Unverified", "old-session", false)] {
            let id = queue.enqueue_operator_message("commander:fixture@Phone", "ending", text,
                Some(session), None, None, false, None, &cas_store::OperatorStamp { verified, ..stamp.clone() }).unwrap().id();
            queue.mark_transport_delivered(id).unwrap();
        }
        // cas-1dbd: the operator typed a hold in the pane, and an older pane
        // go is captured last.
        let before = chrono::Utc::now();
        let [ship, meeting] = ["Ship it to production now.", "Schedule the review meeting at 2 PM."].map(|text| {
            let id = queue.enqueue_operator_message("commander:fixture@Phone", "ending", text,
                Some("old-session"), None, None, false, None, &stamp).unwrap().id();
            queue.mark_transport_delivered(id).unwrap();
            (id, text)
        });
        let typed = |turn, text, at| (queue.record_terminal_transcript_turn("old-session", "pane", turn, text, at).unwrap(), text);
        let hold = typed("2", "Hold the release until I confirm.", chrono::Utc::now());
        let stale = typed("1", "Go live with the old build.", before - chrono::Duration::minutes(1));
        // cas-131a: two asks sharing a first line stay two and a two-word ask
        // counts.
        let [orders, refunds, zaprite] = ["For the finance meeting:\nMatch the outstanding orders.",
            "For the finance meeting:\nExport the refund list.", "Reconcile Zaprite"]
            .map(|text| typed(text, text, chrono::Utc::now()));
        // cas-131a: the ending supervisor answered the ship-now in its pane and
        // the refunds with a schema-1 reply that has no kind; its receipt for
        // the hold is not an answer.
        let now = chrono::Utc::now();
        let answer = serde_json::json!({"schema_version": 2, "reply_to": ship.0, "message": "Shipping.",
            "summary": "Shipping.", "device_id": "*", "kind": "answer"});
        let shipping = queue.mirror_supervisor_turn("old-session", "commander-mirror:old-session:ship", now, now,
            &answer.to_string(), "Shipping.", "*", "answer", &[]).unwrap().unwrap();
        for (ask, kind, message) in [(hold.0, Some("receipt"), "Seen."), (refunds.0, None, "Exported.")] {
            let mut reply = serde_json::json!({"schema_version": 1, "reply_to": ask, "message": message,
                "summary": message, "device_id": "*"});
            if let Some(kind) = kind {
                reply["schema_version"] = 2.into();
                reply["kind"] = kind.into();
            }
            queue.record_operator_turn(&cas_store::OperatorTurn { source: "supervisor", target: "operator",
                prompt: &reply.to_string(), factory_session: Some("old-session"), metadata: cas_store::OperatorTurnMetadata {
                    summary: Some(message), origin: Some(&cas_store::QueueOrigin::Daemon), kind,
                    acknowledge_prompt_id: Some(ask), ..Default::default() } }).unwrap();
        }
        // cas-131a: the operator's threaded "Thanks!" to that answer is a bare
        // acknowledgement under its reply envelope, not an ask.
        let attribution = crate::ui::factory::MessageAttribution { device_id: Some("phone-1".into()),
            credential_id: Some("credential-1".into()), device_label: Some("Phone".into()),
            operator_label: Some("fixture".into()), scopes: vec!["message:send".into()],
            operator_verified: true, ..Default::default() };
        let thanks = crate::ops::fleet::enqueue_commander_message(&root, "old-session", "ending", "Thanks!",
            None, false, Some(shipping), &attribution).unwrap().id();
        queue.mark_processed(thanks).unwrap();
        let thanks_text = queue.queued_prompt(thanks).unwrap().unwrap().prompt;
        assert!(thanks_text.starts_with("[CAS reply: "), "{thanks_text}");
        queue.record_recipient_surfaced(thanks, "ending", cas_store::SurfacingSource::ObservedWake).unwrap();
        let action = "Send the signed contract.";
        let seen = queue.enqueue_operator_message("commander:fixture@Phone", "ending", action,
            Some("old-session"), None, None, false, None, &stamp).unwrap().id();
        match source {
            SurfacingSource::ObservedWake => {
                queue.mark_transport_delivered(seen).unwrap();
                queue.record_recipient_surfaced(seen, "ending", source).unwrap();
            }
            SurfacingSource::HookSurfaced => {
                queue.surface_wake_named_for_recipient("ending", Some("old-session"), &[seen]).unwrap();
            }
            _ => {
                queue.poll_named_for_recipient("ending", Some("old-session"), &[seen]).unwrap();
            }
        }
        assert_eq!(queue.recipient_receipt(seen, "ending").unwrap(), Some(source));
        let directions = [(seen, action), (thanks, thanks_text.as_str()), zaprite, refunds, orders, hold, meeting, ship,
            (acked, "Already handled."), (phone, "Go"), stale];
        let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
            source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Which build?"}"#,
            factory_session: Some("old-session"), metadata: cas_store::OperatorTurnMetadata {
                kind: Some("ask"), ..Default::default()
            },
        }).unwrap().id();
        queue.mark_transport_delivered(ask).unwrap();
        crate::store::open_reminder_store(&root).unwrap().create(
            &ending.id, None, "Awaiting build choice", cas_store::ReminderTriggerType::Time,
            Some(now + chrono::Duration::hours(1)), None, Some(&serde_json::json!({"operator_ask": ask})),
            0, Some("old-session")).unwrap();
        handle_session_end(&HookInput { session_id: ending.id.clone(),
            reason: Some("prompt_input_exit".into()), ..Default::default() }, Some(&root)).unwrap();
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", successor);
        env.set("CAS_FACTORY_SESSION", next_session);
        env.set("CAS_HOOK_HARNESS", if successor == "successor" { "codex" } else { "agy" });
        let start = HookInput { session_id: "successor-id".into(), ..Default::default() };
        handle_session_start(&start, Some(&root)).unwrap();
        handle_session_start(&start, Some(&root)).unwrap();
        // The successor reconciles every direction, newest occurrence first.
        // Each ask leads once, oldest first, whitespace collapsed, with its
        // answer status and next step; go and thanks stay id-only directions.
        let handoff: String = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
            "SELECT prompt FROM prompt_queue WHERE source = 'supervisor-handoff' AND target = ?1",
            [successor], |row| row.get(0)).unwrap();
        assert!(handoff.contains("Before acting, read each in the receipt and reconcile"), "{handoff}");
        assert!(handoff.contains("OPEN OPERATOR ASKS (6)"), "{handoff}");
        assert!(!handoff.contains("Already handled.") && !handoff.contains(ship.1), "{handoff}");
        let open = [stale, meeting, hold, orders, zaprite, (seen, action)];
        let asks: Vec<_> = open.map(|(_, text)| text.replace('\n', " ")).iter().enumerate().map(|(index, text)| {
            assert_eq!(handoff.matches(text.as_str()).count(), 1, "{handoff}");
            let at = handoff.find(&format!("{}. \"{text}\" at ", index + 1)).unwrap_or_else(|| panic!("ask {text} missing: {handoff}"));
            handoff[at..].lines().next().unwrap()
        }).collect();
        assert_eq!(handoff.matches(&format!("Commander #{} delivery uncertain", meeting.0)).count(), 1, "{handoff}");
        assert!(asks[1].contains("Do not replay"), "{handoff}");
        assert!(asks[2].contains("no answer recorded"), "{handoff}");
        let compact = crate::supervisor_continuity::compact_startup(&handoff);
        for view in [&handoff, &compact] {
            let line = view.lines().find(|line| line.contains(action)).unwrap();
            assert!(line.contains(&format!("Commander #{seen} received, completion unknown"))
                && line.contains("Do not replay") && !view.contains("do it now"), "{view}");
        }
        // Eleven directions can exceed the startup byte budget. The preview
        // must be a newest-first prefix, and the receipt must contain them all.
        let listed: Vec<_> = handoff.lines().filter_map(|line| {
            line.strip_prefix("- #")?.split_once(" at ")?.0.parse::<i64>().ok()
        }).collect();
        assert!(listed.len() >= 9, "{handoff}");
        assert_eq!(listed, &directions.map(|(id, _)| id)[..listed.len()], "{handoff}");
        if listed.len() < directions.len() {
            assert!(handoff.contains(&format!("- {} additional row(s): see receipt.", directions.len() - listed.len())), "{handoff}");
        }
        let receipt = handoff.lines().find_map(|line| line.strip_prefix("Receipt: ")).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(receipt).unwrap()).unwrap();
        let rows: Vec<_> = receipt["directions"].as_array().unwrap().iter()
            .map(|row| (row["id"].as_i64().unwrap(), row["prompt"].as_str().unwrap())).collect();
        assert_eq!(rows, directions, "{receipt}");
        let asks: Vec<_> = receipt["operator_asks"].as_array().unwrap().iter()
            .map(|ask| (ask["id"].as_i64().unwrap(), ask["status"].as_str().unwrap(), ask["at"].is_string())).collect();
        let history = [stale, ship, meeting, hold, orders, refunds, zaprite, (seen, action)];
        assert_eq!(asks, history.map(|(id, _)| (id, if id == ship.0 || id == refunds.0 { "answered" }
            else if id == meeting.0 { "uncertain" } else if id == seen { "surfaced" } else { "unanswered" }, true)));
        let pending = receipt["pending"].as_array().unwrap();
        let commander: Vec<_> = pending.iter().filter(|row| row["source"] == "commander:fixture@Phone").collect();
        assert_eq!(commander.len(), 2, "{pending:?}");
        assert_eq!(commander[0]["id"], meeting.0);
        assert_eq!(commander[0]["delivery"], "uncertain");
        assert_eq!(commander[0]["operator_device_id"], "phone-1");
        assert_eq!(commander[0]["prompt"], meeting.1);
        assert_eq!(commander[1]["id"], phone);
        assert!(pending.iter().any(|row| row["message"] == "Awaiting build choice"));
        assert_eq!(pending.iter().filter(|row| row["id"] == ask && row["kind"] == "ask").count(), 1);
        let original = queue.queued_prompt(meeting.0).unwrap().unwrap();
        assert!(original.processed_at.is_some() && original.factory_session.as_deref() == Some("old-session"));
        if next_session == "old-session" {
            // A watchdog restart keeps the alias inbox as well as the named inbox.
            let alias = queue.poll_unseen_for_recipient("supervisor", Some(next_session), 100).unwrap();
            carried.retain(|(id, body)| !alias.iter().any(|row| row.id == *id && row.prompt == *body));
            let references = queue.poll_named_for_recipient(successor, Some(next_session), &[meeting.0, seen]).unwrap();
            assert_eq!(references.len(), 2);
            assert!(references.iter().all(|r| r.reference_only && r.prompt.contains("Do not replay")), "{references:?}");
            assert_eq!(queue.recipient_receipt(seen, successor).unwrap(), Some(source));
            assert!(queue.queued_prompt(meeting.0).unwrap().unwrap().acked_at.is_none());
        }
        for (id, body) in &carried {
            let row = queue.queued_prompt(*id).unwrap().unwrap();
            assert_eq!((row.target.as_str(), row.factory_session.as_deref()),
                (successor, Some(next_session)), "row {id} must survive the ended recipient");
            assert_eq!(&row.prompt, body);
            assert!(row.processed_at.is_none(), "retargeting is not delivery");
        }
        for (id, target, session) in retained {
            let row = queue.queued_prompt(id).unwrap().unwrap();
            assert_eq!((row.target, row.factory_session), (target, Some(session)),
                "already-read, foreign-session or unstamped lookalike row {id} must not move");
        }
        let delivered = queue.poll_unseen_for_recipient(successor, Some(next_session), 100).unwrap();
        let recovered = [meeting.0, seen, acked, ship.0];
        assert!(!delivered.iter().any(|row| recovered.contains(&row.id)), "{delivered:?}");
        for (id, body) in &carried {
            assert!(delivered.iter().any(|row| row.id == *id && row.prompt == *body),
                "the successor's normal inbox must surface gated row {id}");
        }
        let again = queue.poll_unseen_for_recipient(successor, Some(next_session), 100).unwrap();
        assert!(!again.iter().any(|row| recovered.contains(&row.id) || carried.iter().any(|(id, _)| *id == row.id)),
            "a repeated succession or drain must never copy/redeliver a carried row");
    }
}

/// cas-8069: end-to-end supervisor restart continuity across hooks — each open
/// ask appears once in the successor digest, closes on an ordinary reply
/// without explicit `reply_to`, preserves no-replay on same-session hops, and
/// keeps the newest ID and timestamp when an older unread row is retargeted.
#[test]
fn cas_8069_successor_digest_carries_open_ask_once_closes_on_ordinary_reply_and_keeps_newest_retarget() {
    let mut env = super::fixtures::home_env();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let machine = Agent::get_or_generate_machine_id();
    let base = chrono::Utc::now() - chrono::Duration::minutes(5);
    let stamp = cas_store::OperatorStamp {
        operator: "Fixture operator".into(),
        device_id: "phone-1".into(),
        device_label: "Phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };

    let mut s1 = Agent::new("s1-id".into(), "sup-one".into());
    s1.role = AgentRole::Supervisor;
    s1.machine_id = Some(machine.clone());
    s1.factory_session = Some("sess-1".into());
    s1.registered_at = base;
    agents.register(&s1).unwrap();

    let old_cmd_text = "Audit the webhook retries.";
    let old_cmd = queue
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "sup-one",
            old_cmd_text,
            Some("sess-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let old_cmd_at = (base + chrono::Duration::seconds(10)).to_rfc3339();
    let term_text = "Export the refund list.";
    let term_at = base + chrono::Duration::seconds(20);
    let term_ask = queue
        .record_terminal_transcript_turn("sess-1", "pane-1", "turn-1", term_text, term_at)
        .unwrap();
    let unc_text = "Hold the hotfix deploy.";
    let unc_cmd = queue
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "sup-one",
            unc_text,
            Some("sess-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(unc_cmd).unwrap();
    let unc_at = (base + chrono::Duration::seconds(30)).to_rfc3339();
    {
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            rusqlite::params![old_cmd_at, old_cmd],
        )
        .unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            rusqlite::params![unc_at, unc_cmd],
        )
        .unwrap();
    }

    handle_session_end(
        &HookInput {
            session_id: s1.id.clone(),
            reason: Some("prompt_input_exit".into()),
            ..Default::default()
        },
        Some(&root),
    )
    .unwrap();

    // S2 starts in a fresh factory session and claims S1's handoff.
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "sup-two");
    env.set("CAS_FACTORY_SESSION", "sess-2");
    env.set("CAS_HOOK_HARNESS", "agy");
    handle_session_start(
        &HookInput {
            session_id: "s2-id".into(),
            ..Default::default()
        },
        Some(&root),
    )
    .unwrap();

    let s2_handoff: String = rusqlite::Connection::open(root.join("cas.db"))
        .unwrap()
        .query_row(
            "SELECT prompt FROM prompt_queue WHERE source = 'supervisor-handoff' AND target = 'sup-two'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(s2_handoff.contains("OPEN OPERATOR ASKS (3)"), "{s2_handoff}");
    for text in [old_cmd_text, term_text, unc_text] {
        assert_eq!(
            s2_handoff.matches(text).count(),
            1,
            "each open ask must appear exactly once in S2 digest: {s2_handoff}"
        );
    }

    // Operator repeats the unread Commander ask in S2 (newer ID & timestamp) while
    // `old_cmd` was already retargeted into `sess-2`.
    let new_cmd = queue
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "sup-two",
            old_cmd_text,
            Some("sess-2"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let new_cmd_at = queue.queued_prompt(new_cmd).unwrap().unwrap().created_at.to_rfc3339();

    // Negative control: unrelated reply leaves all asks open; then an ordinary
    // reply without explicit `reply_to` closes only `term_ask`.
    for (summary, message) in [
        ("Worker update", "Worker check passed on cas-9999."),
        ("Refund list done", "Exported the refund list to refunds.csv."),
    ] {
        let reply = serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": summary,
            "message": message,
        });
        queue
            .record_operator_turn(&cas_store::OperatorTurn {
                source: "supervisor",
                target: "operator",
                prompt: &reply.to_string(),
                factory_session: Some("sess-2"),
                metadata: cas_store::OperatorTurnMetadata {
                    summary: Some(summary),
                    origin: Some(&cas_store::QueueOrigin::Daemon),
                    kind: Some("status"),
                    ..Default::default()
                },
            })
            .unwrap();
    }

    handle_session_end(
        &HookInput {
            session_id: "s2-id".into(),
            reason: Some("prompt_input_exit".into()),
            ..Default::default()
        },
        Some(&root),
    )
    .unwrap();

    // S3 starts in a fresh session and claims S2's handoff.
    env.set("CAS_AGENT_NAME", "sup-three");
    env.set("CAS_FACTORY_SESSION", "sess-3");
    handle_session_start(
        &HookInput {
            session_id: "s3-id".into(),
            ..Default::default()
        },
        Some(&root),
    )
    .unwrap();

    let s3_handoff: String = rusqlite::Connection::open(root.join("cas.db"))
        .unwrap()
        .query_row(
            "SELECT prompt FROM prompt_queue WHERE source = 'supervisor-handoff' AND target = 'sup-three'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(s3_handoff.contains("OPEN OPERATOR ASKS (2)"), "{s3_handoff}");
    assert!(
        !s3_handoff.contains(term_text),
        "ordinary successor reply without reply_to must close inherited ask: {s3_handoff}"
    );
    assert_eq!(s3_handoff.matches(unc_text).count(), 1, "{s3_handoff}");
    assert_eq!(s3_handoff.matches(old_cmd_text).count(), 1, "{s3_handoff}");
    assert!(s3_handoff.contains(&format!("Commander #{unc_cmd} delivery uncertain")) && s3_handoff.contains("Do not replay"), "{s3_handoff}");

    let receipt_path = s3_handoff
        .lines()
        .find_map(|line| line.strip_prefix("Receipt: "))
        .unwrap();
    let receipt: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(receipt_path).unwrap()).unwrap();
    let asks = receipt["operator_asks"].as_array().unwrap();
    assert_eq!(asks.len(), 3, "{asks:?}");
    assert_eq!(asks[0]["id"], term_ask);
    assert_eq!(asks[0]["status"], "answered");
    assert_eq!(asks[0]["at"], term_at.to_rfc3339());
    assert_eq!(asks[1]["id"], unc_cmd);
    assert_eq!(asks[1]["status"], "uncertain");
    assert_eq!(asks[1]["at"], unc_at);
    // Retained newest ID & timestamp after older retargeting, ordered last by original time.
    assert_eq!(asks[2]["id"], new_cmd);
    assert_eq!(asks[2]["status"], "unanswered");
    assert_eq!(asks[2]["at"], new_cmd_at);

    // FC-4 + Codex cap sibling: threaded `[CAS reply: ...]` pending Commander ask
    // deduplicated by a newer plain ask renders once in OPEN OPERATOR ASKS, and
    // skipped Commander pending rows must not exhaust Codex's 2-row cap and hide
    // reminders or earlier receipt pointers.
    let dir2 = tempfile::TempDir::new().unwrap();
    let root2 = dir2.path().join(".cas");
    std::fs::create_dir_all(&root2).unwrap();
    use cas_store::{AgentStore as _, PromptQueueStore as _, ReminderStore as _};
    let agents2 = cas_store::SqliteAgentStore::open(&root2).unwrap();
    agents2.init().unwrap();
    let queue2 = cas_store::SqlitePromptQueueStore::open(&root2).unwrap();
    queue2.init().unwrap();
    let reminders2 = cas_store::SqliteReminderStore::open(&root2).unwrap();
    reminders2.init().unwrap();

    let mut c0 = Agent::new_with_role("c0-id".into(), "codex-zero".into(), AgentRole::Supervisor);
    c0.machine_id = Some(machine.clone());
    c0.factory_session = Some("codex-0".into());
    c0.registered_at = base - chrono::Duration::minutes(2);
    agents2.register(&c0).unwrap();
    handle_session_end(
        &HookInput {
            session_id: c0.id.clone(),
            reason: Some("prompt_input_exit".into()),
            ..Default::default()
        },
        Some(&root2),
    )
    .unwrap();

    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", "codex-one");
    env.set("CAS_FACTORY_SESSION", "codex-1");
    env.set("CAS_HOOK_HARNESS", "codex");
    handle_session_start(
        &HookInput {
            session_id: "c1-id".into(),
            ..Default::default()
        },
        Some(&root2),
    )
    .unwrap();

    let hotfix_text = "Deploy the hotfix.";
    let threaded_attr = serde_json::json!({
        "in_reply_to": 5,
        "reply_text": hotfix_text,
    });
    let _threaded_old = queue2
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "codex-one",
            &format!("[CAS reply: explicitly acknowledges notification_id=5]\n{hotfix_text}"),
            Some("codex-1"),
            None,
            None,
            false,
            Some(&threaded_attr),
            &stamp,
        )
        .unwrap()
        .id();
    let _plain_new = queue2
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "codex-one",
            hotfix_text,
            Some("codex-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let second_cmd_text = "Sync the metrics snapshot.";
    let _second_cmd = queue2
        .enqueue_operator_message(
            "commander:fixture@Phone",
            "codex-one",
            second_cmd_text,
            Some("codex-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    reminders2
        .create(
            "c1-id",
            None,
            "Check canary error budget",
            cas_store::ReminderTriggerType::Time,
            Some(chrono::Utc::now() + chrono::Duration::minutes(10)),
            None,
            None,
            3600,
            Some("codex-1"),
        )
        .unwrap();

    handle_session_end(
        &HookInput {
            session_id: "c1-id".into(),
            reason: Some("prompt_input_exit".into()),
            ..Default::default()
        },
        Some(&root2),
    )
    .unwrap();

    env.set("CAS_AGENT_NAME", "codex-two");
    env.set("CAS_FACTORY_SESSION", "codex-2");
    env.set("CAS_HOOK_HARNESS", "codex");
    handle_session_start(
        &HookInput {
            session_id: "c2-id".into(),
            ..Default::default()
        },
        Some(&root2),
    )
    .unwrap();

    let codex_handoff: String = rusqlite::Connection::open(root2.join("cas.db"))
        .unwrap()
        .query_row(
            "SELECT prompt FROM prompt_queue WHERE source = 'supervisor-handoff' AND target = 'codex-two'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(codex_handoff.contains("OPEN OPERATOR ASKS (2)"), "{codex_handoff}");
    assert_eq!(
        codex_handoff.matches(hotfix_text).count(),
        1,
        "threaded + plain duplicate pending ask must render once: {codex_handoff}"
    );
    assert!(
        !codex_handoff.contains("[CAS reply:"),
        "suppressed threaded pending ask must not leak into Pending asks and blockers: {codex_handoff}"
    );
    assert!(
        codex_handoff.contains("Check canary error budget"),
        "skipped Commander rows must not exhaust Codex cap and hide reminder: {codex_handoff}"
    );
    assert!(
        codex_handoff.contains("- Earlier receipt: "),
        "skipped Commander rows must not exhaust Codex cap and hide earlier receipt pointer: {codex_handoff}"
    );
}
