//! cas-f265: real reminder dispatcher -> queue -> supervisor PTY and alarms.
use super::super::test_mcp_hooks::test_hooks;
use super::super::supervisor_single_turn_tests::{fixture, fixture_child, teams_messages, typed_once};
use super::*;

pub fn child(test: &str) -> bool {
    fixture_child(&format!(
        "{}::{test}",
        module_path!().split_once("::").unwrap().1
    ))
}

#[tokio::test(flavor = "current_thread")]
pub async fn epic_split_decided_reminder_survives_late_registration_cas_ae81() {
    if !child("epic_split_decided_reminder_survives_late_registration_cas_ae81") { return }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = fixture().await;
    let cas = daemon.app.cas_dir().to_path_buf();
    let now = chrono::Utc::now();
    cas_store::insert_epic_split(&cas, &cas_store::EpicSplit {
        id: "split-decided".into(), epic_id: "cas-e".into(), local_agent_id: "single-sup".into(),
        peer_agent_id: "peer".into(), peer_name: "peer".into(), peer_machine: "other-host".into(),
        direction: cas_store::SplitDirection::Outgoing, mine: vec![], theirs: vec!["cas-child".into()],
        state: cas_store::SplitState::Accepted, reason: None, message_id: None,
        expires_at: now + chrono::Duration::minutes(30), created_at: now, decided_at: Some(now),
        decided_by: Some("peer".into()), cleanup_pending: false, expiry_notice_pending: false,
    }).unwrap();
    let reminders = crate::store::open_reminder_store(&cas).unwrap();
    for id in ["split-other", "split-decided"] {
        reminders.create_with_scope("single-sup", None, "continue split work",
            cas_store::ReminderTriggerType::Event, None, Some("epic_split_decided"),
            Some(&serde_json::json!({"split_id": id})), 0, Some(&daemon.session_name),
            None, false, None).unwrap();
    }
    daemon.process_reminders(&[]);
    daemon.process_reminders(&[]);
    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(reminders.list_pending("single-sup").unwrap().len(), 1);
    let event = fired[0].fired_event.as_ref().unwrap();
    assert_eq!(event["data"]["split_id"], "split-decided");
    assert_eq!(event["data"]["state"], "accepted");
    let rows = open_prompt_queue_store(&cas).unwrap().peek_all(20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
}

pub fn dispatch(daemon: &mut FactoryDaemon, ci: bool, takeover: bool) -> (i64, String) {
    let cas = daemon.app.cas_dir().to_path_buf();
    let reminders = crate::store::open_reminder_store(&cas).unwrap();
    let owner = if takeover { "old-sup" } else { "single-sup" };
    if takeover {
        let mut old = cas_types::Agent::new_with_role(
            owner.into(),
            "retired-supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        old.factory_session = Some("old-factory".into());
        old.status = cas_types::AgentStatus::Shutdown;
        open_agent_store(&cas).unwrap().register(&old).unwrap();
    }
    let session = if takeover {
        "old-factory"
    } else {
        &daemon.session_name
    };
    let filter =
        serde_json::json!({"sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "workflow": "CI"});
    reminders
        .create_with_scope(
            owner,
            None,
            "Review the completed CI result.",
            if ci {
                cas_store::ReminderTriggerType::Event
            } else {
                cas_store::ReminderTriggerType::Time
            },
            (!ci).then(|| chrono::Utc::now() - chrono::Duration::seconds(1)),
            ci.then_some("ci_completed"),
            ci.then_some(&filter),
            0,
            Some(session),
            None,
            ci || takeover,
            None,
        )
        .unwrap();
    if ci {
        let reminder = reminders.list_pending(owner).unwrap().pop().unwrap();
        let run = serde_json::from_value(serde_json::json!({"id": 42, "name": "CI", "head_branch": "factory/test",
            "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "html_url": "https://github.test/runs/42",
            "status": "completed", "conclusion": "success", "event": "push"})).unwrap();
        daemon
            .pending_ci_wakes
            .push(super::super::ci_watch::CiWake {
                reminder,
                condition: super::super::ci_watch::parse_ci_completed(&filter).unwrap(),
                runs: vec![run],
            });
    }
    daemon.process_reminders(&[]);
    daemon.process_reminders(&[]);
    let queue = open_prompt_queue_store(&cas).unwrap();
    let rows = queue.peek_all(20).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "one durable fired edge, no redispatch: {rows:?}"
    );
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(rows[0].target, daemon.app.supervisor_name());
    assert_eq!(
        rows[0].source, rows[0].target,
        "self identity survives takeover"
    );
    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(
        fired[0].owner_id, owner,
        "retain original durable provenance"
    );
    (rows[0].id, rows[0].prompt.clone())
}

/// Age a transport-delivered row past the unread and stall thresholds.
fn age_delivered(daemon: &FactoryDaemon, queue: &dyn cas_store::PromptQueueStore, id: i64) {
    queue.mark_transport_delivered(id).unwrap();
    let ago = |secs| (chrono::Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339();
    rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db"))
        .unwrap()
        .execute(
            "UPDATE prompt_queue SET created_at=?1, transport_delivered_at=?2 WHERE id=?3",
            rusqlite::params![ago(2100), ago(1800), id],
        )
        .unwrap();
}

/// Give the fixture's idle Claude supervisor a real transcript whose last turn ran one tool call
/// to completion and ended. Claude Code replays the call's `tool_use` in an `api-request-blob`
/// record after its `tool_result`; the transcript has been quiet for ten minutes, as an idle
/// pane's is.
fn idle_transcript_replaying_a_finished_call(root: &tempfile::TempDir, daemon: &FactoryDaemon) {
    let call = r#"{"type":"tool_use","id":"toolu_3866","name":"Bash","input":{"command":"gh run view 42"}}"#;
    write_supervisor_transcript(root, daemon, &[
        format!(r#"{{"type":"assistant","timestamp":"2026-10-19T22:39:34Z","message":{{"role":"assistant","content":[{call}],"stop_reason":"tool_use"}}}}"#),
        r#"{"type":"user","timestamp":"2026-10-19T22:39:35Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_3866","content":"completed"}]}}"#.to_string(),
        format!(r#"{{"type":"api-request-blob","hash":"h","sessionId":"single-sup","message":{{"role":"assistant","content":[{call}]}}}}"#),
        r#"{"type":"assistant","timestamp":"2026-10-19T22:41:28Z","message":{"role":"assistant","content":[{"type":"text","text":"Waiting on the merge queue."}],"stop_reason":"end_turn"}}"#.to_string(),
    ]);
}

/// Register the fixture's Claude supervisor Active with `lines` as the
/// transcript the wake read consults, quiet for ten minutes.
fn write_supervisor_transcript(root: &tempfile::TempDir, daemon: &FactoryDaemon, lines: &[String]) {
    write_agent_transcript(root.path(), daemon.app.cas_dir(), "single-sup", lines);
}

/// Register agent `id` Active with `lines` as the Claude transcript the wake
/// read consults, quiet for ten minutes.
pub fn write_agent_transcript(
    root: &std::path::Path,
    cas: &std::path::Path,
    id: &str,
    lines: &[String],
) -> std::path::PathBuf {
    let agents = open_agent_store(cas).unwrap();
    let mut agent = agents.get(id).unwrap();
    let clone = root.to_str().unwrap().to_string();
    agent.metadata.insert("clone_path".into(), clone.clone());
    // A live Claude agent stays registered Active between turns; the wake
    // read only consults the transcript of an Active (or Stale) registration.
    agent.status = cas_types::AgentStatus::Active;
    agents.register(&agent).unwrap();
    let slug = crate::factory_context_reset::claude_project_slug(&clone);
    let dir = dirs::home_dir().unwrap().join(".claude/projects").join(slug);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{id}.jsonl"));
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
        .unwrap();
    // The wake gate reads this file, not an unknown transcript.
    let registered = agents.get(id).unwrap();
    assert_eq!(
        cas_observe::transcripts::worker_transcript_path_for_agent(cas, &registered),
        Some(path.clone()),
        "{registered:?}"
    );
    path
}

/// An idle Claude supervisor is woken by a fired `ci_completed` reminder or a `supervisor_stalled`
/// relay although its transcript replays a finished tool call. Before the fix the replay read as
/// "recipient has a tool call in flight" and the gate declined both kinds for 12.6 h.
async fn idle_supervisor_with_replayed_call_wakes(stalled: bool) {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    idle_transcript_replaying_a_finished_call(&root, &daemon);
    let needle = if stalled {
        let body = crate::prompt_revalidation::attach_blocker_envelope(
            "<worker-attention kind=\"supervisor_stalled\" worker=\"supervisor\" notification_id=\"21387\">\n\
             Supervisor actionable-idle for 10m. Merge cas-675a.\n\
             Run `factory action=worker_status` and reassign or recover the worker as needed.\n\
             </worker-attention>",
            "ready work",
            None,
        );
        open_prompt_queue_store(daemon.app.cas_dir())
            .unwrap()
            .enqueue_idempotent(
                "lifecycle-wake:worker-attention:21387",
                daemon.app.supervisor_name(),
                &body,
                Some(&daemon.session_name),
                Some("supervisor_stalled: supervisor"),
                None,
                "worker-attention:21387",
                Some(&cas_store::QueueOrigin::Daemon),
            )
            .unwrap();
        body
    } else {
        format!("(msg {})", dispatch(&mut daemon, true, false).0)
    };
    if stalled {
        let cas = daemon.app.cas_dir().to_path_buf();
        let hold = cas.join(cas_store::project_hold::STATE_FILE);
        std::fs::create_dir_all(hold.parent().unwrap()).unwrap();
        std::fs::write(&hold, r#"{"active":{"reason":"Review plan","operator":"fixture","set_at":"2026-11-03T14:00:00Z"},"history":[]}"#).unwrap();
        daemon.process_prompt_queue().await.unwrap();
        super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "a hold cannot submit a model turn");
        assert!(teams_messages(&daemon).is_empty(), "no native inbox copy while held");
        let queue = open_prompt_queue_store(&cas).unwrap();
        let held = queue.peek_all(10).unwrap();
        assert_eq!(held.len(), 1);
        assert!(queue.recipient_receipt(held[0].id, daemon.app.supervisor_name()).unwrap().is_none());
        std::fs::remove_file(hold).unwrap();
        // Release the fixture's scheduled retry without a wall-clock sleep.
        rusqlite::Connection::open(cas.join("cas.db")).unwrap()
            .execute("UPDATE prompt_queue SET next_attempt_at=NULL WHERE id=?", [held[0].id]).unwrap();
    }
    daemon.process_prompt_queue().await.unwrap();
    typed_once(&root, &mut daemon, &needle).await;
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3866_idle_claude_supervisor_wakes_for_ci_reminder_past_replayed_tool_call() {
    if child("cas_3866_idle_claude_supervisor_wakes_for_ci_reminder_past_replayed_tool_call") {
        idle_supervisor_with_replayed_call_wakes(false).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3866_idle_claude_supervisor_wakes_for_stalled_relay_past_replayed_tool_call() {
    if child("cas_3866_idle_claude_supervisor_wakes_for_stalled_relay_past_replayed_tool_call") {
        idle_supervisor_with_replayed_call_wakes(true).await;
    }
}

/// agy records the final input and reply in this real transcript in the same second.
#[tokio::test(flavor = "current_thread")]
pub async fn agy_idle_ci_wake_after_same_second_reply() {
    if !child("agy_idle_ci_wake_after_same_second_reply") { return; }
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = super::super::supervisor_single_turn_tests::fixture_for(cas_mux::SupervisorCli::Agy).await;
    let agents = open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = agents.get("single-sup").unwrap();
    agent.status = cas_types::AgentStatus::Active;
    agent.metadata.insert("supervisor_cli".into(), "agy".into());
    agent.cc_session_id = Some("agy-sup".into());
    agents.register(&agent).unwrap();
    let state = env.home().join(".gemini/antigravity-cli");
    let logs = state.join("brain/conv-3006/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("transcript.jsonl"), include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"), "/../../cas-cli/tests/fixtures/agy-commander-transcript.jsonl"
    ))).unwrap();
    cas_pty::record_agy_conversation_in(&state, "agy-sup", "conv-3006").unwrap();
    let (id, _) = dispatch(&mut daemon, true, false);
    daemon.pane_silent_since.insert(agent.name, Instant::now());
    daemon.process_prompt_queue().await.unwrap();
    super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    let report = open_prompt_queue_store(daemon.app.cas_dir()).unwrap().message_delivery_report(id).unwrap().unwrap();
    assert!(report.delivered_at.is_some(), "{report:?}");
    typed_once(&root, &mut daemon, "Review the completed CI result.").await;
}

/// cas-c0d0 (GH #1246): an idle Claude supervisor with a running background
/// task keeps repainting, so its pane is never 2 s silent. In the live cas-ca26 probe its
/// own fired reminder sat gated 98.5 s until an unrelated turn started. With
/// the transcript showing the turn ended, the first pass must type it once.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_c0d0_repainting_idle_supervisor_wakes_once_for_its_own_reminder() {
    if !child("cas_c0d0_repainting_idle_supervisor_wakes_once_for_its_own_reminder") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    idle_transcript_replaying_a_finished_call(&root, &daemon);
    let (id, _) = dispatch(&mut daemon, false, false);
    let name = daemon.app.supervisor_name().to_string();
    daemon.pane_silent_since.insert(name.clone(), Instant::now());
    daemon.process_prompt_queue().await.unwrap();
    daemon.pane_silent_since.insert(name, Instant::now());
    let typed = typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap(), typed, "no second injection");
}

/// The bypass needs a turn end actually seen after the last turn start. A tail with no turn record
/// (a turn longer than the 256 KiB read window) or one still mid-turn keeps a repainting pane's
/// reminder held.
async fn reminder_held_without_turn_end(lines: &[String]) {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    write_supervisor_transcript(&root, &daemon, lines);
    let (id, _) = dispatch(&mut daemon, false, false);
    let name = daemon.app.supervisor_name().to_string();
    for _ in 0..2 {
        daemon.pane_silent_since.insert(name.clone(), Instant::now());
        daemon.process_prompt_queue().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    daemon.process_prompt_queue().await.unwrap();
    let report = open_prompt_queue_store(daemon.app.cas_dir()).unwrap().message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Gated, "{report:?}");
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "nothing typed into a working supervisor");
    assert!(teams_messages(&daemon).is_empty());
}

fn finished_call_lines() -> Vec<String> {
    vec![
        r#"{"type":"assistant","timestamp":"2026-10-19T22:39:34Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_e6d7","name":"Bash","input":{"command":"cargo check"}}],"stop_reason":"tool_use"}}"#.to_string(),
        r#"{"type":"user","timestamp":"2026-10-19T22:39:35Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_e6d7","content":"ok"}]}}"#.to_string(),
    ]
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_e6d7_tail_without_turn_record_keeps_self_reminder_held() {
    if child("cas_e6d7_tail_without_turn_record_keeps_self_reminder_held") {
        reminder_held_without_turn_end(&finished_call_lines()).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_e6d7_mid_turn_busy_supervisor_keeps_self_reminder_held() {
    if child("cas_e6d7_mid_turn_busy_supervisor_keeps_self_reminder_held") {
        let mut lines = vec![r#"{"type":"user","timestamp":"2026-10-19T22:39:30Z","message":{"role":"user","content":"Merge cas-675a."}}"#.to_string()];
        lines.extend(finished_call_lines());
        reminder_held_without_turn_end(&lines).await;
    }
}

/// Also when the reminder's owner is a replaced supervisor (takeover).
async fn busy_self_reminder_is_never_abandoned(takeover: bool) {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let (id, _) = dispatch(&mut daemon, true, takeover);
    let name = daemon.app.supervisor_name().to_string();
    daemon.pane_silent_since.insert(name.clone(), Instant::now());
    daemon.lifecycle_redelivery_counts.insert(id, LIFECYCLE_MAX_RENUDGE_ATTEMPTS);
    daemon.process_prompt_queue().await.unwrap();
    let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_ne!(
        report.stage,
        cas_store::DeliveryStage::Abandoned,
        "takeover={takeover}: a self reminder is not a failed inter-agent relay: {report:?}"
    );
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none(), "retain reminder for next turn");
    assert!(report.confirmed_at.is_none());
    assert!(teams_messages(&daemon).is_empty());
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    assert_eq!(queue.peek_all(20).unwrap().len(), 1, "no abandon/escalation notice");
    // Advance the existing durable park without sleeping for its two minutes.
    rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db"))
        .unwrap()
        .execute("UPDATE prompt_queue SET next_attempt_at=NULL WHERE id=?", [id])
        .unwrap();
    daemon.pane_silent_since.insert(name, Instant::now() - Duration::from_secs(600));
    daemon.process_prompt_queue().await.unwrap();
    typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_f265_busy_self_reminder_never_becomes_an_abandoned_relay() {
    if child("cas_f265_busy_self_reminder_never_becomes_an_abandoned_relay") {
        busy_self_reminder_is_never_abandoned(false).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_f265_replaced_owner_self_reminder_never_becomes_an_abandoned_relay() {
    if child("cas_f265_replaced_owner_self_reminder_never_becomes_an_abandoned_relay") {
        busy_self_reminder_is_never_abandoned(true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_f265_delegated_reminder_retains_sender_and_failure_accounting() {
    if !child("cas_f265_delegated_reminder_retains_sender_and_failure_accounting") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = fixture().await;
    let mut owner = cas_types::Agent::new("other-id".into(), "another-agent".into());
    owner.factory_session = Some(daemon.session_name.clone());
    open_agent_store(daemon.app.cas_dir())
        .unwrap()
        .register(&owner)
        .unwrap();
    daemon.app.refresh_data().unwrap();
    crate::store::open_reminder_store(daemon.app.cas_dir())
        .unwrap()
        .create_with_scope(
            &owner.id,
            Some("single-sup"),
            "Review a delegated decision",
            cas_store::ReminderTriggerType::Time,
            Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
            None,
            None,
            0,
            Some(&daemon.session_name),
            None,
            false,
            None,
        )
        .unwrap();
    daemon.process_reminders(&[]);
    let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let rows = queue.peek_all(20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].source, "another-agent");
    assert_ne!(rows[0].source, rows[0].target);
    daemon
        .pane_silent_since
        .insert(daemon.app.supervisor_name().to_string(), Instant::now());
    daemon
        .lifecycle_redelivery_counts
        .insert(rows[0].id, LIFECYCLE_MAX_RENUDGE_ATTEMPTS);
    daemon.process_prompt_queue().await.unwrap();
    let report = queue.message_delivery_report(rows[0].id).unwrap().unwrap();
    assert_ne!(report.stage, cas_store::DeliveryStage::Abandoned, "{report:?}");
    let detail = report.pending_detail.unwrap();
    assert!(detail.contains(&format!("notification_id={}", rows[0].id)), "{detail}");

    assert!(queue.poll_unseen_for_recipient(&rows[0].target, Some(&daemon.session_name), 20)
        .unwrap().iter().any(|row| row.id == rows[0].id));
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_f265_cross_session_self_reminder_has_no_unread_or_stall_alarm() {
    if !child("cas_f265_cross_session_self_reminder_has_no_unread_or_stall_alarm") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = fixture().await;
    let (id, _) = dispatch(&mut daemon, true, true);
    let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    age_delivered(&daemon, queue.as_ref(), id);
    daemon.enqueue_delivery_stalled_bounces(queue.as_ref());
    daemon.relay_idle_unacked_messages(queue.as_ref());
    let notices: Vec<_> = queue
        .peek_all(100)
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.source == "delivery-watchdog"
                || row.prompt.contains("supervisor_unread")
                || row.prompt.starts_with("UNDELIVERED:")
        })
        .collect();
    assert!(
        notices.is_empty(),
        "semantic self-reminder takeover must not raise alarms: {notices:?}"
    );
    assert!(
        queue
            .message_delivery_report(id)
            .unwrap()
            .unwrap()
            .confirmed_at
            .is_none()
    );
    let mut sender = cas_types::Agent::new_with_role(
        "other-id".into(),
        "another-agent".into(),
        cas_types::AgentRole::Worker,
    );
    sender.factory_session = Some(daemon.session_name.clone());
    open_agent_store(daemon.app.cas_dir())
        .unwrap()
        .register(&sender)
        .unwrap();
    let other = queue
        .enqueue_with_session(
            "another-agent",
            daemon.app.supervisor_name(),
            "A real unhandled decision",
            &daemon.session_name,
        )
        .unwrap();
    age_delivered(&daemon, queue.as_ref(), other);
    daemon.enqueue_delivery_stalled_bounces(queue.as_ref());
    let real_notices: Vec<_> = queue
        .peek_all(100)
        .unwrap()
        .into_iter()
        .filter(|row| row.source == "delivery-watchdog" || row.prompt.contains("supervisor_unread"))
        .collect();
    assert!(
        !real_notices.is_empty(),
        "the same watchdog scan must still flag genuinely unread inter-agent mail"
    );
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_f265_reminder_keeps_every_pane_veto_and_requires_known_recipient() {
    if !child("cas_f265_reminder_keeps_every_pane_veto_and_requires_known_recipient") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = fixture().await;
    let (_, body) = dispatch(&mut daemon, true, false);
    let name = daemon.app.supervisor_name();
    let mut data = daemon.app.director_data().clone();
    let agent = data
        .agents
        .iter_mut()
        .find(|agent| agent.name == name)
        .unwrap();
    agent.last_heartbeat = Some(chrono::Utc::now());
    agent.latest_activity = Some(("last checkpoint".into(), chrono::Utc::now()));
    let safe = PaneWakeState {
        composer_dirty: false,
        ready_for_injection: true,
        silent_for: Some(Duration::from_secs(600)),
        tool_call: ToolCallEvidence::Idle,
    };
    let decide = |data: &crate::factory::director::DirectorData, pane, sender| {
        FactoryDaemon::supervisor_wake_decision(
            data,
            name,
            name,
            sender,
            name,
            &body,
            pane,
            chrono::Utc::now(),
        )
    };
    assert!(decide(&data, safe, &WakeSender::Daemon).allowed);
    for pane in [
        PaneWakeState {
            composer_dirty: true,
            ..safe
        },
        PaneWakeState {
            ready_for_injection: false,
            ..safe
        },
        PaneWakeState {
            tool_call: ToolCallEvidence::InFlight,
            ..safe
        },
        PaneWakeState {
            silent_for: Some(Duration::ZERO),
            ..safe
        },
    ] {
        assert!(
            !decide(&data, pane, &WakeSender::Daemon).allowed,
            "{pane:?}"
        );
    }
    assert!(!decide(&data, safe, &WakeSender::Unattributed).allowed);
    data.agents.clear();
    assert!(
        !decide(&data, safe, &WakeSender::Daemon).allowed,
        "missing registry state is not proof of idle"
    );
}
