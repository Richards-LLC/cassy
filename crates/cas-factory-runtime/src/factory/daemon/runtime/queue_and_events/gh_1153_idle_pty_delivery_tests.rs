use super::{NORMAL_DELIVERY_OBSERVE_WINDOW, NormalDeliveryProbe};
use super::subdir_test_hooks::subdir_hooks;
use crate::factory::daemon::mcp_hooks::Liveness;
use cas_mux::{InjectOutcome, Pane, PaneKind, Pty, PtyConfig, SupervisorCli};
use cas_types::{Agent, AgentRole};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const WORKER: &str = "idle-codex-1153";

fn rfc3339(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn turn_event(kind: &str, turn: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "timestamp": rfc3339(at),
            "type": "event_msg",
            "payload": {"type": kind, "turn_id": turn},
        })
    )
}

/// An idle Codex worker: its last turn completed before the delivery.
fn write_idle_rollout(account: &Path, clone: &Path) -> PathBuf {
    let rollout = account
        .join("sessions/2026/10/09")
        .join("rollout-2026-10-09T12-00-00-gh1153.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    let now = chrono::Utc::now();
    let meta = serde_json::json!({
        "timestamp": rfc3339(now - chrono::Duration::seconds(90)),
        "type": "session_meta",
        "payload": {
            "session_id": "019f84af-3121-7950-ba14-b01db2da1153",
            "cwd": clone.to_str().unwrap(),
            "originator": "codex-tui",
            "source": "cli",
            "thread_source": "user",
        },
    });
    let mut body = format!("{meta}\n");
    body.push_str(&turn_event(
        "task_started",
        "idle-turn",
        now - chrono::Duration::seconds(60),
    ));
    body.push_str(&turn_event(
        "task_complete",
        "idle-turn",
        now - chrono::Duration::seconds(50),
    ));
    std::fs::write(&rollout, body).unwrap();
    rollout
}

fn register_agents(cas_dir: &Path, account: &Path, clone: &Path) {
    let store = crate::store::open_agent_store(cas_dir).unwrap();
    let mut worker = Agent::new_with_role(
        "gh1153-worker-id".to_string(),
        WORKER.to_string(),
        AgentRole::Worker,
    );
    worker
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    worker.metadata.insert(
        "clone_path".to_string(),
        clone.to_str().unwrap().to_string(),
    );
    worker.metadata.insert(
        "worker_account_dir".to_string(),
        account.to_str().unwrap().to_string(),
    );
    worker.factory_session = Some("provision-test".into());
    store.register(&worker).unwrap();
    let mut supervisor = Agent::new_with_role(
        "gh1153-supervisor-id".to_string(),
        "test-supervisor".to_string(),
        AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("provision-test".into());
    store.register(&supervisor).unwrap();
}

/// A pane whose child never reads input: the kernel still echoes what
/// Cassy types, so pane output grows while no turn ever starts.
fn idle_echo_pane() -> Pane {
    let config = PtyConfig {
        command: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'gh1153-ready\\n'; exec sleep 60".to_string(),
        ],
        cwd: Some(std::env::temp_dir()),
        env: vec![],
        env_remove: vec![],
        rows: 24,
        cols: 80,
    };
    let pty = Pty::spawn(WORKER, config).expect("spawn real pty");
    Pane::with_pty(WORKER, PaneKind::Worker, pty, 24, 80, SupervisorCli::Codex)
        .expect("wrap pty in pane")
}

async fn drain_for(daemon: &mut crate::factory::daemon::FactoryDaemon, span: Duration) {
    let deadline = Instant::now() + span;
    while Instant::now() < deadline {
        let _ = daemon.app.mux.poll_batch();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    daemon: crate::factory::daemon::FactoryDaemon,
    queue: std::sync::Arc<dyn cas_store::PromptQueueStore>,
    rollout: PathBuf,
    row: i64,
}

/// Deliver one normal message over the real PTY to an idle worker and
/// open the watchdog probe exactly as the delivery arm does, aged so its
/// first observe window has elapsed.
async fn deliver_to_idle_worker() -> Fixture {
    deliver_to_idle_worker_from("supervisor", None).await
}

async fn deliver_to_idle_worker_from(source: &str, origin: Option<&cas_store::QueueOrigin>) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let cas_dir = tmp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    let account = tmp.path().join("codex-account");
    let clone = tmp.path().join("worktrees").join(WORKER);
    std::fs::create_dir_all(&clone).unwrap();
    let rollout = write_idle_rollout(&account, &clone);
    register_agents(&cas_dir, &account, &clone);

    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    daemon.app.mux.add_pane(idle_echo_pane());
    let banner = Instant::now() + Duration::from_secs(5);
    while daemon.app.mux.pane_bytes_received(WORKER).unwrap_or(0) == 0
        && Instant::now() < banner
    {
        drain_for(&mut daemon, Duration::from_millis(50)).await;
    }

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let prompt = "You have been assigned a new task: cas-1153. Start it now.";
    let row = match queue.enqueue_idempotent(source, WORKER, prompt, Some("provision-test"),
        None, None, "watchdog-fixture", origin).unwrap() {
        cas_store::EnqueueIdempotentResult::Created(id) => id,
        _ => unreachable!(),
    };
    let delivered_at_utc = chrono::Utc::now();
    let bytes_at_delivery = daemon.app.mux.pane_bytes_received(WORKER).unwrap();
    let outcome = daemon.app.mux.inject(WORKER, prompt).await.unwrap();
    assert_eq!(outcome, InjectOutcome::Delivered);
    queue.mark_transport_delivered(row).unwrap();
    // Past the Codex 500ms submit CR, draining like the daemon loop.
    drain_for(&mut daemon, Duration::from_millis(800)).await;
    let bytes_now = daemon.app.mux.pane_bytes_received(WORKER).unwrap();
    assert!(
        bytes_now >= bytes_at_delivery + prompt.len() as u64,
        "precondition: the PTY echo alone grew pane output ({bytes_at_delivery} -> {bytes_now}), \
         the signal the old watchdog mistook for a surfaced message"
    );

    daemon.normal_delivery_probes.insert(
        row,
        NormalDeliveryProbe {
            source: source.into(),
            pane: WORKER.to_string(),
            target: WORKER.to_string(),
            bytes_at_delivery,
            delivered_at: Instant::now()
                .checked_sub(NORMAL_DELIVERY_OBSERVE_WINDOW)
                .unwrap(),
            delivered_at_utc,
            prompt: prompt.to_string(),
            nudge_sent_at: None,
            nudges: 0,
            next_check_at: None,
            startup_pane: None,
        },
    );
    Fixture {
        _tmp: tmp,
        daemon,
        queue,
        rollout,
        row,
    }
}

// app-test #[tokio::test]
pub async fn cas_47cb_completion_watchdog_keeps_sender_and_delivery_facts() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (source, origin) in [
        ("worker-check", Some(cas_store::QueueOrigin::Daemon)),
        ("worker-check", None),
        ("peer-1782", None),
    ] {
        let Fixture { _tmp, mut daemon, queue, row, .. } =
            deliver_to_idle_worker_from(source, origin.as_ref()).await;
        let before = queue.message_delivery_report(row).unwrap().unwrap();
        daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
        if origin == Some(cas_store::QueueOrigin::Daemon) {
            assert!(!daemon.normal_delivery_probes.contains_key(&row));
            let after = queue.message_delivery_report(row).unwrap().unwrap();
            assert_eq!(after.wake_attempt, before.wake_attempt);
            assert_eq!(after.delivered_at, before.delivered_at);
            assert!(queue.queued_prompt(row).unwrap().unwrap().acked_at.is_none());
        } else {
            assert_eq!(daemon.normal_delivery_probes[&row].nudges, 1);
            // Sender IDs are machine identities, not a pin on human wording.
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let _ = daemon.app.mux.poll_batch();
                let screen = daemon.app.mux.get(WORKER).unwrap().dump_viewport().unwrap();
                if screen.contains(source) { break; }
                assert!(Instant::now() < deadline, "missing sender ID {source} in PTY delivery");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
}

// app-test #[tokio::test]
pub async fn gh_1163_executing_long_turn_waits_without_a_nudge_or_relay() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        rollout,
        row,
    } = deliver_to_idle_worker().await;
    let delivery = daemon.normal_delivery_probes[&row].delivered_at_utc;
    let mut body = std::fs::read_to_string(&rollout).unwrap();
    body.push_str(&turn_event(
        "task_started",
        "delivered-turn",
        delivery - chrono::Duration::seconds(1),
    ));
    // The turn start falls outside the bounded transcript tail during a long turn.
    body.push_str(&format!(
        "{}\n",
        serde_json::json!({"padding": "x".repeat(300_000)})
    ));
    body.push_str(&format!(
        "{}\n",
        serde_json::json!({
            "timestamp": rfc3339(chrono::Utc::now()),
            "type": "response_item",
            "payload": {"type": "message", "role": "assistant", "phase": "analysis",
                "content": [{"type": "output_text", "text": "Working on the task"}]}
        })
    ));
    std::fs::write(&rollout, body).unwrap();
    assert_eq!(
        crate::factory::director::idle_worker_liveness(daemon.app.cas_dir(), WORKER)
            .unwrap()
            .state,
        Liveness::Executing
    );

    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    assert_ne!(
        queue
            .message_delivery_report(row)
            .unwrap()
            .unwrap()
            .wake_attempt,
        cas_store::WakeAttempt::Fired,
        "executing workers must not be nudged"
    );
    daemon
        .normal_delivery_probes
        .get_mut(&row)
        .unwrap()
        .next_check_at = Some(Instant::now());
    // Also cover a probe whose retry was sent before the worker became busy.
    daemon
        .normal_delivery_probes
        .get_mut(&row)
        .unwrap()
        .nudge_sent_at = Some(Instant::now());
    daemon.normal_delivery_probes.get_mut(&row).unwrap().nudges = super::NORMAL_DELIVERY_MAX_NUDGES;
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_ne!(
        report.wake_attempt,
        cas_store::WakeAttempt::Failed,
        "executing workers must never be reported as stalled"
    );
    assert!(
        daemon.normal_delivery_probes.contains_key(&row),
        "wait for the busy turn boundary"
    );
    assert!(
        queue
            .peek_all(20)
            .unwrap()
            .iter()
            .all(|queued| !queued.prompt.contains("worker_delivery_stalled"))
    );
}

/// GH #1687: the original message has already left the recipient's
/// unread inbox, but no authored reply or new harness turn exists. The
/// pending watchdog must retire instead of typing another empty-inbox wake.
// app-test #[tokio::test]
pub async fn empty_inbox_stops_delivery_watchdog_but_new_mail_wakes_cas_40ed() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for target in [WORKER, "supervisor"] {
        for receipt in ["ack", "poll", "hook"] {
            let Fixture { _tmp, mut daemon, queue, row, .. } = deliver_to_idle_worker().await;
            let mut probe = daemon.normal_delivery_probes[&row].clone();
            let source = if target == WORKER { "supervisor" } else { "worker-b" };
            if target != WORKER {
                rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db")).unwrap()
                    .execute("UPDATE prompt_queue SET source=?, target=? WHERE id=?", rusqlite::params![source, target, row]).unwrap();
                probe.target = target.into();
                probe.source = source.into();
                daemon.normal_delivery_probes.insert(row, probe.clone());
            }
            match receipt {
                "ack" => queue.ack(row).unwrap(),
                "poll" => assert_eq!(queue.poll_unseen_for_recipient(target, Some("provision-test"), 10).unwrap().len(), 1),
                "hook" => assert_eq!(queue.surface_unseen_for_recipient(target, Some("provision-test"), 10).unwrap().len(), 1),
                _ => unreachable!(),
            }
            assert_eq!(queue.count_unseen_for_recipient(target, Some("provision-test")).unwrap(), 0);
            for _ in 0..3 {
                if let Some(current) = daemon.normal_delivery_probes.get_mut(&row) {
                    current.next_check_at = Some(Instant::now());
                }
                daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
                assert!(!daemon.normal_delivery_probes.contains_key(&row), "{target} {receipt}: drained mail still has a delivery wake probe");
            }
            // A new directed request owns its own undelivered wake;
            // retiring the old notification cannot mute it. Repeated
            // worker reports with identical bodies are intentionally deduped.
            probe.prompt.push_str(" New directed request.");
            let next = queue.enqueue_with_session(source, target, &probe.prompt, "provision-test").unwrap();
            assert_ne!(next, row);
            queue.mark_transport_delivered(next).unwrap();
            probe.delivered_at_utc = chrono::Utc::now();
            probe.next_check_at = Some(Instant::now());
            daemon.normal_delivery_probes.insert(next, probe);
            daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
            assert_eq!(daemon.normal_delivery_probes.get(&next).unwrap_or_else(|| panic!("{target} {receipt}: fresh directed mail lost its probe")).nudges, 1);
            assert_eq!(queue.message_delivery_report(next).unwrap().unwrap().wake_attempt, cas_store::WakeAttempt::Fired);
        }
    }
}

// app-test #[tokio::test]
pub async fn gh_1163_outbound_reply_after_delivery_retires_the_watchdog() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        row,
        ..
    } = deliver_to_idle_worker().await;
    // Activity is worker-level evidence even when addressed to a different peer,
    // and remains evidence after the transport drains it.
    let reply = queue
        .enqueue_with_session(WORKER, "reviewer", "Interim findings", "provision-test")
        .unwrap();
    queue.mark_processed(reply).unwrap();
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    assert!(!daemon.normal_delivery_probes.contains_key(&row));
    assert_ne!(
        queue
            .message_delivery_report(row)
            .unwrap()
            .unwrap()
            .wake_attempt,
        cas_store::WakeAttempt::Fired,
        "recipient activity must not trigger a nudge"
    );
    assert_eq!(
        queue
            .message_delivery_report(row)
            .unwrap()
            .unwrap()
            .confirmation_source,
        cas_store::ConfirmationSource::Unconfirmed,
        "activity is watchdog evidence, not an explicit message acknowledgement"
    );
}

fn record_note(cas_dir: &Path, author: &str, at: chrono::DateTime<chrono::Utc>) {
    let mut event = cas_types::Event::new(
        cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task,
        "cas-1153",
        "Interim findings",
    )
    .with_session(author);
    event.created_at = at;
    crate::store::open_event_store(cas_dir)
        .unwrap()
        .record(&event)
        .unwrap();
}

// app-test #[tokio::test]
pub async fn gh_1163_recipient_note_after_delivery_retires_the_watchdog() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        row,
        ..
    } = deliver_to_idle_worker().await;
    record_note(daemon.app.cas_dir(), "gh1153-worker-id", chrono::Utc::now());
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    assert!(!daemon.normal_delivery_probes.contains_key(&row));
    assert_ne!(
        queue
            .message_delivery_report(row)
            .unwrap()
            .unwrap()
            .wake_attempt,
        cas_store::WakeAttempt::Fired
    );
    assert_eq!(
        queue
            .message_delivery_report(row)
            .unwrap()
            .unwrap()
            .confirmation_source,
        cas_store::ConfirmationSource::Unconfirmed
    );
}

// app-test #[tokio::test]
pub async fn idle_pty_recipient_without_a_turn_is_nudged_then_reported_not_delivered() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_SESSION",
        "provision-test",
    )]);
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        row,
        ..
    } = deliver_to_idle_worker().await;

    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(
        report.wake_attempt,
        cas_store::WakeAttempt::Fired,
        "echo growth must not retire the watchdog: no turn started, so one normal \
         nudge is owed (detail: {:?})",
        report.wake_attempt_detail
    );
    assert!(report.wake_attempt_detail.is_some());
    let probe = daemon
        .normal_delivery_probes
        .get(&row)
        .expect("the probe stays open after the nudge");
    assert!(probe.nudge_sent_at.is_some());

    assert_eq!(probe.nudges, 1);

    // cas-badb: every nudge lands only as echo until they run out.
    drain_for(&mut daemon, Duration::from_millis(800)).await;

    // cas-765e: a repeat with nothing changed since that nudge types
    // nothing; it is one inbox-only state row, not a second wake.
    let nudged_at = report.wake_attempt_at;
    daemon.normal_delivery_probes.get_mut(&row).unwrap().next_check_at =
        Instant::now().checked_sub(Duration::from_secs(1));
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(report.wake_attempt_at, nudged_at, "an unchanged repeat types no second nudge");
    let unchanged: Vec<_> = queue
        .peek_all(30)
        .unwrap()
        .into_iter()
        .filter(|queued| queued.source == "delivery-watchdog-unchanged")
        .collect();
    assert_eq!(unchanged.len(), 1, "the repeat is recorded as state");
    assert_eq!(unchanged[0].target, WORKER);
    assert_eq!(
        queue.queued_prompt(unchanged[0].id).unwrap().unwrap().kind.as_deref(),
        Some("state:delivery-watchdog-unchanged"),
        "inbox-only: it must not wake the recipient"
    );
    assert_eq!(daemon.normal_delivery_probes.get(&row).unwrap().nudges, 2);

    let probe = daemon.normal_delivery_probes.get_mut(&row).unwrap();
    probe.nudges = super::NORMAL_DELIVERY_MAX_NUDGES;
    probe.next_check_at = Instant::now().checked_sub(Duration::from_secs(1));
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;

    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(report.wake_attempt, cas_store::WakeAttempt::Failed);
    assert_eq!(report.wake, cas_store::ObservationStatus::Unobserved);
    assert_eq!(
        report.wake_attempt_detail,
        Some(super::normal_delivery_watchdog_flag_detail(super::NormalDeliveryTurnEvidence::NoTurn, false, true)),
        "the flag after a typed nudge says it followed that nudge"
    );
    let narrative = subdir_hooks().wake_attempt_narrative(report.wake_attempt, report.wake);
    assert!(
        narrative.contains("FAILED wake")
            && narrative.contains("no message-specific turn receipt is recorded")
            && !narrative.contains("was injected into a turn"),
        "message_status must report the failed wake without inventing a recipient turn: {narrative}"
    );
    assert!(!daemon.normal_delivery_probes.contains_key(&row));
    let relays = queue.peek_all(20).unwrap();
    assert_eq!(
        relays
            .iter()
            .filter(|queued| queued.prompt.contains("worker_delivery_stalled"))
            .count(),
        1,
        "a genuinely idle worker still reaches the supervisor"
    );
    assert!(
        relays
            .iter()
            .all(|queued| queued.source != "delivery-watchdog"),
        "the durable incident must not create a redundant system notice"
    );
}

/// cas-1568: Mac row 597289 logged five draft-held watchdog nudges as
/// "sent". A held nudge types nothing over the draft, is logged as the row
/// records it, stays owed, and the give-up flag says no nudge was typed.
// app-test #[tokio::test]
pub async fn draft_held_watchdog_nudges_are_never_reported_sent_cas_1568() {
    use std::sync::{Arc, Mutex};
    use tracing::instrument::WithSubscriber;
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "provision-test")]);
    let Fixture { _tmp, mut daemon, queue, row, .. } = deliver_to_idle_worker().await;
    daemon.app.mux.get(WORKER).unwrap()
        .deliver_user_input(b"draft", cas_mux::UserInputKind::KeyStream).await.unwrap();

    let output = Arc::new(Mutex::new(Vec::new()));
    let captured = output.clone();
    let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || Capture(captured.clone())).finish();
    daemon.resolve_normal_delivery_probes(queue.as_ref()).with_subscriber(subscriber).await;

    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(report.wake_attempt, cas_store::WakeAttempt::Failed, "the draft held the nudge");
    let detail = report.wake_attempt_detail.unwrap();
    let log = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert!(log.contains(&detail), "the log must say what the row records: {log}");
    let probe = daemon.normal_delivery_probes.get_mut(&row).unwrap();
    assert_eq!(probe.nudge_sent_at, None, "a held nudge is still owed");

    probe.nudges = super::NORMAL_DELIVERY_MAX_NUDGES;
    probe.next_check_at = Instant::now().checked_sub(Duration::from_secs(1));
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let flag = queue.message_delivery_report(row).unwrap().unwrap().wake_attempt_detail;
    let evidence = super::NormalDeliveryTurnEvidence::NoTurn;
    assert_eq!(flag, Some(super::normal_delivery_watchdog_flag_detail(evidence, false, false)));
    assert_ne!(flag, Some(super::normal_delivery_watchdog_flag_detail(evidence, false, true)));
    assert!(!daemon.normal_delivery_probes.contains_key(&row), "the supervisor was told instead");
}

// app-test #[tokio::test]
pub async fn idle_pty_recipient_that_takes_the_turn_retires_the_watchdog_silently() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_SESSION",
        "provision-test",
    )]);
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        rollout,
        row,
    } = deliver_to_idle_worker().await;

    let mut body = std::fs::read_to_string(&rollout).unwrap();
    body.push_str(&turn_event("task_started", "delivered-turn", chrono::Utc::now()));
    std::fs::write(&rollout, body).unwrap();

    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    assert!(
        !daemon.normal_delivery_probes.contains_key(&row),
        "a transcript turn start after delivery is the started turn"
    );
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_ne!(
        report.wake_attempt,
        cas_store::WakeAttempt::Fired,
        "a worker that took the turn must not be nudged"
    );
}

/// cas-1568: agy stamps transcript steps to the whole second, so the turn a
/// delivery started read as older than the delivery and an answered message
/// was nudged again (rows 4331621, 4331628 and 4331637: delivered at
/// 12:07:10.4, agy turn stamped 12:07:10Z). The transcript is a trimmed real
/// agy conversation, its Commander prompt moved into the delivery's second.
/// A lifecycle wake delivered later in that same second, which the turn did
/// not carry but quotes in its body, still gets its nudge.
// app-test #[tokio::test]
pub async fn agy_supervisor_turn_in_the_delivery_second_retires_the_watchdog_cas_1568() {
    use chrono::SubsecRound;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "provision-test");
    let tmp = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(tmp.path()).unwrap();
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    daemon.app.set_supervisor_cli_for_test(SupervisorCli::Agy);
    let pane = daemon.app.supervisor_name().to_string();
    let mut supervisor = Agent::new_with_role("cas1568-supervisor".into(), pane.clone(), AgentRole::Supervisor);
    supervisor.cc_session_id = Some("agy-cas1568".into());
    supervisor.factory_session = Some(daemon.session_name.clone());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&supervisor).unwrap();

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let stamp = cas_store::OperatorStamp { operator: "Alice".into(), device_id: "phone".into(),
        device_label: "phone".into(), scopes: vec!["message:send".into()], verified: true };
    let answered = queue.enqueue_operator_message("commander:Alice@phone", "supervisor", "hello",
        Some("provision-test"), None, None, false, None, &stamp).unwrap().id();
    let unanswered = queue.enqueue_with_session("lifecycle-wake:1568", "supervisor",
        "<task-lifecycle transition=\"task_awaiting_merge\"/>", "provision-test").unwrap();
    let second = (chrono::Utc::now() + chrono::Duration::seconds(1)).trunc_subsecs(0);
    let delivered = second + chrono::Duration::milliseconds(400);

    let state_dir = env.home().join(".gemini/antigravity-cli");
    let logs = state_dir.join("brain/conv-cas1568/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let transcript = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../cas-cli/tests/fixtures/agy-commander-transcript.jsonl"))
        .replace("#6274 ", &format!("#{answered} "))
        .replace("\\nhello\\n", &format!("\\n[cas #{unanswered} quoted] hello\\n"))
        .replace("2026-12-10T12:54:29Z", &second.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    std::fs::write(logs.join("transcript.jsonl"), transcript).unwrap();
    cas_pty::record_agy_conversation_in(&state_dir, "agy-cas1568", "conv-cas1568").unwrap();

    for (row, at) in [(answered, delivered), (unanswered, second + chrono::Duration::milliseconds(800))] {
        queue.mark_transport_delivered(row).unwrap();
        let queued = queue.queued_prompt(row).unwrap().unwrap();
        daemon.normal_delivery_probes.insert(row, NormalDeliveryProbe {
            source: queued.source,
            pane: pane.clone(),
            target: queued.target,
            bytes_at_delivery: 0,
            delivered_at: Instant::now().checked_sub(NORMAL_DELIVERY_OBSERVE_WINDOW).unwrap(),
            delivered_at_utc: at,
            prompt: queued.prompt,
            nudge_sent_at: None,
            nudges: 0,
            next_check_at: None,
            startup_pane: None,
        });
    }
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;

    assert!(!daemon.normal_delivery_probes.contains_key(&answered),
        "the turn stamped in the delivery's own second carried the message");
    assert_eq!(queue.message_delivery_report(answered).unwrap().unwrap().wake_attempt_detail, None,
        "an answered message gets no watchdog nudge");
    assert_eq!(daemon.normal_delivery_probes.get(&unanswered).map(|probe| probe.nudges), Some(1));
    let no_turn = super::normal_delivery_evidence_phrase(super::NormalDeliveryTurnEvidence::NoTurn);
    let detail = queue.message_delivery_report(unanswered).unwrap().unwrap().wake_attempt_detail;
    assert!(detail.as_deref().is_some_and(|detail| detail.contains(no_turn)), "{detail:?}");
}
