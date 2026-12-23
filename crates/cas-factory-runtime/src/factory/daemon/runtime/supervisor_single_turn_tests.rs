//! GH #1231: real queue, Teams tree and PTY input, with a private harness.
use super::test_mcp_hooks::{LifecycleTransition, test_hooks};
use super::super::mcp_hooks::mcp;
use crate::test_env_guard::fake_cas_on_path;
use crate::factory::daemon::FactoryDaemon;
use cas_store::SurfacingSource;
use std::time::{Duration, Instant};

pub fn known_build_hash() -> Option<&'static str> {
    let hash = crate::factory::session::build_hash();
    (hash != "unknown").then_some(hash)
}

// PTY preflight reads ambient PATH. Re-exec with a private harmless cas;
// changing PATH globally would race other tests and depend on the host runtime.
pub fn fixture_child(test: &str) -> bool {
    if std::env::var_os("CAS_SINGLE_TURN_CHILD").is_some() {
        return true;
    }
    let cas = fake_cas_on_path();
    let name = if test.contains("::") {
        test.to_string()
    } else {
        format!("{}::{test}", module_path!().split_once("::").unwrap().1)
    };
    let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env("PATH", cas.path())
        .env("CAS_SINGLE_TURN_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A name that matches no test exits 0, so prove the child ran it.
    crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), &name);
    false
}

pub async fn fixture() -> (tempfile::TempDir, FactoryDaemon) {
    fixture_for(cas_mux::SupervisorCli::Claude).await
}

#[tokio::test(flavor = "current_thread")]
pub async fn automatic_context_reset_preserves_drafts_and_newer_turns() {
    if !fixture_child("automatic_context_reset_preserves_drafts_and_newer_turns") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Claude] {
        let (root, mut daemon) = fixture_for(cli).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let agents = crate::store::open_agent_store(&cas).unwrap();
        let mut agent = agents.get("single-sup").unwrap();
        let native = "019f84af-3121-7950-ba14-b01db2daa152";
        let account = root.path().join("account");
        agent.cc_session_id = Some(native.into());
        agent.metadata.insert("supervisor_cli".into(), cli.backend().name().into());
        agent.metadata.insert("supervisor_account_dir".into(), account.to_string_lossy().into_owned());
        agents.update(&agent).unwrap();
        let transcript = if cli == cas_mux::SupervisorCli::Codex {
            account.join("sessions").join(format!("rollout-{native}.jsonl"))
        } else {
            account.join("projects").join(crate::factory_context_reset::claude_project_slug(&root.path().to_string_lossy())).join(format!("{native}.jsonl"))
        };
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let at = chrono::Utc::now();
        let (idle, busy) = if cli == cas_mux::SupervisorCli::Codex {
            (format!("{}\n{}\n", serde_json::json!({"type":"session_meta","payload":{"id":native,"cwd":root.path()}}),
                serde_json::json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}})),
                format!("{}\n", serde_json::json!({"timestamp":at+chrono::Duration::seconds(1),"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}})))
        } else {
            (format!("{}\n", serde_json::json!({"timestamp":at,"type":"system","subtype":"turn_duration"})),
                format!("{}\n", serde_json::json!({"timestamp":at+chrono::Duration::seconds(1),"type":"user","message":{"role":"user","content":"new work"}})))
        };
        std::fs::write(&transcript, &idle).unwrap();
        let restart = crate::factory_daemon_health::supervisor_restart_path(&cas, &daemon.session_name);
        let pid = daemon.app.mux.pane_process_group_id(&name);
        if cli == cas_mux::SupervisorCli::Codex {
            let installed = daemon.app.installed_supervisor_brief_digest();
            daemon.app.queue_supervisor_brief_reload(&daemon.session_name, installed).unwrap();
            assert!(!restart.exists());
            daemon.app.queue_initial_supervisor_intro();
            daemon.app.queue_supervisor_brief_reload(&daemon.session_name, installed).unwrap();
            assert!(!restart.exists());
            let mut changed = installed;
            changed[0] ^= 1;
            daemon.app.queue_supervisor_brief_reload(&daemon.session_name, changed).unwrap();
            assert!(restart.is_file());
        }
        let draft = b"unsent operator draft";
        daemon.app.mux.get(&name).unwrap().deliver_user_input(draft, cas_mux::UserInputKind::KeyStream).await.unwrap();
        if cli == cas_mux::SupervisorCli::Codex {
            daemon.take_supervisor_restart_request();
            assert!(restart.is_file());
        } else {
            assert_eq!(daemon.deliver_context_reset(&name).await, super::delivery::ContextResetDelivery::NotReady);
        }
        assert_eq!(daemon.app.mux.pane_process_group_id(&name), pid);
        assert!(daemon.app.mux.get(&name).unwrap().is_composer_dirty());
        assert!(!daemon.app.mux.has_pending_injects());
        daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
        std::fs::write(&transcript, format!("{idle}{busy}")).unwrap();
        if cli == cas_mux::SupervisorCli::Codex {
            daemon.take_supervisor_restart_request();
            assert!(restart.is_file());
        } else {
            assert_eq!(daemon.deliver_context_reset(&name).await, super::delivery::ContextResetDelivery::NotReady);
        }
        assert!(!daemon.app.mux.has_pending_injects());
        assert_eq!(daemon.app.mux.pane_process_group_id(&name), pid);
        std::fs::write(&transcript, &idle).unwrap();
        if cli == cas_mux::SupervisorCli::Codex {
            daemon.take_supervisor_restart_request();
            assert!(!restart.exists());
        } else {
            assert!(matches!(daemon.deliver_context_reset(&name).await, super::delivery::ContextResetDelivery::Started(_)));
            settle_injected_writes(&mut daemon).await;
            tokio::time::timeout(Duration::from_secs(10), async {
                while !std::fs::read(root.path().join("input")).unwrap().windows(b"/clear".len()).any(|bytes| bytes == b"/clear") {
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        }
    }
}

/// [`fixture`] with the supervisor launched under `cli`.
pub async fn fixture_for(cli: cas_mux::SupervisorCli) -> (tempfile::TempDir, FactoryDaemon) {
    fixture_with_readiness(cli, true).await
}

pub async fn fixture_with_readiness(cli: cas_mux::SupervisorCli, ready: bool) -> (tempfile::TempDir, FactoryDaemon) {
    let root = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(root.path()).unwrap();
    let mut daemon = super::provisioning_tests::daemon(&cas);
    attach_supervisor_pty(&mut daemon, root.path(), cli, ready).await;
    (root, daemon)
}

/// The same registered, input-ready consumer for queue and director fixtures.
pub async fn attach_supervisor_pty(
    daemon: &mut FactoryDaemon,
    root: &std::path::Path,
    cli: cas_mux::SupervisorCli,
    ready: bool,
) {
    let cas = daemon.app.cas_dir().to_path_buf();
    let name = daemon.app.supervisor_name().to_string();
    let mut agent = cas_types::Agent::new_with_role(
        "single-sup".into(),
        name.clone(),
        cas_types::AgentRole::Supervisor,
    );
    agent.factory_session = Some(daemon.session_name.clone());
    agent.status = cas_types::AgentStatus::Idle;
    crate::store::open_agent_store(&cas)
        .unwrap()
        .register(&agent)
        .unwrap();
    let pty = cas_mux::Pty::spawn(
        &name,
        cas_mux::PtyConfig {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "stty raw -echo; printf ready; exec cat > \"$1\"".into(),
                "fixture".into(),
                root.join("input").to_str().unwrap().into(),
            ],
            cwd: Some(root.into()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        },
    )
    .unwrap();
    let mut pane = cas_mux::Pane::with_pty(
            &name,
            cas_mux::PaneKind::Supervisor,
            pty,
            24,
            80,
            cli,
        )
        .unwrap();
    // This private shell has no harness startup phase to wait through.
    if ready {
        pane.backdate_spawn_for_test(Duration::from_secs(6));
    }
    daemon.app.mux.add_pane(pane);
    daemon.app.set_supervisor_cli_for_test(cli);
    let teams = super::teams::TeamsManager::new(&daemon.session_name);
    teams
        .init_team_config(&[], root, &Default::default(), "single-sup")
        .unwrap();
    daemon.teams = Some(teams);
    let mut banner = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            for pane in daemon.app.mux.panes_mut() {
                banner.extend(pane.drain_output().0);
            }
            if banner.windows(b"ready".len()).any(|bytes| bytes == b"ready")
                && root.join("input").is_file()
                && (!ready || daemon.app.mux.pane_ready_for_injection(&name))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("private supervisor must emit ready and open its input file");
    let bytes = daemon.app.mux.pane_bytes_received(&name).unwrap();
    assert!(bytes > 0);
    daemon.last_pane_output_bytes.insert(name.clone(), bytes);
    daemon
        .pane_silent_since
        .insert(name, Instant::now() - Duration::from_secs(600));
    daemon.app.refresh_data().unwrap();
}

pub fn enqueue(daemon: &FactoryDaemon, source: &str, body: &str, origin: cas_store::QueueOrigin) -> i64 {
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    match queue
        .enqueue_idempotent(source, "supervisor", body, Some(&daemon.session_name), None, None, body, Some(&origin))
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id) => id,
        _ => panic!("fresh event"),
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn candidate_completion_reaches_idle_supervisor_without_another_event_cas_2ba4() {
    if !fixture_child("candidate_completion_reaches_idle_supervisor_without_another_event_cas_2ba4") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    notice_reaches_idle_supervisor("premerge_candidate_ready", 2733).await;
}

/// cas-5a84: a merge_outcome was stored as state, so the idle supervisor read
/// it 47-64 min later, only when an unrelated event woke it.
#[tokio::test(flavor = "current_thread")]
pub async fn merge_outcome_reaches_idle_supervisor_without_another_event_cas_5a84() {
    if !fixture_child("merge_outcome_reaches_idle_supervisor_without_another_event_cas_5a84") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    notice_reaches_idle_supervisor("merge_outcome", 0).await;
}

#[tokio::test(flavor = "current_thread")]
pub async fn named_supervisor_notice_without_a_turn_requests_one_guarded_restart_cas_00c6() {
    if !fixture_child("named_supervisor_notice_without_a_turn_requests_one_guarded_restart_cas_00c6") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon, id) = notice_reaches_idle_supervisor("premerge_candidate_ready", 0).await;
    let cas = daemon.app.cas_dir().to_path_buf();
    let name = daemon.app.supervisor_name().to_string();
    let watched = daemon.normal_delivery_probes.get(&id).expect("a notice to the supervisor by name is watched").clone();
    let agents = crate::store::open_agent_store(&cas).unwrap();
    let mut agent = agents.get("single-sup").unwrap();
    let native = "019f84af-3121-7950-ba14-b01db2da00c6";
    let account = root.path().join("account");
    agent.cc_session_id = Some(native.into());
    agent.metadata.insert("supervisor_account_dir".into(), account.to_string_lossy().into_owned());
    agents.update(&agent).unwrap();
    let transcript = account.join("sessions").join(format!("rollout-{native}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let idle = format!("{}\n{}\n",
        serde_json::json!({"type":"session_meta","payload":{"id":native,"cwd":root.path()}}),
        serde_json::json!({"timestamp":watched.delivered_at_utc - chrono::Duration::minutes(1),"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}));
    let started = serde_json::json!({"timestamp":chrono::Utc::now(),"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}});
    let restart = crate::factory_daemon_health::supervisor_restart_path(&cas, &daemon.session_name);
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let exhausted = super::NormalDeliveryProbe {
        nudges: super::queue_and_events::NORMAL_DELIVERY_MAX_NUDGES,
        next_check_at: Some(Instant::now()),
        ..watched.clone()
    };
    for (body, took_turn) in [(format!("{idle}{started}\n"), true), (idle.clone(), false)] {
        std::fs::write(&transcript, body).unwrap();
        daemon.normal_delivery_probes.insert(id, exhausted.clone());
        daemon.process_prompt_queue().await.unwrap();
        assert_eq!(daemon.normal_delivery_probes.contains_key(&id), !took_turn, "a requested restart keeps its row watched");
        assert_eq!(restart.exists(), !took_turn, "only a supervisor with no turn since delivery is restarted");
    }
    let request: crate::factory_daemon_health::SupervisorRestartRequest =
        serde_json::from_slice(&std::fs::read(&restart).unwrap()).unwrap();
    assert_eq!(request.requester, super::delivery_probe_jobs::SUPERVISOR_RESTART_REQUESTER);
    assert_eq!(queue.message_delivery_report(id).unwrap().unwrap().wake_attempt, cas_store::WakeAttempt::Failed);
    let pid = daemon.app.mux.pane_process_group_id(&name);
    daemon.app.mux.get(&name).unwrap().deliver_user_input(b"unsent operator draft", cas_mux::UserInputKind::KeyStream).await.unwrap();
    // cas-30db (Prowl #597289): the draft defers each restart, never types over
    // it or replaces the pane, and the still-unsettled row asks again, bounded.
    let mut asked = 1;
    loop {
        daemon.take_supervisor_restart_request();
        assert!(!restart.exists());
        assert_eq!(daemon.app.mux.pane_process_group_id(&name), pid);
        assert!(daemon.app.mux.get(&name).unwrap().is_composer_dirty());
        let Some(probe) = daemon.normal_delivery_probes.get_mut(&id) else { break };
        probe.next_check_at = Some(Instant::now());
        daemon.process_prompt_queue().await.unwrap();
        assert!(restart.is_file(), "request {asked} left the row unsettled");
        asked += 1;
    }
    assert_eq!(asked, super::queue_and_events::SUPERVISOR_RESTART_REQUESTS);
    // Before exhaustion, a late turn settles the deferred row with no restart.
    // A cleared draft lets the still-unanswered row's next request through. The
    // launch recipe only has to pass preflight; no replacement is started.
    let bin = tempfile::tempdir().unwrap();
    std::fs::write(bin.path().join("claude"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(bin.path().join("claude"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    env.set("PATH", std::env::join_paths(std::iter::once(bin.path().into()).chain(std::env::split_paths(&path))).unwrap());
    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch { name: name.clone(), cwd: root.path().into(), cas_root: Some(cas.clone()),
        cli: cas_mux::SupervisorCli::Claude, worker_cli: cas_mux::SupervisorCli::Claude, model: None, effort: None, teams: None, gateway_routed: false });
    for recovery in ["late turn", "draft cleared"] {
        std::fs::write(&transcript, &idle).unwrap();
        daemon.normal_delivery_probes.insert(id, exhausted.clone());
        daemon.process_prompt_queue().await.unwrap();
        daemon.take_supervisor_restart_request();
        assert!(daemon.normal_delivery_probes.contains_key(&id) && !restart.exists() && !daemon.absorb_supervisor_restart_exit());
        assert_eq!(daemon.app.mux.pane_process_group_id(&name), pid);
        if recovery == "late turn" {
            std::fs::write(&transcript, format!("{idle}{started}\n")).unwrap();
        } else {
            daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
        }
        daemon.normal_delivery_probes.get_mut(&id).unwrap().next_check_at = Some(Instant::now());
        daemon.process_prompt_queue().await.unwrap();
        assert_eq!(restart.exists(), recovery == "draft cleared", "{recovery}");
        daemon.take_supervisor_restart_request();
        assert_eq!(daemon.absorb_supervisor_restart_exit(), recovery == "draft cleared", "{recovery}");
    }
    // An acknowledgment before the next check, from the state one deferred
    // request leaves, ends the watch without another request.
    std::fs::write(&transcript, &idle).unwrap();
    daemon.normal_delivery_probes.insert(id, super::NormalDeliveryProbe { nudges: exhausted.nudges + 1, ..exhausted.clone() });
    queue.ack(id).unwrap();
    daemon.process_prompt_queue().await.unwrap();
    assert!(!daemon.normal_delivery_probes.contains_key(&id) && !restart.exists());
    assert!(queue.peek_all(20).unwrap().iter().all(|row| !row.prompt.contains("worker_delivery_stalled")));
}

/// The production notice producer, an idle pane and nothing else: the row is
/// typed within the test's 5 s bound.
async fn notice_reaches_idle_supervisor(kind: &str, age_secs: i64) -> (tempfile::TempDir, FactoryDaemon, i64) {
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    daemon.teams = None;
    let cas = daemon.app.cas_dir().to_path_buf();
    let agent = crate::store::open_agent_store(&cas).unwrap().get("single-sup").unwrap();
    crate::supervisor_notices::enqueue(&cas, &crate::supervisor_notices::Recipient::agent(&agent),
        kind, "resume-merge-2108", "overnight-2108").unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let id = queue.peek_all(10).unwrap().into_iter().find(|row| row.summary.as_deref() == Some(kind)).unwrap().id;
    let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
    conn.execute("UPDATE prompt_queue SET created_at=?1 WHERE id=?2", rusqlite::params![
        (chrono::Utc::now() - chrono::Duration::seconds(age_secs)).to_rfc3339(), id,
    ]).unwrap();
    let delivered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.process_prompt_queue().await.unwrap();
            settle_injected_writes(&mut daemon).await;
            if std::fs::read_to_string(root.path().join("input")).unwrap().contains(&format!("(msg {id})")) { break; }
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(delivered.is_ok(), "{:?}", queue.message_delivery_report(id).unwrap());
    let transported: bool = conn.query_row("SELECT transport_delivered_at IS NOT NULL FROM prompt_queue WHERE id=?", [id], |row| row.get(0)).unwrap();
    assert!(transported);
    (root, daemon, id)
}

/// cas-b51b7 replays abundant-mines row 24969: the daemon's own High
/// verification_dispatch_expired relay was parked as a quiet event for 10.6 h
/// because the wake gate did not know its kind. The production producer and an
/// idle pane: the row is typed within the test's 5 s bound.
#[tokio::test(flavor = "current_thread")]
pub async fn expired_verification_dispatch_reaches_idle_supervisor_cas_b51b7() {
    if !fixture_child("expired_verification_dispatch_reaches_idle_supervisor_cas_b51b7") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    let cas = daemon.app.cas_dir().to_path_buf();
    let now = chrono::Utc::now();
    cas_store::create_verification_dispatch(
        &cas, "cas-b51b7", "worker-id", "verifier-id", now - chrono::Duration::minutes(5),
    ).unwrap();
    assert_eq!(super::lifecycle::escalate_expired_verification_dispatches(&cas, now), 1);
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let id = queue.peek_all(10).unwrap().into_iter()
        .find(|row| row.prompt.contains("kind=\"verification_dispatch_expired\"")).unwrap().id;
    let delivered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.process_prompt_queue().await.unwrap();
            settle_injected_writes(&mut daemon).await;
            if std::fs::read_to_string(root.path().join("input")).unwrap().contains(&format!("(msg {id})")) { break; }
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(delivered.is_ok(), "{:?}", queue.message_delivery_report(id).unwrap());
}

pub fn event(daemon: &FactoryDaemon, body: &str) -> i64 {
    enqueue(daemon, "lifecycle-wake:ci-red-run:factory/test:abc", body, cas_store::QueueOrigin::Daemon)
}

#[tokio::test(flavor = "current_thread")]
pub async fn codex_dirty_composer_keeps_relay_and_escalates_without_touching_draft() {
    use crate::factory::{DaemonMessage, OperatorTurnKind};

    if !fixture_child("codex_dirty_composer_keeps_relay_and_escalates_without_touching_draft") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for unread_watchdog in [false, true] {
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        env.set("CAS_FACTORY_SESSION", &daemon.session_name);
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let draft = "operator draft: keep this text";
        daemon.app.mux.get(&name).unwrap()
            .deliver_user_input(draft.as_bytes(), cas_mux::UserInputKind::KeyStream).await.unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let id = if unread_watchdog {
            assert!(matches!(super::lifecycle::enqueue_supervisor_unread_relay(
                &cas, "waiting-worker", 1400, 1,
            ), super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. }));
            queue.peek_all(10).unwrap().into_iter()
                .find(|row| row.source.starts_with("lifecycle-wake:worker-attention:")).unwrap().id
        } else {
            let body = lifecycle_body(&daemon, cas_types::TaskStatus::AwaitingMerge,
                "task_awaiting_merge", "in_progress", 2231, "Waiting for merge.");
            enqueue(&daemon, "lifecycle-wake:2231", &body, cas_store::QueueOrigin::Daemon)
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while queue.message_delivery_report(id).unwrap().unwrap().stage != cas_store::DeliveryStage::Gated {
                daemon.process_prompt_queue().await.unwrap();
                settle_injected_writes(&mut daemon).await;
                tokio::task::yield_now().await;
            }
        }).await.expect("the live draft reaches its durable hold");

        daemon.escalate_undelivered_supervisor_relays();
        assert!(daemon.app.supervisor_draft_hold_notice().is_none());
        assert!(queue.peek_operator_replies(&daemon.session_name, 10).unwrap().is_empty());

        let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
        for age in [3, 16] {
            let now = chrono::Utc::now();
            let created = now - chrono::Duration::minutes(age);
            conn.execute(
                "UPDATE prompt_queue SET created_at=?1, first_attempt_at=?1, next_attempt_at=?2,
                    delivery_attempts=119 WHERE id=?3",
                rusqlite::params![created.to_rfc3339(), now.to_rfc3339(), id],
            ).unwrap();
            daemon.queue_jobs.inline_parked.get_mut(&id).unwrap().1 = created;
            daemon.last_prompt_poison_sweep = Some(Instant::now() - Duration::from_secs(61));
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    daemon.process_prompt_queue().await.unwrap();
                    settle_injected_writes(&mut daemon).await;
                    if daemon.app.supervisor_draft_hold_notice().is_some()
                        && daemon.queue_jobs.inline_parked.contains_key(&id)
                        && daemon.relay_jobs.idle()
                        && !queue.peek_operator_replies(&daemon.session_name, 10).unwrap().is_empty()
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap_or_else(|_| {
                let notice_visible = daemon.app.supervisor_draft_hold_notice().is_some();
                let replies = queue.peek_operator_replies(&daemon.session_name, 10).unwrap().len();
                let report = queue.message_delivery_report(id).unwrap();
                panic!("wake {id} at {age}m, unread watchdog {unread_watchdog}: pane notice {notice_visible}, Commander replies {replies}, delivery {report:?}");
            });
            let DaemonMessage::ConversationHistory { replies, .. } =
                daemon.conversation_history_page("history".into(), "device", None, 10).unwrap()
            else { panic!("expected Commander history"); };
            assert_eq!(replies.len(), 1, "one escalation for the same pending wake across sweeps");
            assert_eq!(replies[0].kind, OperatorTurnKind::Blocker);
            let notice = replies[0].notice.as_ref().unwrap();
            assert_eq!(notice.subject, Some(id));
            assert!(!notice.resolved);

            let report = queue.message_delivery_report(id).unwrap().unwrap();
            assert_eq!(report.stage, cas_store::DeliveryStage::Gated, "{report:?}");
            assert!(report.delivered_at.is_none() && report.confirmed_at.is_none());
            assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none());
            let (attempts, next): (i64, Option<String>) = conn.query_row(
                "SELECT delivery_attempts,next_attempt_at FROM prompt_queue WHERE id=?", [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(attempts, 119, "a draft hold spends no transport attempts");
            assert!(next.is_some(), "the durable hold must schedule its next check");
        }
        assert_eq!(daemon.lifecycle_redelivery_counts.get(&id).copied().unwrap_or(0), 0);
        tokio::time::timeout(Duration::from_secs(5), async {
            while std::fs::read_to_string(root.path().join("input")).unwrap() != draft {
                tokio::task::yield_now().await;
            }
        }).await.expect("only the operator's draft reaches the PTY while held");
        assert!(daemon.app.mux.get(&name).unwrap().is_composer_dirty());

        daemon.app.mux.get(&name).unwrap()
            .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
        typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
        settle_injected_writes(&mut daemon).await;
        assert!(daemon.app.supervisor_draft_hold_notice().is_none());
        let delivered = queue.message_delivery_report(id).unwrap().unwrap();
        assert!(delivered.delivered_at.is_some());
        assert!(delivered.confirmed_at.is_none(), "PTY submit is not an observed Codex model turn");
    }
}

/// A task-lifecycle wake body for a freshly stored task.
fn lifecycle_body(daemon: &FactoryDaemon, status: cas_types::TaskStatus, transition: &str, old: &str, notification: u32, text: &str) -> String {
    let mut task = cas_types::Task::new(format!("cas-{notification}"), text.into());
    task.status = status;
    crate::store::open_task_store_local(daemon.app.cas_dir()).unwrap().add(&task).unwrap();
    format!(
        "<task-lifecycle transition=\"{transition}\" task_id=\"{}\" old=\"{old}\" new=\"{}\" actor=\"worker\" notification_id=\"{notification}\" occurrence=\"{}\">{text}</task-lifecycle>",
        task.id,
        status,
        task.updated_at.to_rfc3339()
    )
}

/// Advance only already-admitted write commands, never select another row.
/// A queued payload is deliberately not a completed transport handoff.
pub async fn settle_injected_writes(daemon: &mut FactoryDaemon) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.mux.has_pending_injects() {
            daemon.advance_urgent_injects().await;
            tokio::task::yield_now().await;
        }
    }).await.expect("admitted payload and submit writes must complete");
    let cas = daemon.app.cas_dir().to_path_buf();
    daemon.queue_jobs.settle_injects(&cas);
    daemon.queue_jobs.apply_completions();
}

/// The supervisor PTY received exactly one submitted turn containing `needle`
/// and no Teams relay was written.
pub async fn typed_once(root: &tempfile::TempDir, daemon: &mut FactoryDaemon, needle: &str) -> String {
    // cas_f265: queue admission, PTY write completion and the shell consuming
    // those bytes happen on different turns/threads. A single pass followed by
    // a file read can observe an empty/partial turn even after a fixed delay.
    let mut typed = String::new();
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            daemon.process_prompt_queue().await.unwrap();
            typed = std::fs::read_to_string(root.path().join("input")).unwrap();
            if typed.contains(needle) && typed.ends_with('\r')
                && !daemon.app.mux.has_pending_injects()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(completed.is_ok(), "submitted turn did not reach the consumer: {typed:?}");
    assert_eq!(typed.matches('\r').count(), 1, "one PTY submit: {typed:?}");
    assert!(teams_messages(daemon).is_empty(), "no relay copy");
    typed
}

/// A completed write to the PTY is not a completed read by the fixture's cat.
/// Hold that consumer until the queue receipts submit, then let it run on the
/// next Tokio turn, as a loaded host can naturally do (cas-470e1 / cas_f265).
#[tokio::test(flavor = "current_thread")]
pub async fn typed_once_waits_for_the_submitted_turn_to_reach_the_consumer() {
    if !fixture_child("typed_once_waits_for_the_submitted_turn_to_reach_the_consumer") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let pid = daemon.app.mux.pane_process_group_id(daemon.app.supervisor_name()).unwrap();
    struct Resume(u32);
    impl Drop for Resume {
        fn drop(&mut self) {
            // This is only the private shell process created by fixture().
            unsafe { libc::kill(self.0 as i32, libc::SIGCONT); }
        }
    }
    let _resume_on_failure = Resume(pid);
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
    let id = event(&daemon, BODY);
    daemon.process_prompt_queue().await.unwrap();
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let resume = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), async {
            while queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none() {
                tokio::task::yield_now().await;
            }
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGCONT) }, 0);
        }).await.expect("physical submit must be receipted before the consumer resumes");
    });
    typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
    resume.await.unwrap();
}

pub fn nothing_typed_or_relayed(root: &tempfile::TempDir, daemon: &FactoryDaemon) {
    assert!(teams_messages(daemon).is_empty());
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
}
pub const BODY: &str = "<ci-red-run branch=\"factory/test\" head_sha=\"abc\" run_id=\"42\">CI failed; review the lane.</ci-red-run>";

pub fn teams_messages(daemon: &FactoryDaemon) -> Vec<serde_json::Value> {
    let path = daemon
        .teams
        .as_ref()
        .unwrap()
        .teams_dir()
        .join("inboxes/supervisor.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_else(|_| "[]".into())).unwrap()
}

/// cas-979e: on the daemon's job lanes a fresh claim comes back a pass after
/// it is submitted. A fresh Codex supervisor's startup brief must be typed on
/// that pass, not held by the re-nudge cadence its claim-only pass reserved.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_979e_codex_startup_brief_is_typed_once_on_job_lanes() {
    if !fixture_child("cas_979e_codex_startup_brief_is_typed_once_on_job_lanes") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    let cas = daemon.app.cas_dir().to_path_buf();
    daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with_private_writer(
        cas.clone(),
        daemon.app.project_scope(),
    );
    daemon.queue_jobs.store(&cas).unwrap();
    let name = daemon.app.supervisor_name().to_string();
    // The real launch enqueue (init.rs), as `cas codex` runs it.
    crate::factory::queue_supervisor_intro_prompt(
        &cas, &name, cas_mux::SupervisorCli::Codex, &[], None, None,
    );
    let needle = "Codex supervisor startup";
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        daemon.app.mux.flush_deferred_injections().await;
        daemon.process_prompt_queue().await.unwrap();
        if std::fs::read_to_string(root.path().join("input")).unwrap().contains(needle) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    typed_once(&root, &mut daemon, needle).await;
}

/// cas-aa10: replay first boot with a swallowed submit. The real queue and
/// PTY capture run normally; native transcript records are supplied only after
/// the fixture observes the recovery CR, never from PTY echo or dispatch.
#[tokio::test(flavor = "current_thread")]
pub async fn claude_first_boot_requires_native_turn_and_retries_only_submit_cas_aa10() {
    if !fixture_child("claude_first_boot_requires_native_turn_and_retries_only_submit_cas_aa10") {
        return;
    }
    for native_after_retry in [true, false] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture().await;
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        let agents = crate::store::open_agent_store(&cas).unwrap();
        let mut supervisor = agents.get("single-sup").unwrap();
        supervisor.status = cas_types::AgentStatus::Active;
        // Production supervisor registration carries its own account and native
        // session id. It has no worker account or worktree metadata.
        supervisor.cc_session_id = Some("first-boot-native-session".into());
        supervisor.metadata.insert("supervisor_cli".into(), "claude".into());
        let account = root.path().join("claude-account");
        supervisor.metadata.insert("supervisor_account_dir".into(), account.display().to_string());
        supervisor.metadata.insert("supervisor_account_harness".into(), "claude".into());
        assert!(!supervisor.metadata.contains_key("worker_account_dir"));
        assert!(!supervisor.metadata.contains_key("clone_path"));
        agents.register(&supervisor).unwrap();
        daemon.app.refresh_data().unwrap();
        crate::factory::queue_supervisor_intro_prompt(
            &cas, &name, cas_mux::SupervisorCli::Claude, &[], None, None,
        );
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let row = queue.peek_for_targets(&[&name], None, 10).unwrap().remove(0);
        let statuses = || crate::store::open_event_store(&cas).unwrap()
            .list_by_type(cas_types::EventType::SupervisorInjected, 100).unwrap()
            .into_iter().filter_map(|event| event.metadata)
            .filter(|meta| meta["prompt_id"] == row.id)
            .map(|meta| meta["status"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                daemon.app.mux.flush_deferred_injections().await;
                daemon.process_prompt_queue().await.unwrap();
                if std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r")
                    && !statuses().is_empty() { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("first-boot prompt must reach the real PTY");
        assert!(!statuses().iter().any(|s| s == "ok"),
            "a physical submit and echo are not an observed Claude turn: {:?}", statuses());
        let original = std::fs::read_to_string(root.path().join("input")).unwrap();
        assert_eq!(original.matches('\r').count(), 1);
        // Replay the incident's native composer, with the startup frame still at
        // the input marker. No transcript exists, so echo cannot count as a turn.
        daemon.app.mux.get_mut(&name).unwrap().feed("startup history\r\n".repeat(40).as_bytes()).unwrap();
        daemon.app.mux.get_mut(&name).unwrap().feed(
            format!("\x1b[2J\x1b[H────────────────────\r\n❯ [cas #{} agent-authored 5s first] startup draft\r\n────────────────────", row.id).as_bytes(),
        ).unwrap();
        daemon.app.mux.get_mut(&name).unwrap().scroll(-10).unwrap();
        let offset = daemon.app.mux.get(&name).unwrap().scroll_offset();
        assert!(offset > 0);
        daemon.normal_delivery_probes.get_mut(&row.id).expect("startup observation remains owned")
            .next_check_at = Some(Instant::now());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.process_prompt_queue().await.unwrap();
                if std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r\r") { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("the unsent first-boot draft receives one bare submit retry");
        assert_eq!(daemon.app.mux.get(&name).unwrap().scroll_offset(), offset);
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), format!("{original}\r").as_bytes(),
            "retry never repeats the startup body or appends a nudge");
        // No native evidence even after recovery: remain unconfirmed, never keep
        // typing CRs. Advance the evidence clock explicitly.
        daemon.normal_delivery_probes.get_mut(&row.id).unwrap().next_check_at = Some(Instant::now());
        for _ in 0..20 { daemon.process_prompt_queue().await.unwrap(); tokio::task::yield_now().await; }
        assert!(!statuses().iter().any(|s| s == "ok"));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), format!("{original}\r").as_bytes());
        if !native_after_retry {
            let probe = daemon.normal_delivery_probes.get_mut(&row.id).unwrap();
            probe.delivered_at = Instant::now() - super::queue_and_events::CLAUDE_STARTUP_TURN_TIMEOUT - Duration::from_secs(1);
            probe.next_check_at = Some(Instant::now());
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    daemon.process_prompt_queue().await.unwrap();
                    if !daemon.normal_delivery_probes.contains_key(&row.id)
                        && statuses().iter().any(|s| s == "unconfirmed") { break; }
                    tokio::task::yield_now().await;
                }
            }).await.expect("final unconfirmed startup releases observation ownership");
            for _ in 0..20 { daemon.process_prompt_queue().await.unwrap(); tokio::task::yield_now().await; }
            assert!(!daemon.normal_delivery_probes.contains_key(&row.id), "final results never restart the probe");
            assert!(!statuses().iter().any(|s| s == "ok"));
            assert_eq!(std::fs::read(root.path().join("input")).unwrap(), format!("{original}\r").as_bytes());
            continue;
        }
        // The authoritative native user record is the turn start. Its appearance,
        // rather than the submitted CR, releases the success receipt.
        let slug = crate::factory_context_reset::claude_project_slug(root.path().to_str().unwrap());
        let path = account.join("projects").join(slug).join("first-boot-native-session.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\n", serde_json::json!({
            "type":"user", "timestamp":chrono::Utc::now().to_rfc3339(),
            "message":{"role":"user", "content":row.prompt}
        }))).unwrap();
        assert_eq!(super::supervisor_commands::supervisor_transcript(
            &cas, &daemon.session_name, &name, cas_mux::SupervisorCli::Claude,
        ), Some(path), "registered supervisor account and native session select the transcript");
        daemon.normal_delivery_probes.get_mut(&row.id).unwrap().next_check_at = Some(Instant::now());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.process_prompt_queue().await.unwrap();
                if statuses().iter().any(|s| s == "ok") { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("only the native turn start confirms startup");
        assert!(!daemon.normal_delivery_probes.contains_key(&row.id));
    }
}

/// GH #1269: the asynchronous claim is not a submitted reminder/reply, and a
/// physical submit is not evidence that the real Codex harness accepted a turn.
#[tokio::test(flavor = "current_thread")]
pub async fn codex_reminder_and_peer_reply_confirm_submit_after_async_claim_cas_353b() {
    if !fixture_child("codex_reminder_and_peer_reply_confirm_submit_after_async_claim_cas_353b") {
        return;
    }
    #[derive(Clone)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (source, prompt) in [
        (None, "Reminder #266: Check the pending reply."),
        (Some("peer:remote@soundwave"), "<cas-peer-message v=\"1\" id=\"reply\" from=\"remote\" from_agent=\"remote-id\" machine=\"soundwave\" repo=\"cloud\" in_reply_to=\"request\"/>\nActionable reply."),
    ] {
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_string();
        daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with_private_writer(
            cas.clone(), daemon.app.project_scope(),
        );
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let id = match queue.enqueue_idempotent(
            source.unwrap_or(&name), &name, prompt, Some(&daemon.session_name),
            None, None, prompt, Some(&cas_store::QueueOrigin::Daemon),
        ).unwrap() {
            cas_store::EnqueueIdempotentResult::Created(id) => id,
            _ => panic!("fresh reminder/reply"),
        };
        // Peer replies share 3.67's 20-second directed-message debounce. Set
        // the fixture's persisted clock past it instead of waiting or bypassing
        // the real selection path (as peer_mailbox_wake_tests does).
        if source.is_some() {
            rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute(
                "UPDATE prompt_queue SET created_at=?1,next_attempt_at=?1 WHERE id=?2",
                rusqlite::params![(chrono::Utc::now()-chrono::Duration::seconds(21)).to_rfc3339(), id],
            ).unwrap();
        }
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = output.clone();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || Capture(sink.clone())).finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        let log = || String::from_utf8(output.lock().unwrap().clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !daemon.queue_jobs.has_claim(id, &name) {
            daemon.process_prompt_queue().await.unwrap();
            assert!(Instant::now() < deadline, "claim must be submitted: {prompt}\n{}", log());
            tokio::task::yield_now().await;
        }
        assert_eq!(daemon.lifecycle_redelivery_counts.get(&id).copied().unwrap_or(0), 0,
            "claim-only pass must not spend the wake budget (cas-979e)");
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        while daemon.urgent_injects.owners.is_empty() {
            daemon.process_prompt_queue().await.unwrap();
            assert!(Instant::now() < deadline, "completed claim must reach PTY: {prompt}");
            tokio::task::yield_now().await;
        }
        // pin: this log stage promises physical submit, never queue admission.
        assert!(!log().contains("pty_submit_confirmed"));
        assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none());
        loop {
            daemon.process_prompt_queue().await.unwrap();
            if queue.queued_prompt(id).unwrap().unwrap().processed_at.is_some()
                && std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") {
                break;
            }
            assert!(Instant::now() < deadline, "payload and submit must complete: {prompt}");
            tokio::task::yield_now().await;
        }
        let typed = std::fs::read_to_string(root.path().join("input")).unwrap();
        assert!(typed.contains(&format!("(msg {id})")), "the row's wake must reach PTY: {typed:?}");
        assert_eq!(typed.matches('\r').count(), 1, "exactly one physical submit: {typed:?}");
        assert!(teams_messages(&daemon).is_empty(), "Codex never uses the Claude inbox");
        let logs = log();
        // pin: operators join dispatch to physical completion by stage, row and pane.
        let confirmed: Vec<_> = logs.lines().filter(|line| line.contains("pty_submit_confirmed")).collect();
        assert_eq!(confirmed.len(), 1, "one confirmed submit, not just an injection attempt: {logs}");
        assert!(confirmed[0].contains(&format!("message_id={id}")) && confirmed[0].contains(&name), "{logs}");
        assert!(confirmed[0].contains("unconfirmed"), "a shell PTY cannot prove a Codex turn: {logs}");
        // pin: dispatch attempts have a distinct stage from physical completion.
        assert!(logs.contains("prompt_inject_attempt"), "{logs}");
        assert!(daemon.queue_jobs.drain_for_shutdown(&cas, Duration::from_secs(3)));
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_rendered_receipt_retires_pending_redelivery() {
    if !fixture_child("cas_3f90_rendered_receipt_retires_pending_redelivery") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let id = event(&daemon, BODY);
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    queue.record_recipient_surfaced(id, "supervisor", SurfacingSource::HookSurfaced).unwrap();
    // A rendered row can outlive an asynchronous delivered stamp. A stale
    // retry budget must never turn that successful read into a failed relay.
    daemon
        .lifecycle_redelivery_counts
        .insert(id, super::queue_and_events::LIFECYCLE_MAX_RENUDGE_ATTEMPTS);
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(queue.recipient_receipt(id, "supervisor").unwrap(), Some(SurfacingSource::HookSurfaced));
    assert_ne!(queue.message_delivery_report(id).unwrap().unwrap().stage, cas_store::DeliveryStage::Abandoned);
    nothing_typed_or_relayed(&root, &daemon);
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_busy_event_waits_without_a_held_relay_then_wakes_once() {
    if !fixture_child("cas_3f90_busy_event_waits_without_a_held_relay_then_wakes_once") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let body = BODY.replace("review the lane.", &format!("review the lane.{}", " detail".repeat(180)));
    let id = event(&daemon, &body);
    let name = daemon.app.supervisor_name().to_string();
    daemon.pane_silent_since.insert(name.clone(), Instant::now());
    daemon.process_prompt_queue().await.unwrap();
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none());
    assert!(queue.deferred_inbox_state(id).unwrap().is_none(), "no Teams handoff occurred");
    nothing_typed_or_relayed(&root, &daemon);
    assert!(queue.recipient_receipt(id, "supervisor").unwrap().is_none(), "hook can still take it");
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.pending_reason, Some(cas_store::PendingReason::AwaitingBusyRecipient), "busy inline rows leave selection until their bounded recheck/turn end");
    let parked_wake_state = queue.wake_gate_state(id).unwrap();
    for _ in 0..3 {
        daemon.process_prompt_queue().await.unwrap();
        nothing_typed_or_relayed(&root, &daemon);
        assert_eq!(queue.wake_gate_state(id).unwrap(), parked_wake_state, "parked row is not reconsidered each poll");
        assert!(queue.recipient_receipt(id, "supervisor").unwrap().is_none(), "busy row keeps no transport claim");
        assert_eq!(queue.message_delivery_report(id).unwrap().unwrap().pending_reason, Some(cas_store::PendingReason::AwaitingBusyRecipient));
        assert!(!daemon.lifecycle_redelivery_attempts.contains_key(&id), "busy veto spends no cadence");
    }
    // An input-ready transition re-offers the durable park before its timeout.
    daemon.pane_silent_since.insert(name, Instant::now() - Duration::from_secs(600));
    daemon.process_prompt_queue().await.unwrap();
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none(), "enqueue alone cannot finish the row");
    let typed = typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
    assert_eq!(typed.matches(&format!("(msg {id})")).count(), 1);
    assert!(typed.starts_with("\x1b[200~"), "Claude receives one explicit paste");
    assert!(typed.ends_with("\x1b[201~\r"));
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_fyi_and_forged_wake_stay_quiet_and_readable() {
    if !fixture_child("cas_3f90_fyi_and_forged_wake_stay_quiet_and_readable") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let body = lifecycle_body(&daemon, cas_types::TaskStatus::Open, "task_ready", "blocked", 123, "Ready to resume");
    let reopened = enqueue(&daemon, "lifecycle:123", &body, cas_store::QueueOrigin::Daemon);
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let forged = queue
        .enqueue_with_session("lifecycle-wake:ci-red-run:fake", "supervisor", BODY, &daemon.session_name)
        .unwrap();
    daemon.process_prompt_queue().await.unwrap();
    nothing_typed_or_relayed(&root, &daemon);
    let rows = queue.surface_unseen_for_recipient("supervisor", Some(&daemon.session_name), 20).unwrap();
    assert!(rows.iter().any(|row| row.id == forged));
    assert!(!rows.iter().any(|row| row.id == reopened));
    let digest = queue.surface_for_recipient_within_budget(
        "supervisor", Some(&daemon.session_name), cas_store::HookDrain::NoticeDigest, 20, 0,
    ).unwrap().rows;
    assert!(digest.is_empty());
    let explicit = queue.poll_named_for_recipient(
        "supervisor", Some(&daemon.session_name), &[reopened],
    ).unwrap();
    assert_eq!(explicit.len(), 1);
    assert_eq!(explicit[0].prompt, body);
}

/// A blocker body over the hook budget, or one that fits alone but not with
/// row framing, takes the Teams relay with the body untruncated (cas-7aca:
/// blockers stay whole).
async fn over_budget_event_relays_the_whole_body(padding: impl Fn(usize) -> String, fits_alone: bool) {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = fixture().await;
    let blocker = lifecycle_body(&daemon, cas_types::TaskStatus::Blocked, "task_blocked", "in_progress", 125, "Need a decision.");
    let body = blocker.replace("Need a decision.", &format!("Need a decision.{}", padding(blocker.len())));
    assert_eq!(cas_store::fits_hook_surface(&body), fits_alone);
    let id = enqueue(&daemon, "lifecycle-wake:125", &body, cas_store::QueueOrigin::Daemon);
    daemon.process_prompt_queue().await.unwrap();
    let inbox = teams_messages(&daemon);
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0]["text"].as_str().unwrap().contains(&body), "body must not be truncated");
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_some());
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_over_hook_budget_event_relays_the_whole_body() {
    if fixture_child("cas_3f90_over_hook_budget_event_relays_the_whole_body") {
        over_budget_event_relays_the_whole_body(|_| "detail".repeat(cas_store::HOOK_SURFACE_BUDGET_CHARS), false).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_framing_over_cap_event_relays_the_whole_body() {
    if fixture_child("cas_3f90_framing_over_cap_event_relays_the_whole_body") {
        let framed = |base: usize| "x".repeat(cas_store::HOOK_SURFACE_BUDGET_CHARS - cas_store::HOOK_SURFACE_ROW_OVERHEAD_CHARS - base);
        over_budget_event_relays_the_whole_body(framed, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_lifecycle_action_has_one_submit_and_no_duplicate_relay() {
    if !fixture_child("cas_3f90_lifecycle_action_has_one_submit_and_no_duplicate_relay") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let body = lifecycle_body(&daemon, cas_types::TaskStatus::Blocked, "task_blocked", "in_progress", 124, "Need a decision before proceeding.");
    let id = enqueue(&daemon, "lifecycle-wake:124", &body, cas_store::QueueOrigin::Daemon);
    daemon.process_prompt_queue().await.unwrap();
    typed_once(&root, &mut daemon, &body).await;
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert_eq!(queue.message_delivery_report(id).unwrap().unwrap().wake_attempt, cas_store::WakeAttempt::Fired);
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_3f90_quiet_batch_does_not_starve_a_later_action() {
    if !fixture_child("cas_3f90_quiet_batch_does_not_starve_a_later_action") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    // QueueSelect takes ten rows. These quiet rows precede an action at
    // the same priority, so failing to park them would hide it forever.
    for n in 0..12 {
        queue
            .enqueue_with_session("worker", "supervisor", &format!("Work update {n}"), &daemon.session_name)
            .unwrap();
    }
    let action = event(&daemon, BODY);
    daemon.process_prompt_queue().await.unwrap();
    nothing_typed_or_relayed(&root, &daemon);
    daemon.process_prompt_queue().await.unwrap();
    typed_once(&root, &mut daemon, &format!("(msg {action})")).await;
    assert!(queue.queued_prompt(action).unwrap().unwrap().processed_at.is_some());
    let quiet = queue.surface_unseen_for_recipient("supervisor", Some(&daemon.session_name), 20).unwrap();
    assert_eq!(quiet.len(), 12, "parking spends no wake budget or read receipt");
}

/// cas-bf20: on 2026-10-26 a hub-verified phone send to an idle Claude
/// supervisor was parked as a "quiet supervisor event" and never typed; the
/// supervisor ended 67 minutes later without seeing it. The operator's own
/// message must start the idle supervisor's turn.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_bf20_verified_commander_send_wakes_an_idle_supervisor() {
    if !fixture_child("cas_bf20_verified_commander_send_wakes_an_idle_supervisor") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let body = "Go ahead with the migration";
    let attribution = crate::factory::protocol::MessageAttribution {
        device_id: Some("fc76b6df".into()),
        credential_id: Some("b7cd4206".into()),
        device_label: Some("Android Chrome".into()),
        operator_label: Some("Daniel".into()),
        controller_origin: Some("https://hub.petrastella.io".into()),
        request_id: Some("d6b3978c".into()),
        scopes: vec!["message:send".into()],
        operator_verified: true,
    };
    let supervisor = daemon.app.supervisor_name().to_string();
    daemon.enqueue_attributed_message(&supervisor, body, None, false, None, None, &attribution).unwrap();
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let id = queue.peek_all(10).unwrap().into_iter().find(|row| row.prompt == body).unwrap().id;
    // Replay the real startup screens, including a chooser with a misleading
    // ❯. Output plus the elapsed grace must never count as accepting text.
    for setup in [
        "Welcome to Claude Code\r\nSecurity notes:\r\nPress Enter to continue…",
        "────────────────────\r\nWARNING: Bypass Permissions mode\r\n❯ No, exit\r\n  Yes, I accept\r\nEnter to confirm · Esc to cancel",
        "Choose the text style\r\n❯ Dark mode\r\n  Light mode",
        "Sign in to Claude\r\nBrowser didn't open? Use the URL above",
        "Do you trust the files in this folder?\r\n❯ Yes, I trust this folder",
        "Connecting…",
    ] {
        daemon.app.mux.get_mut(&supervisor).unwrap().feed(format!("\x1b[2J\x1b[H{setup}").as_bytes()).unwrap();
        daemon.process_prompt_queue().await.unwrap();
        settle_injected_writes(&mut daemon).await;
        let row = queue.queued_prompt(id).unwrap().unwrap();
        assert!(row.processed_at.is_none(), "startup must retain original words: {setup}");
        assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(),
            "setup cannot acknowledge delivery: {setup}");
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(),
            "setup must receive neither words nor a submit");
        assert!(teams_messages(&daemon).is_empty(), "no duplicate inbox copy while held");
    }
    // A working turn keeps its native composer: human input must still enter
    // it even while the harness is printing/using tools.
    daemon.app.mux.get_mut(&supervisor).unwrap().feed(
        "\x1b[2J\x1b[H✻ Working… (esc to interrupt)\r\n────────────────────\r\n❯ \r\n────────────────────".as_bytes()
    ).unwrap();
    daemon.pane_silent_since.insert(supervisor, Instant::now());
    typed_once(&root, &mut daemon, body).await;
    for _ in 0..3 { daemon.process_prompt_queue().await.unwrap(); }
    settle_injected_writes(&mut daemon).await;
    assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap().matches(body).count(), 1);
}


#[tokio::test(flavor = "current_thread")]
pub async fn non_claude_commander_send_waits_through_dialogs() {
    if !fixture_child("non_claude_commander_send_waits_through_dialogs") { return; }
    for cli in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, mut daemon) = fixture_for(cli).await;
        let supervisor = daemon.app.supervisor_name().to_string();
        let body = "Keep these original words";
        let id = enqueue(&daemon, "operator", body,
            cas_store::QueueOrigin::PairedDevice { device_id: "paired".into() });
        let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
        for screen in [
            "Do you trust the contents of this directory?\r\nEnter to confirm · Esc to cancel",
            "Would you like to run the following command?\r\n› 1. Yes\r\n  2. No\r\nPress enter to confirm or esc to cancel",
        ] {
            daemon.app.mux.get_mut(&supervisor).unwrap().feed(format!("\x1b[2J\x1b[H{screen}").as_bytes()).unwrap();
            daemon.process_prompt_queue().await.unwrap();
            settle_injected_writes(&mut daemon).await;
            assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none(), "{cli:?}: {screen}");
            assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "dialog must receive no body or submit");
        }
        daemon.app.mux.get_mut(&supervisor).unwrap().feed(b"\x1b[2J\x1b[HThe instructions say enter to confirm or esc to cancel.\r\nDo you trust this example?\r\n\r\n> ").unwrap();
        typed_once(&root, &mut daemon, body).await;
        assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap().matches(body).count(), 1);
    }
}

/// cas-aa152: exercise queue dispatch and physical PTY admission, rather than
/// only the wake classifier. A running Codex tool is not a message boundary.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_aa152_codex_dispatch_enforces_sender_policy_during_tools_and_idle() {
    if !fixture_child("cas_aa152_codex_dispatch_enforces_sender_policy_during_tools_and_idle") { return; }
    use cas_store::QueueOrigin;
    use cas_types::AgentRole;
    for sender in ["standard", "unattributed", "unstamped", "unresolvable", "daemon",
        "worker", "director", "supervisor", "operator"]
    {
        for busy in [true, false] {
            for oversized in [false, true] {
                let _env = crate::test_env_guard::TestEnvGuard::temp_home();
                let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
                let cas = daemon.app.cas_dir().to_path_buf();
                let name = daemon.app.supervisor_name().to_string();
                let agents = crate::store::open_agent_store(&cas).unwrap();
                let mut supervisor = agents.get("single-sup").unwrap();
                // Native observation selects live Active/Stale registrations.
                supervisor.status = cas_types::AgentStatus::Active;
                let account = root.path().canonicalize().unwrap().join("codex-account");
                supervisor.cc_session_id = Some("019f84af-3121-7950-ba14-b01db2daa152".into());
                supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
                supervisor.metadata.insert("supervisor_account_dir".into(), account.display().to_string());
                agents.register(&supervisor).unwrap();
                let path = account.join("sessions/2026/11/02/rollout-aa152.jsonl");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let now = chrono::Utc::now();
                let at = (now - chrono::Duration::seconds(60)).to_rfc3339();
                let records = [
                    serde_json::json!({"timestamp":at,"type":"session_meta","payload":{
                        "session_id":"019f84af-3121-7950-ba14-b01db2daa152","cwd":root.path(),
                        "originator":"codex-tui","source":"cli","thread_source":"user"}}),
                    serde_json::json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_started","turn_id":"aa152"}}),
                    serde_json::json!({"timestamp":at,"type":"response_item","payload":{
                        "type":"function_call","name":"exec_command","call_id":"tool-aa152","arguments":"{\"cmd\":\"sleep 15\"}"}}),
                ];
                let mut transcript = records.iter().map(|row| format!("{row}\n")).collect::<String>();
                if !busy {
                    transcript.push_str(&format!("{}\n{}\n",
                        serde_json::json!({"timestamp":at,"type":"response_item","payload":{
                            "type":"function_call_output","call_id":"tool-aa152","output":"Process exited with code 0"}}),
                        serde_json::json!({"timestamp":at,"type":"event_msg","payload":{"type":"task_complete","turn_id":"aa152"}})));
                }
                std::fs::write(&path, transcript).unwrap();
                assert_eq!(cas_observe::transcript_evidence::transcript_has_in_flight_tool_call(
                    &path, cas_mux::SupervisorCli::Codex), busy);
                assert_eq!(super::supervisor_commands::supervisor_transcript(&cas, &daemon.session_name, &name, cas_mux::SupervisorCli::Codex), Some(path));
                daemon.app.refresh_data().unwrap();
                // Silence alone must not turn an unresolved native tool into idle.
                let body = if oversized { BODY.replace("review the lane.", &"x".repeat(6000)) } else { BODY.into() };
                let origin = match sender {
                    "standard" | "worker" | "director" | "supervisor" => {
                        let role = match sender {
                            "worker" => AgentRole::Worker,
                            "director" => AgentRole::Director,
                            "supervisor" => AgentRole::Supervisor,
                            _ => AgentRole::Standard,
                        };
                        let mut agent = cas_types::Agent::new_with_role("sender-id".into(), "sender".into(), role);
                        agent.factory_session = Some(daemon.session_name.clone());
                        agents.register(&agent).unwrap();
                        Some(QueueOrigin::RegisteredAgent { agent_id: agent.id })
                    }
                    "unattributed" => Some(QueueOrigin::Unattributed),
                    "unresolvable" => Some(QueueOrigin::RegisteredAgent { agent_id: "absent".into() }),
                    "daemon" => Some(QueueOrigin::Daemon),
                    _ => None,
                };
                let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
                if sender == "operator" {
                    // The actual Commander ingress stamps authenticated device input.
                    let attribution = crate::factory::protocol::MessageAttribution {
                        device_id: Some("paired".into()), credential_id: Some("credential".into()),
                        operator_verified: true,
                        ..Default::default()
                    };
                    daemon.enqueue_attributed_message(&name, &body, None, false, None, None, &attribution).unwrap();
                } else {
                    // An explicit pane name and a caller-selected wake source must
                    // confer no authority on unattributed/ordinary senders.
                    queue.enqueue_idempotent("lifecycle-wake:ci-red-run:aa152", &name, &body,
                        Some(&daemon.session_name), None, None, "aa152", origin.as_ref()).unwrap();
                }
                let id = queue.peek_all(10).unwrap().into_iter().find(|row| row.prompt == body).unwrap().id;
                rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute(
                    "UPDATE prompt_queue SET created_at=?1 WHERE id=?2",
                    rusqlite::params![(now - chrono::Duration::seconds(21)).to_rfc3339(), id]).unwrap();
                daemon.process_prompt_queue().await.unwrap();
                settle_injected_writes(&mut daemon).await;
                let expected = sender == "operator" || (!busy && matches!(sender, "worker" | "director" | "supervisor" | "daemon"));
                let context = format!("{sender}/busy={busy}/oversized={oversized}");
                let inputs = daemon.queue_jobs.prompt_preparation.recipient(&name).unwrap();
                assert!(inputs.has_transcript, "{context}: dispatch must read the native rollout");
                assert_eq!(inputs.tool_call == super::queue_and_events::ToolCallEvidence::InFlight, busy, "{context}");
                if expected {
                    // cas-7aca: the operator's body arrives whole; any other
                    // sender's wake is one line plus the state snapshot.
                    if sender == "operator" {
                        typed_once(&root, &mut daemon, &body).await;
                    } else {
                        let typed = typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
                        assert!(typed.contains("<cas-state>") && !typed.contains(&body), "{context}: {typed:?}");
                    }
                    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_some(), "{context}");
                } else {
                    assert!(!daemon.app.mux.has_pending_injects(), "{context}: denied wake must not admit PTY bytes");
                    let input = std::fs::read_to_string(root.path().join("input")).unwrap();
                    assert!(input.is_empty(), "{context}: unexpected PTY input {input:.200}; report={:?}; inputs={:?}",
                        queue.message_delivery_report(id).unwrap(), daemon.queue_jobs.prompt_preparation.recipient(&name));
                    assert!(teams_messages(&daemon).is_empty(), "{context}");
                    let row = queue.queued_prompt(id).unwrap().unwrap();
                    assert!(row.processed_at.is_none(), "{context}: retain gated row");
                    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(), "{context}");
                    let readable = queue.poll_named_for_recipient(&name, Some(&daemon.session_name), &[id]).unwrap();
                    assert_eq!(readable.len(), 1, "{context}: explicit inbox read stays available");
                    assert_eq!(readable[0].prompt, body, "{context}");
                }
                // Reap each fixture before the next row; live cats retain PTY readers/fds.
                daemon.app.mux.get_mut(&name).unwrap().kill_tree(true).await;
            }
        }
    }
}


#[tokio::test(flavor = "current_thread")]
pub async fn cas_bc4d_directed_batches_preserve_budget_and_legacy_guards() {
    if !fixture_child("cas_bc4d_directed_batches_preserve_budget_and_legacy_guards") { return; }
    for guard in ["budget", "codex-budget", "held-leader", "held-passenger", "memory-leader", "memory-passenger"] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let cli = if guard == "codex-budget" { cas_mux::SupervisorCli::Codex } else { cas_mux::SupervisorCli::Claude };
        let budget = guard.ends_with("budget");
        let (root, mut daemon) = fixture_for(cli).await;
        let cas = daemon.app.cas_dir().to_path_buf();
        if cli == cas_mux::SupervisorCli::Codex {
            daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with_private_writer(cas.clone(), daemon.app.project_scope());
            daemon.queue_jobs.store(&cas).unwrap();
        }
        let peer = cas_types::Agent::new_with_role(
            "guard-peer".into(), "peer".into(), cas_types::AgentRole::Supervisor,
        );
        crate::store::open_agent_store(&cas).unwrap().register(&peer).unwrap();
        let bodies = if budget {
            vec![format!("Budget report A {}", "a".repeat(2600)), format!("Budget report B {}", "b".repeat(2600))]
        } else { vec!["First field report".into(), "Second field report".into()] };
        assert!(bodies.iter().all(|body| cas_store::fits_hook_surface(body)));
        let ids: Vec<_> = bodies.iter().map(|body| enqueue(&daemon, &peer.name, body,
            cas_store::QueueOrigin::RegisteredAgent { agent_id: peer.id.clone() })).collect();
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let held = if guard.ends_with("leader") { 0 } else { 1 };
        if !budget {
            let row = queue.queued_prompt(ids[held]).unwrap().unwrap();
            let legacy = super::delivery::claude_teams_inbox_text(
                &format!("{}\n{}", cas_notices::provenance::first_message_provenance(&row), row.prompt),
                &row.prompt, "director", row.id,
            );
            daemon.teams.as_ref().unwrap().write_to_inbox("supervisor", "director", &legacy, None, None).unwrap();
            let pane = daemon.app.supervisor_name().to_string();
            let bytes = daemon.app.mux.pane_bytes_received(&pane).unwrap();
            if guard.starts_with("memory") {
                daemon.inbox_deferred_writes.insert(row.id, super::queue_and_events::InboxDeferredWrite {
                    pane, bytes_at_write: bytes, written_at: Instant::now(), delivered_at: chrono::Utc::now(),
                });
            } else { queue.record_deferred_inbox(row.id, bytes).unwrap(); }
        }
        rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute(
            "UPDATE prompt_queue SET created_at=?1,next_attempt_at=?1",
            [(chrono::Utc::now()-chrono::Duration::seconds(21)).to_rfc3339()],
        ).unwrap();
        daemon.process_prompt_queue().await.unwrap();
        settle_injected_writes(&mut daemon).await;
        let inbox = teams_messages(&daemon);
        if budget {
            // cas-7aca: an oversized directed burst is one turn of wake lines
            // on either harness, never a Teams copy of the bodies.
            let typed = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    daemon.process_prompt_queue().await.unwrap();
                    settle_injected_writes(&mut daemon).await;
                    let typed = std::fs::read_to_string(root.path().join("input")).unwrap();
                    if typed.ends_with('\r') && ids.iter().all(|id|
                        queue.message_delivery_report(*id).unwrap().unwrap().stage == cas_store::DeliveryStage::Delivered) { break typed; }
                    tokio::task::yield_now().await;
                }
            }).await.expect("oversized directed batch submitted");
            assert_eq!(typed.matches('\r').count(), 1, "{guard}: one turn");
            for (id, body) in ids.iter().zip(&bodies) {
                assert_eq!(typed.matches(&format!("(msg {id})")).count(), 1, "{guard}: no lost or duplicate passenger");
                assert!(!typed.contains(body), "{guard}: {typed:?}");
            }
            assert!(teams_messages(&daemon).is_empty(), "{guard}: no Teams copy");
        } else {
            let held_marker = format!("[cas #{} ", ids[held]);
            assert_eq!(inbox.iter().filter(|message| message["text"].as_str().unwrap().contains(&held_marker)).count(), 1,
                "{guard}: the held legacy copy must not be duplicated; headers={:?}",
                inbox.iter().map(|message| message["text"].as_str().unwrap().lines().next()).collect::<Vec<_>>());
            assert!(!std::fs::read_to_string(root.path().join("input")).unwrap().contains(&format!("(msg {})", ids[held])),
                "{guard}: legacy content must not be typed again as a batch member");
            if guard == "memory-leader" {
                assert_ne!(queue.message_delivery_report(ids[1]).unwrap().unwrap().stage,
                    cas_store::DeliveryStage::Delivered, "a held leader cannot consume its unsent passenger");
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
pub async fn cas_bc4d_staggered_arrivals_share_one_deadline_and_turn() {
    if !fixture_child("cas_bc4d_staggered_arrivals_share_one_deadline_and_turn") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let cas = daemon.app.cas_dir().to_path_buf();
    let peer = cas_types::Agent::new_with_role(
        "staggered-peer".into(), "peer".into(), cas_types::AgentRole::Supervisor,
    );
    crate::store::open_agent_store(&cas).unwrap().register(&peer).unwrap();
    // Move the durable clock between arrivals without waiting out the debounce.
    let advance = |seconds| {
        let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
        let rows: Vec<(i64, String, String)> = conn.prepare(
            "SELECT id,created_at,next_attempt_at FROM prompt_queue WHERE processed_at IS NULL"
        ).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap().collect::<Result<_,_>>().unwrap();
        for (id, created, deadline) in rows {
            let shift = |value: &str| (chrono::DateTime::parse_from_rfc3339(value).unwrap()
                - chrono::Duration::seconds(seconds)).to_rfc3339();
            conn.execute("UPDATE prompt_queue SET created_at=?1,next_attempt_at=?2 WHERE id=?3",
                rusqlite::params![shift(&created),shift(&deadline),id]).unwrap();
        }
    };
    let mut ids = Vec::new();
    let bodies = ["Staggered report one", "Staggered report two", "Staggered report three"];
    for body in bodies {
        if !ids.is_empty() { advance(5); }
        ids.push(enqueue(&daemon, &peer.name, body,
            cas_store::QueueOrigin::RegisteredAgent { agent_id: peer.id.clone() }));
        daemon.process_prompt_queue().await.unwrap();
        nothing_typed_or_relayed(&root, &daemon);
        let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
        let deadlines: Vec<_> = ids.iter().map(|id| {
            let value: String = conn.query_row("SELECT next_attempt_at FROM prompt_queue WHERE id=?1",
                [id], |row| row.get(0)).unwrap();
            chrono::DateTime::parse_from_rfc3339(&value).unwrap()
        }).collect();
        assert!(deadlines.iter().all(|deadline| *deadline == deadlines[0]),
            "arrivals within the window must keep the leader's deadline: {deadlines:?}");
    }
    advance(21);
    daemon.process_prompt_queue().await.unwrap();
    settle_injected_writes(&mut daemon).await;
    let typed = typed_once(&root, &mut daemon, &format!("(msg {})", ids[0])).await;
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    for id in &ids {
        assert_eq!(typed.matches(&format!("(msg {id})")).count(), 1);
        assert_eq!(queue.message_delivery_report(*id).unwrap().unwrap().stage,
            cas_store::DeliveryStage::Delivered);
    }
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap(), typed,
        "no separate turn for staggered passengers");
}

/// cas-062b: on 2026-11-03 Daniel's Commander message waited 107 s for an
/// idle supervisor behind a pane draft he had already erased. A live draft
/// still holds the message, now with a notice outside the composer; once the
/// draft is erased the next pass types the message once.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_062b_commander_send_waits_only_for_a_live_pane_draft() {
    use std::io::Write;
    if !fixture_child("cas_062b_commander_send_waits_only_for_a_live_pane_draft") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let supervisor = daemon.app.supervisor_name().to_string();
    let body = "ok slide two still shit, why?";
    // An idle Claude prompt holding the operator's draft.
    daemon.app.mux.get_mut(&supervisor).unwrap().feed(
        "\x1b[2J\x1b[H────────────────────\r\n❯ you ar\r\n────────────────────".as_bytes()
    ).unwrap();
    daemon.pane_silent_since.insert(supervisor.clone(), Instant::now() - Duration::from_secs(600));
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"you ar", cas_mux::UserInputKind::KeyStream).await.unwrap();
    // cas-1837: focus out and in, and an empty paste, leave the draft's length known.
    daemon.process_input(b"\x1b[O\x1b[I").await.unwrap();
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x1b[200~\x1b[201~", cas_mux::UserInputKind::StructuredPaste).await.unwrap();
    let id = enqueue(&daemon, "commander:Daniel@Chrome-Soundwave", body,
        cas_store::QueueOrigin::PairedDevice { device_id: "chrome".into() });
    tokio::time::timeout(Duration::from_secs(10), async {
        while daemon.app.supervisor_draft_hold_notice().is_none() {
            daemon.process_prompt_queue().await.unwrap();
            settle_injected_writes(&mut daemon).await;
            tokio::task::yield_now().await;
        }
    }).await.unwrap_or_else(|_| {
        let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
        panic!("the pane shows the hold: {:?}", queue.message_delivery_report(id).unwrap())
    });
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(),
        "a live draft is never typed over");
    // cas-1837: TUI reads split anywhere, even right after an Esc and with a pass that reads
    // nothing between them: a focus report and wheel ticks keep the draft's length, and a factory
    // scroll frame types nothing.
    daemon.listener.set_nonblocking(true).unwrap();
    let mut client = std::os::unix::net::UnixStream::connect(daemon.app.cas_dir().join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    read_split_everywhere(&mut daemon, &mut client, b"\x1b[I\x1b[<64;2;2M\x1b[<65;2;2M\x1b]777;mouse;scroll_up;1;1\x07").await;
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x7f\x7f\x7f\x7f\x7f\x7f", cas_mux::UserInputKind::KeyStream).await.unwrap();
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "erasing every character clears the draft");
    // Shift+Up and Home split the same way arrive whole and type nothing.
    read_split_everywhere(&mut daemon, &mut client, b"\x1b[1;2A\x1b[H").await;
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "a navigation key is not a draft");
    // A lone Esc may begin a split frame, so it waits out a pass that reads nothing and holds the
    // pane meanwhile; then it is the Esc key, which clears a draft, and OK typed right after it is a
    // draft that holds the message.
    for before in [b"ab".as_slice(), b"".as_slice()] {
        let at = Instant::now();
        client.write_all(&[before, b"\x1b".as_slice()].concat()).unwrap();
        daemon.process_client_input_at(at).await.unwrap();
        daemon.process_client_input_at(at).await.unwrap();
        assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the Esc waits, and holds the pane");
        daemon.process_client_input_at(at + cas_mux::LONE_ESC_WAIT).await.unwrap();
        assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "then it is the Esc key");
    }
    client.write_all(b"OK").unwrap();
    daemon.process_client_input().await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "OK after the Esc key is a draft");
    daemon.process_prompt_queue().await.unwrap();
    settle_injected_writes(&mut daemon).await;
    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(), "it holds the message");
    client.write_all(b"\x7f\x7f").unwrap();
    daemon.process_client_input().await.unwrap();
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "erasing OK clears it");
    // Alt+B, read as Esc and b, moves the cursor, so Backspace after it may erase nothing.
    client.write_all(b"hi\x1bb\x7f\x7f").unwrap();
    daemon.process_client_input().await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "Alt+B leaves the draft protected");
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
    // An Esc read just before a paste reaches the pane first, so it never erases the pasted text,
    // and the pane stays held until the rest of the paste arrives, so no wake is typed between them.
    let at = Instant::now();
    client.write_all(b"\x1b").unwrap();
    daemon.process_client_input_at(at).await.unwrap();
    client.write_all(b"\x1b]777;paste;eA").unwrap();
    daemon.process_client_input_at(at).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "a paste on the way holds the pane");
    daemon.process_prompt_queue().await.unwrap();
    settle_injected_writes(&mut daemon).await;
    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(), "it holds the message");
    client.write_all(b"\x07").unwrap();
    daemon.process_client_input_at(at).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the paste after the Esc is a draft");
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
    // A key and a paste sent with a detach, then the socket's close, both reach the pane.
    client.write_all(b"a\x1b]777;paste;eA\x07\x1b]777;detach\x07").unwrap();
    drop(client);
    daemon.process_client_input().await.unwrap();
    assert!(daemon.clients.is_empty() && !daemon.shutdown.load(std::sync::atomic::Ordering::Relaxed));
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x7f", cas_mux::UserInputKind::KeyStream).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the paste reached the pane");
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
    // agy's encoded Ctrl+Y yanks text into the empty composer; its encoded Ctrl+U clears it.
    daemon.process_input(b"\x1b[121;5u").await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "an encoded yank is a draft");
    daemon.process_input(b"\x1b[117;5u").await.unwrap();
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "an encoded Ctrl+U clears it");
    // A client whose writer dropped the rest of a paste frame sends Zq next, read inside it. The
    // pane it was bound for holds the message and a viewer's open frame holds nothing; at the
    // limit both streams are retired, typing none of it and leaving the factory running.
    let sock = daemon.app.cas_dir().join("test.sock");
    let mut owner = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    daemon.accept_clients().unwrap();
    owner.write_all(b"\x1b]777;mode;select_off\x07").unwrap();
    daemon.process_client_input().await.unwrap();
    let mut viewer = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    daemon.accept_clients().unwrap();
    let at = Instant::now();
    viewer.write_all(b"\x1b]777;paste;TEVBSw").unwrap();
    daemon.process_client_input_at(at).await.unwrap();
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "a viewer's frame holds no pane");
    owner.write_all(b"\x1b]777;paste;TEVBSwZq").unwrap();
    daemon.process_client_input_at(at).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the owner's frame holds its pane");
    daemon.process_prompt_queue().await.unwrap();
    settle_injected_writes(&mut daemon).await;
    assert!(queue.message_delivery_report(id).unwrap().unwrap().delivered_at.is_none(), "it holds the message");
    daemon.process_client_input_at(at + crate::factory::daemon::PENDING_INPUT_LIMIT).await.unwrap();
    assert!(daemon.clients.is_empty() && !daemon.shutdown.load(std::sync::atomic::Ordering::Relaxed));
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the pane is released");
    // A sequence a client left unfinished ends with the wake, so the next draft still holds.
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x1b[1;", cas_mux::UserInputKind::KeyStream).await.unwrap();
    let typed = typed_once(&root, &mut daemon, body).await;
    assert!(!typed.contains("777;"), "no factory frame reached the pane: {typed:?}");
    assert!(!typed.contains("TEVB") && !typed.contains("Zq"), "no retired input reached the pane: {typed:?}");
    assert!(!daemon.app.operator_draft_hold, "the notice ends with the draft");
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"n", cas_mux::UserInputKind::KeyStream).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the next character is a draft");
    // An Interrupt ends a paste left open, so the next character is typed, not pasted.
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x15\x1b[200~ab", cas_mux::UserInputKind::KeyStream).await.unwrap();
    daemon.app.mux.break_turn(&supervisor).await.unwrap();
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"n", cas_mux::UserInputKind::KeyStream).await.unwrap();
    assert!(daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the next character is a draft");
    daemon.app.mux.get(&supervisor).unwrap()
        .deliver_user_input(b"\x7f", cas_mux::UserInputKind::KeyStream).await.unwrap();
    assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "and its length is known");
    // An Esc that ends the input at the socket's close, alone or before a detach, is the Esc key.
    let _viewer = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    for tail in [b"".as_slice(), b"\x1b]777;detach\x07"] {
        let mut client = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        daemon.accept_clients().unwrap();
        client.write_all(&[b"hi\x1b".as_slice(), tail].concat()).unwrap();
        drop(client);
        daemon.process_client_input().await.unwrap();
        assert!(!daemon.app.mux.get(&supervisor).unwrap().is_composer_dirty(), "the Esc reached the pane before {tail:?}");
    }
    assert!(!daemon.shutdown.load(std::sync::atomic::Ordering::Relaxed));
}

/// Send `input` from an attached TUI client in two writes, split at every point, each read by
/// a pass followed by a pass that reads nothing (cas-1837).
async fn read_split_everywhere(daemon: &mut FactoryDaemon, client: &mut std::os::unix::net::UnixStream, input: &[u8]) {
    use std::io::Write;
    for split in 1..input.len() {
        let at = Instant::now();
        for part in [&input[..split], &input[split..]] {
            client.write_all(part).unwrap();
            daemon.process_client_input_at(at).await.unwrap();
            daemon.process_client_input_at(at).await.unwrap();
        }
        assert!(daemon.clients.values().all(|client| client.input_buf.is_empty()),
            "{input:?} split at {split} was read whole");
    }
}

/// A store writer that holds every `ClaimForInject` job until the test grants
/// it, as the contended StoreWorker did on Nov 20: every other write behind
/// the held claim waits too.
struct StalledClaimWriter {
    sender: std::sync::Mutex<std::sync::mpsc::Sender<(&'static str, Box<dyn FnOnce() + Send>)>>,
    claims: std::sync::Arc<(std::sync::Mutex<(usize, usize)>, std::sync::Condvar)>,
}

impl StalledClaimWriter {
    fn start() -> std::sync::Arc<Self> {
        let (sender, receiver) = std::sync::mpsc::channel::<(&'static str, Box<dyn FnOnce() + Send>)>();
        let claims = std::sync::Arc::new((std::sync::Mutex::new((0, 0)), std::sync::Condvar::new()));
        let gate = std::sync::Arc::clone(&claims);
        std::thread::spawn(move || {
            for (label, job) in receiver {
                if label == "ClaimForInject" {
                    let (counts, granted) = &*gate;
                    let mut counts = counts.lock().unwrap();
                    counts.0 += 1;
                    while counts.1 < counts.0 {
                        counts = granted.wait(counts).unwrap();
                    }
                }
                job();
            }
        });
        std::sync::Arc::new(Self { sender: std::sync::Mutex::new(sender), claims })
    }

    /// Claim jobs that reached the writer and wait for a grant.
    fn held(&self) -> usize {
        let counts = self.claims.0.lock().unwrap();
        counts.0 - counts.1
    }

    fn grant_one(&self) {
        self.claims.0.lock().unwrap().1 += 1;
        self.claims.1.notify_all();
    }
}

struct StalledWriter(std::sync::Arc<StalledClaimWriter>);

impl super::jobs::WriteExecutor for StalledWriter {
    fn execute(&self, label: &'static str, job: Box<dyn FnOnce() + Send + 'static>) -> bool {
        self.0.sender.lock().unwrap().send((label, job)).is_ok()
    }
}

/// cas-9594c: keen-viper-14, Nov 20 20:06-20:14Z. The supervisor sat idle
/// while four Commander messages stayed queued: each transport claim waited
/// on the contended store writer for longer than the 10 s inject timeout, was
/// dropped as nobody's, then re-selected and re-claimed behind the same
/// writer. Replay that: every claim is held past the timeout. The operator's
/// message must be typed into the idle pane once its claim lands.
#[tokio::test(flavor = "current_thread")]
pub async fn cas_9594c_operator_message_reaches_idle_supervisor_when_claims_outlast_the_inject_timeout() {
    if !fixture_child("cas_9594c_operator_message_reaches_idle_supervisor_when_claims_outlast_the_inject_timeout") {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    daemon.teams = None;
    let cas = daemon.app.cas_dir().to_path_buf();
    // An idle Claude supervisor, as in cas_3cd4: its last turn finished and
    // its composer is empty.
    let agents = crate::store::open_agent_store(&cas).unwrap();
    let mut agent = agents.get("single-sup").unwrap();
    agent.cc_session_id = Some("idle-9594c".into());
    agent.pid = Some(std::process::id());
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
    agents.update(&agent).unwrap();
    let now = chrono::Utc::now();
    let mut epoch = crate::history::epochs::current_daemon_epoch(&now.to_rfc3339(), known_build_hash());
    epoch.pid = Some(std::process::id().into());
    use cas_store::HistoryStore;
    cas_store::SqliteHistoryStore::open(&cas).unwrap().record_epoch(&epoch).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join("idle-9594c.jsonl"), format!("{}\n{}\n",
        serde_json::json!({"type":"user","version":"2.1.318","timestamp":now-chrono::Duration::seconds(2),"message":{"role":"user","content":"Prior turn"}}),
        serde_json::json!({"type":"system","subtype":"turn_duration","timestamp":now-chrono::Duration::seconds(1)}),
    )).unwrap();
    let supervisor = daemon.app.supervisor_name().to_string();
    daemon.app.mux.get_mut(&supervisor).unwrap()
        .feed("\x1b[2J\x1b[19;1H────────────────────\r\n❯\r\n────────────────────".as_bytes()).unwrap();
    let writer = StalledClaimWriter::start();
    daemon.queue_jobs = super::prompt_queue_jobs::QueueJobs::start_with(super::jobs::LaneWiring {
        reader: None,
        writer: std::sync::Arc::new(StalledWriter(std::sync::Arc::clone(&writer))),
    });
    let stamp = cas_store::OperatorStamp {
        operator: "Daniel".into(),
        device_id: "chrome".into(),
        device_label: "Chrome on Linux".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    let needle = "operator-9594c-ping";
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let id = queue
        .enqueue_operator_message("commander:Daniel@Chrome on Linux", &supervisor, needle,
            Some(&daemon.session_name), Some("Cassy Cloud message"), None, false, None, &stamp)
        .unwrap()
        .id();
    let typed = || std::fs::read_to_string(root.path().join("input")).unwrap().contains(needle);
    for cycle in 0..3 {
        let reached = tokio::time::timeout(Duration::from_secs(5), async {
            while !typed() && writer.held() == 0 {
                daemon.process_prompt_queue().await.unwrap();
                tokio::task::yield_now().await;
            }
        }).await;
        assert!(reached.is_ok(), "cycle {cycle}: neither typed nor claimed: {:?}",
            queue.message_delivery_report(id).unwrap());
        if typed() {
            break;
        }
        // The claim waited on the writer past the inject timeout, then landed.
        daemon.queue_jobs.expire_claims(&cas, Instant::now()
            + super::prompt_queue_jobs::INJECT_OUTCOME_TIMEOUT + Duration::from_secs(1));
        writer.grant_one();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while !typed() && writer.held() == 0 {
                daemon.process_prompt_queue().await.unwrap();
                tokio::task::yield_now().await;
            }
        }).await;
    }
    assert!(typed(), "the operator message never reached the idle supervisor: {:?}",
        queue.message_delivery_report(id).unwrap());
}
