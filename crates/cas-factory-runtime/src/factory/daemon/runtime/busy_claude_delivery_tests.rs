//! cas-a1ed: a supervisor message to a busy Claude Teams worker.
//!
//! The pane-silence gate decides only when the daemon types into the pane. The
//! row's visibility at the worker's next tool boundary must not wait on it.
use super::test_mcp_hooks::test_hooks;
use std::time::{Duration, Instant};

use cas_store::PromptQueueStore;

use crate::store::{open_agent_store, open_prompt_queue_store};
use crate::factory::daemon::FactoryDaemon;

pub const WORKER: &str = "worker-a";
pub const SESSION: &str = "provision-test";

/// A Claude worker pane that is ready for input but has just printed output,
/// as a pane does throughout a working turn.
pub async fn busy_claude_worker_pane(daemon: &mut FactoryDaemon) {
    let pty = cas_mux::Pty::spawn(
        WORKER,
        cas_mux::PtyConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "printf ready; sleep 30".into()],
            cwd: Some(std::env::temp_dir()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        },
    )
    .unwrap();
    let pane = cas_mux::Pane::with_pty(
        WORKER,
        cas_mux::PaneKind::Worker,
        pty,
        24,
        80,
        cas_mux::SupervisorCli::Claude,
    )
    .unwrap();
    daemon.app.mux.set_worker_cli(cas_mux::SupervisorCli::Claude);
    daemon.app.adopt_worker_pane_for_test(pane);
    let bytes = super::provisioning_tests::await_ready_fixture_pane(daemon, WORKER).await;
    daemon.last_pane_output_bytes.insert(WORKER.into(), bytes);
    daemon.pane_silent_since.insert(WORKER.into(), Instant::now());
    assert!(daemon.app.mux.pane_ready_for_injection(WORKER));
    assert_eq!(daemon.app.harness_for(WORKER), cas_mux::SupervisorCli::Claude);
}

/// A row held behind a declined wake through a Teams copy: a failed marker is
/// told to the supervisor, and a PTY fallback is never stamped as held.
#[tokio::test]
pub async fn cas_1ba0_held_copy_stamp_failure_warns_and_a_pty_fallback_is_not_held() {
    use super::delivery::{DeliveryChannel, NudgeReport};
    for channel in [DeliveryChannel::TeamsInbox, DeliveryChannel::Pty] {
        let mut factory = BusyWorkerFactory::new(&[]).await;
        let queue = factory.queue();
        let id = queue.enqueue_with_session("supervisor", WORKER, "Decision: one runtime.", SESSION).unwrap();
        rusqlite::Connection::open(factory.cas_dir.join("cas.db")).unwrap().execute_batch(
            "CREATE TRIGGER fail_deferral BEFORE UPDATE OF deferred_inbox_at ON prompt_queue
            WHEN NEW.deferred_inbox_at IS NOT NULL
            BEGIN SELECT RAISE(FAIL, 'deferral stamp fixture failure'); END;",
        ).unwrap();
        factory.daemon.finish_direct_delivery(
            super::inject_commands::DirectDelivery {
                message_batch: Vec::new(), message_senders: Vec::new(),
                queued: queue.queued_prompt(id).unwrap().unwrap(),
                pane_target: WORKER.into(), generation: 0, wake_deferred: true,
                prior_copy_unread: false, nudge_only: false, renudge_granted: false,
                urgent_wake_probe_opened: false, delivery_started_at_utc: chrono::Utc::now(),
            },
            Ok(NudgeReport::not_attempted(cas_mux::InjectOutcome::Delivered, channel, "pane busy")),
        );
        assert!(queue.deferred_inbox_state(id).unwrap().is_none());
        let held = queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none();
        assert_eq!(held, channel == DeliveryChannel::TeamsInbox);
        let warned = queue.peek_all(20).unwrap().iter()
            .any(|row| row.prompt.contains("tool-boundary surfacing unavailable")
                && row.prompt.contains(&format!("notification_id={id}")));
        assert_eq!(warned, held);
    }
}

/// cas-02e81c1a: every input the worker's two channels carried: what was typed
/// and submitted into its pane, and the rows in its Teams inbox.
struct Receiver {
    typed: std::path::PathBuf,
    inbox: std::path::PathBuf,
}

impl Receiver {
    /// Replaces the fixture's pane with one that records its input.
    async fn attach(factory: &mut BusyWorkerFactory) -> Self {
        let typed = factory.clone_path.join("typed");
        let pty = cas_mux::Pty::spawn(WORKER, cas_mux::PtyConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "stty raw -echo; printf ready; exec cat > \"$1\"".into(),
                "fixture".into(), typed.to_str().unwrap().into()],
            cwd: Some(factory.clone_path.clone()),
            env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        factory.daemon.app.mux.add_pane(cas_mux::Pane::with_pty(
            WORKER, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Claude).unwrap());
        super::provisioning_tests::await_ready_fixture_pane(&mut factory.daemon, WORKER).await;
        while !typed.is_file() { tokio::time::sleep(Duration::from_millis(5)).await; }
        let inbox = factory.claude_config.join("teams").join(SESSION).join("inboxes").join(format!("{WORKER}.json"));
        Self { typed, inbox }
    }

    fn typed(&self) -> String { std::fs::read_to_string(&self.typed).unwrap() }

    fn teams(&self) -> Vec<String> {
        std::fs::read_to_string(&self.inbox).map_or_else(|_| Vec::new(), |text| {
            serde_json::from_str::<Vec<super::teams::InboxMessage>>(&text).unwrap()
                .into_iter().map(|message| message.text).collect()
        })
    }

    /// Model inputs that name `id`, on either channel.
    fn inputs(&self, id: i64) -> usize {
        let named = |text: &str| text.contains(&format!("message {id} from")) || text.contains(&format!("[cas #{id} "));
        self.typed().split('\r').filter(|turn| named(turn)).count()
            + self.teams().iter().filter(|text| named(text)).count()
    }

    /// Waits for the pane's reader to catch up, then checks the exact count.
    async fn expect_inputs(&self, id: i64, expected: usize) {
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while self.inputs(id) < expected { tokio::task::yield_now().await; }
        }).await;
        assert_eq!(self.inputs(id), expected, "id {id} typed {:?} teams {:?}", self.typed(), self.teams());
    }
}

/// Ten passes, with the pane reading as silent for `silent`.
async fn passes(daemon: &mut FactoryDaemon, silent: Duration) {
    for _ in 0..10 {
        let bytes = daemon.app.mux.pane_bytes_received(WORKER).unwrap();
        daemon.last_pane_output_bytes.insert(WORKER.into(), bytes);
        daemon.pane_silent_since.insert(WORKER.into(), Instant::now() - silent);
        daemon.process_prompt_queue().await.unwrap();
        super::supervisor_single_turn_tests::settle_injected_writes(daemon).await;
        // Every store write and probe read this pass started has finished.
        let cas_dir = daemon.app.cas_dir().to_path_buf();
        daemon.queue_jobs.flush_for_reexec(&cas_dir, Duration::from_secs(10)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !daemon.relay_jobs.idle() {
                daemon.drain_relay_jobs();
                tokio::task::yield_now().await;
            }
        }).await.expect("relay jobs finish");
    }
}

const BUSY: Duration = Duration::ZERO;
const IDLE: Duration = Duration::from_secs(600);

/// cas-02e81c1a: detached check 4342993 reached silent-owl-8 as a typed
/// pointer and, two seconds later, as a Teams message with the same id; the
/// worker answered both. A directed row now has one input: the worker's hook
/// while it is busy, or one typed input once it is idle.
#[tokio::test]
pub async fn a_directed_row_reaches_a_claude_teams_worker_as_one_input_cas_02e81c1a() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    let receiver = Receiver::attach(&mut factory).await;
    let queue = factory.queue();
    let send = |source: &str, body: &str, key: &str| {
        let origin = (source == "worker-check").then_some(cas_store::QueueOrigin::Daemon);
        match queue.enqueue_idempotent(source, WORKER, body, Some(SESSION), None, None, key, origin.as_ref()).unwrap() {
            cas_store::EnqueueIdempotentResult::Created(id) => id,
            other => panic!("{other:?}"),
        }
    };
    let turn_started = chrono::Utc::now() - chrono::Duration::minutes(20);
    let mut sent = Vec::new();

    for (source, body) in [
        ("worker-check", "Detached job a1 exited with 101: 2 failed."),
        ("worker-check", "Detached job a2 exited with 0: 14 passed."),
        ("supervisor", "Rebase onto the epic tip."),
    ] {
        // Busy: nothing is sent, and the next tool boundary shows the body.
        let busy = send(source, body, &format!("busy {body}"));
        passes(&mut factory.daemon, BUSY).await;
        receiver.expect_inputs(busy, 0).await;
        let shown = queue.surface_unseen_for_recipient_delivered_after(WORKER, Some(SESSION), 10, turn_started).unwrap();
        assert_eq!(shown.iter().map(|row| (row.id, row.prompt.as_str())).collect::<Vec<_>>(), [(busy, body)]);
        passes(&mut factory.daemon, IDLE).await;
        // A row its hook showed starts no turn.
        receiver.expect_inputs(busy, 0).await;

        // Idle: one typed pointer, which the turn-start hook expands.
        let idle = send(source, body, &format!("idle {body}"));
        passes(&mut factory.daemon, IDLE).await;
        receiver.expect_inputs(idle, 1).await;
        sent.extend([(busy, 0), (idle, 1)]);
        assert!(receiver.teams().is_empty());
        let expanded = queue.surface_wake_named_for_recipient(WORKER, Some(SESSION), &[idle]).unwrap();
        assert_eq!(expanded.iter().map(|row| row.prompt.as_str()).collect::<Vec<_>>(), [body]);
    }

    // A body too long for any hook is typed whole, once.
    let long = "One numbered detail of the brief. ".repeat(320);
    let long_id = send("supervisor", &long, "long");
    passes(&mut factory.daemon, IDLE).await;
    receiver.expect_inputs(long_id, 1).await;
    assert_eq!(receiver.typed().matches(long.trim()).count(), 1);
    assert!(receiver.teams().is_empty());

    // A draft is left alone; the row waits for the composer.
    let drafted = send("supervisor", "Check the flaky test.", "draft");
    factory.daemon.app.mux.get(WORKER).unwrap()
        .deliver_user_input(b"half a thought", cas_mux::UserInputKind::KeyStream).await.unwrap();
    passes(&mut factory.daemon, IDLE).await;
    receiver.expect_inputs(drafted, 0).await;
    assert!(queue.queued_prompt(drafted).unwrap().unwrap().processed_at.is_none());
    factory.daemon.app.mux.get(WORKER).unwrap()
        .deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
    passes(&mut factory.daemon, IDLE).await;
    receiver.expect_inputs(drafted, 1).await;
    // The pane is read in order, so by now a late repeat would show.
    for (id, expected) in sent { receiver.expect_inputs(id, expected).await; }
    receiver.expect_inputs(long_id, 1).await;
}

/// cas-02e81c1a: typing proves nothing was read. An idle worker that starts no
/// turn is typed one more pointer. After a daemon restart the durable sweep
/// sends each unread body once, including one too long for any hook, and never
/// one the worker read.
#[tokio::test]
pub async fn a_lost_check_pointer_is_recovered_live_and_after_a_restart_cas_02e81c1a() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    let receiver = Receiver::attach(&mut factory).await;
    let queue = factory.queue();
    let body = "Detached job b1 exited with 0: 14 passed.";
    let cas_store::EnqueueIdempotentResult::Created(id) = queue
        .enqueue_idempotent("worker-check", WORKER, body, Some(SESSION), None, None, "lost", Some(&cas_store::QueueOrigin::Daemon))
        .unwrap() else { panic!() };
    passes(&mut factory.daemon, IDLE).await;
    receiver.expect_inputs(id, 1).await;
    assert_eq!(queue.recipient_receipt(id, WORKER).unwrap().map(cas_store::SurfacingSource::is_surfaced), Some(false));
    let detail = "One numbered detail of the brief. ".repeat(320);
    let lost_brief = format!("Lost brief. {detail}");
    let [long, read] = [lost_brief.clone(), format!("Read brief. {detail}")].map(|brief|
        queue.enqueue_with_session("supervisor", WORKER, &brief, SESSION).unwrap());
    passes(&mut factory.daemon, IDLE).await;

    // An idle transcript with no turn since the delivery.
    factory.write_transcript(&format!("{}\n", serde_json::json!({"type": "system", "subtype": "turn_duration",
        "timestamp": chrono::Utc::now() - chrono::Duration::minutes(5)})));

    // A long body that went out as a Teams copy instead.
    let copied = queue.enqueue_with_session("supervisor", WORKER, &format!("Copied brief. {detail}"), SESSION).unwrap();
    assert!(queue.claim_recipient_transport(copied, WORKER).unwrap());
    factory.daemon.finish_direct_delivery(
        super::inject_commands::DirectDelivery {
            message_batch: Vec::new(), message_senders: Vec::new(),
            queued: queue.queued_prompt(copied).unwrap().unwrap(),
            pane_target: WORKER.into(), generation: 0, wake_deferred: false,
            prior_copy_unread: false, nudge_only: false, renudge_granted: false,
            urgent_wake_probe_opened: false, delivery_started_at_utc: chrono::Utc::now(),
        },
        Ok(super::delivery::NudgeReport {
            outcome: cas_mux::InjectOutcome::Delivered, channel: super::delivery::DeliveryChannel::TeamsInbox,
            wake: cas_store::WakeAttempt::Fired, wake_detail: None,
        }),
    );
    for (lost, inputs) in [(id, 2), (long, 2), (copied, 1)] {
        factory.daemon.normal_delivery_probes.get_mut(&lost).expect("a typed row is watched").next_check_at = Some(Instant::now());
        passes(&mut factory.daemon, IDLE).await;
        receiver.expect_inputs(lost, inputs).await;
        // The next retry waits for this one's submit.
        while !receiver.typed().ends_with('\r') { tokio::time::sleep(Duration::from_millis(5)).await; }
        passes(&mut factory.daemon, IDLE).await;
    }
    for (row, expected) in [(id, 2), (long, 2), (read, 1)] { receiver.expect_inputs(row, expected).await; }
    // What the turn-start hook records for a prompt that carries the body.
    queue.surface_wake_named_for_recipient(WORKER, Some(SESSION), &[read]).unwrap();

    // Restart: a new daemon has no probe, only the stored receipt.
    drop(factory.daemon);
    for socket in ["test.sock", "gui.sock"] { std::fs::remove_file(factory.cas_dir.join(socket)).unwrap(); }
    let mut restarted = super::provisioning_tests::daemon(&factory.cas_dir);
    restarted.teams = Some(super::teams::TeamsManager::new(SESSION));
    restarted.app.add_worker_name_for_test(WORKER);
    rusqlite::Connection::open(factory.cas_dir.join("cas.db")).unwrap().execute(
        "UPDATE prompt_queue_recipient_seen SET seen_at = ?1",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(4)).to_rfc3339()]).unwrap();
    for _ in 0..2 { restarted.fallback_unsurfaced_teams_pointers(queue.as_ref()).await; }
    let teams = receiver.teams();
    assert_eq!(teams.len(), 2, "{teams:?}");
    assert!(teams.iter().any(|text| text.contains(body)));
    assert!(teams.iter().any(|text| text.contains(lost_brief.trim())));
}

/// cas-02e81c1a: a check that ends, or a peer message that arrives, after the
/// worker's last tool call has no hook left to show it. The worker still holds
/// its task and its parked pane keeps repainting, so only the turn end in its
/// transcript can wake it, however many wakes were declined before.
#[tokio::test]
pub async fn a_row_parked_at_the_end_of_a_turn_wakes_a_repainting_worker_cas_02e81c1a() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    let receiver = Receiver::attach(&mut factory).await;
    let queue = factory.queue();
    let line = |value: serde_json::Value| format!("{value}\n");
    let started = chrono::Utc::now() - chrono::Duration::minutes(1);
    let turn = line(serde_json::json!({"type": "user", "timestamp": started, "message": {"role": "user", "content": "build it"}}))
        + &line(serde_json::json!({"type": "assistant", "timestamp": started, "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}}));
    factory.write_transcript(&turn);
    let cas_store::EnqueueIdempotentResult::Created(check) = queue
        .enqueue_idempotent("worker-check", WORKER, "Detached job c1 exited with 101.", Some(SESSION), None, None, "end", Some(&cas_store::QueueOrigin::Daemon))
        .unwrap() else { panic!() };
    let peer = queue.enqueue_with_session("peer-worker", WORKER, "Schema agreed: v2 columns.", SESSION).unwrap();
    let recheck_now = |factory: &BusyWorkerFactory| {
        rusqlite::Connection::open(factory.cas_dir.join("cas.db")).unwrap()
            .execute("UPDATE prompt_queue SET next_attempt_at = NULL", []).unwrap();
    };
    // More declined wakes than the budget, all inside the turn.
    for _ in 0..5 {
        recheck_now(&factory);
        passes(&mut factory.daemon, BUSY).await;
    }
    for row in [check, peer] { receiver.expect_inputs(row, 0).await; }

    factory.write_transcript(&(turn + &line(serde_json::json!({"type": "system", "subtype": "turn_duration", "timestamp": chrono::Utc::now()}))));
    let deadline = Instant::now() + Duration::from_secs(20);
    while [check, peer].iter().any(|row| receiver.inputs(*row) == 0) && Instant::now() < deadline {
        recheck_now(&factory);
        passes(&mut factory.daemon, BUSY).await;
    }
    for row in [check, peer] { receiver.expect_inputs(row, 1).await; }
}

fn stalled_events(cas_dir: &std::path::Path) -> Vec<crate::factory::director::DirectorEvent> {
    use crate::factory::director::{DirectorData, DirectorEvent, DirectorEventDetector};
    let data = DirectorData::load_with_git(cas_dir, None, false).unwrap();
    let mut detector = DirectorEventDetector::new(vec![WORKER.into()], "supervisor".into());
    detector.set_stall_threshold_secs(300);
    detector.initialize(&data);
    detector
        .detect_changes_at(&data, None, Instant::now(), chrono::Utc::now())
        .into_iter()
        .filter(|event| matches!(event, DirectorEvent::WorkerStalled { .. }))
        .collect()
}

/// `worker_activity` events the wake gate recorded for the worker.
fn gate_activity_events(cas_dir: &std::path::Path) -> i64 {
    rusqlite::Connection::open(cas_dir.join("cas.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM events WHERE event_type = 'worker_activity' AND session_id = 'worker-id'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// A factory with one busy Claude worker on a 30-minute-old task whose last
/// recorded activity is that old, so the stall detector reports it.
pub struct BusyWorkerFactory {
    pub _root: tempfile::TempDir,
    pub claude_config: std::path::PathBuf,
    pub cas_dir: std::path::PathBuf,
    pub clone_path: std::path::PathBuf,
    pub daemon: FactoryDaemon,
    pub _env: crate::test_env_guard::TestEnvGuard,
}

impl BusyWorkerFactory {
    pub async fn new(env: &[(&str, Option<&str>)]) -> Self {
        use cas_store::EventStore;
        let root = tempfile::tempdir().unwrap();
        let claude_config = root.path().join("claude-config");
        std::fs::create_dir_all(claude_config.join("teams").join(SESSION).join("inboxes")).unwrap();
        let mut vars = vec![("CLAUDE_CONFIG_DIR", claude_config.to_str())];
        vars.extend_from_slice(env);
        let env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&vars);
        let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
        let clone_path = root.path().join("worker-clone");
        std::fs::create_dir_all(&clone_path).unwrap();
        let mut worker = cas_types::Agent::new_with_role(
            "worker-id".into(),
            WORKER.into(),
            cas_types::AgentRole::Worker,
        );
        worker.factory_session = Some(SESSION.into());
        worker
            .metadata
            .insert("clone_path".into(), clone_path.to_string_lossy().into_owned());
        let agents = open_agent_store(&cas_dir).unwrap();
        agents.register(&worker).unwrap();
        let mut supervisor = cas_types::Agent::new_with_role(
            "supervisor-id".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some(SESSION.into());
        agents.register(&supervisor).unwrap();
        let mut task = cas_types::Task::new("cas-busy".into(), "long build".into());
        task.status = cas_types::TaskStatus::InProgress;
        // Task assignees are agent names.
        task.assignee = Some(WORKER.into());
        crate::store::open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
        let mut note = cas_types::Event::new(
            cas_types::EventType::TaskNoteAdded,
            cas_types::EventEntityType::Task,
            "cas-busy",
            "started the build",
        )
        .with_session(&worker.id);
        note.created_at = chrono::Utc::now() - chrono::Duration::minutes(30);
        cas_store::SqliteEventStore::open(&cas_dir).unwrap().record(&note).unwrap();

        let mut daemon = super::provisioning_tests::daemon(&cas_dir);
        busy_claude_worker_pane(&mut daemon).await;
        daemon.teams = Some(super::teams::TeamsManager::new(SESSION));
        // The daemon's director view knows the registered, working worker.
        daemon.app.set_director_data_for_test(
            crate::factory::director::DirectorData::load_with_git(&cas_dir, None, false).unwrap(),
        );
        Self { _root: root, claude_config, cas_dir, clone_path, daemon, _env: env }
    }

    fn write_transcript(&self, lines: &str) {
        let slug = crate::factory_context_reset::claude_project_slug(&self.clone_path.to_string_lossy());
        let dir = self.claude_config.join("projects").join(slug);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("worker-id.jsonl"), lines).unwrap();
    }

    /// The worker's transcript shows a tool call that has not come back.
    pub fn tool_call_in_flight(&self) {
        self.write_transcript(
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"build it\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_build\",\"name\":\"Bash\",\"input\":{}}]}}\n",
            ),
        );
    }

    pub fn queue(&self) -> std::sync::Arc<dyn PromptQueueStore> {
        open_prompt_queue_store(&self.cas_dir).unwrap()
    }
}

/// cas-d5ab (communication contract v2, P2.3): a wake-gate decline for a tool
/// call in flight is evidence that the worker is working. In session
/// cassy-swift-gazelle-77 the director raised worker_stalled 16496 for
/// subtle-gopher-35 while the gate was declining 4185905 for that very
/// worker. The decline now records worker activity through cas-7156's
/// per-worker recorder, so the stall detector does not fire.
#[tokio::test]
pub async fn ct2_p2_gate_decline_counts_as_activity() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    factory.tool_call_in_flight();
    assert!(
        !stalled_events(&factory.cas_dir).is_empty(),
        "control: with only stale activity the worker reads as stalled"
    );
    let queue = factory.queue();
    let id = queue
        .enqueue_with_session("supervisor", WORKER, "status check", SESSION)
        .unwrap();
    factory.daemon.process_prompt_queue().await.unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert!(report.wake_attempt_detail.is_some());
    assert_eq!(gate_activity_events(&factory.cas_dir), 1);
    let stalls = stalled_events(&factory.cas_dir);
    assert!(stalls.is_empty(), "a tool-call gate decline is activity: {stalls:?}");
}

/// cas-d5ab review H1: a pane that is merely not silent is not activity. A
/// spinner keeps a hung worker's pane noisy, and counting it would hide the
/// stall cas-9bf6 exists to report.
#[tokio::test]
pub async fn a_noisy_pane_decline_is_not_activity_and_the_stall_still_reports() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    let queue = factory.queue();
    let id = queue
        .enqueue_with_session("supervisor", WORKER, "status check", SESSION)
        .unwrap();
    factory.daemon.process_prompt_queue().await.unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert!(report.wake_attempt_detail.is_some());
    assert_eq!(gate_activity_events(&factory.cas_dir), 0);
    assert!(!stalled_events(&factory.cas_dir).is_empty(), "the hung worker is still reported");
}

/// cas-d5ab review H1: the stall nudge's own gate decline is never activity,
/// or `withdraw_resumed_stall_nudge` would supersede the nudge as "activity
/// resumed" and the stall would never reach the supervisor.
#[tokio::test]
pub async fn a_stall_nudges_own_decline_never_withdraws_it() {
    let mut factory = BusyWorkerFactory::new(&[]).await;
    factory.tool_call_in_flight();
    let nudge = super::delivery::enqueue_worker_stall_nudge(
        &factory.cas_dir,
        SESSION,
        WORKER,
        "cas-busy",
        "quiet for 30 minutes",
        chrono::Utc::now() - chrono::Duration::minutes(30),
    )
    .unwrap();
    factory.daemon.process_prompt_queue().await.unwrap();
    assert_eq!(gate_activity_events(&factory.cas_dir), 0);
    let row = factory.queue().queued_prompt(nudge).unwrap().unwrap();
    assert!(row.processed_at.is_none(), "the busy hold keeps the nudge, never supersedes it");
}

/// cas-d5ab: only an observed tool call in flight counts as activity.
#[test]
pub fn only_a_tool_call_in_flight_counts_as_activity() {
    use super::queue_and_events::{ToolCallEvidence, WakeDecision, gate_decline_activity};
    let deny = WakeDecision::deny_for_test;
    assert_eq!(
        gate_decline_activity(deny("recipient has a tool call in flight"), ToolCallEvidence::InFlight),
        Some("tool call in flight")
    );
    for (reason, evidence) in [
        ("pane has not been silent long enough", ToolCallEvidence::Idle),
        ("no transcript evidence and the pane has not been silent long enough", ToolCallEvidence::Unknown),
        ("operator has an unsubmitted draft in the composer", ToolCallEvidence::Idle),
        ("pane is not ready for injection yet", ToolCallEvidence::Unknown),
        ("no wake slot left this pass (a supervisor wake already fired)", ToolCallEvidence::Idle),
    ] {
        assert_eq!(gate_decline_activity(deny(reason), evidence), None, "{reason}");
    }
}
