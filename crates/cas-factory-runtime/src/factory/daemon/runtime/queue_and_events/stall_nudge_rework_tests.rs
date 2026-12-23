use super::subdir_test_hooks::subdir_hooks;
use super::*;

pub fn fixture(id_assignee: bool) -> (tempfile::TempDir, std::path::PathBuf, cas_types::Agent, i64) {
    let root = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
    let mut worker = cas_types::Agent::new_with_role("worker-id".into(), "worker-a".into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some("provision-test".into());
    open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
    let mut task = cas_types::Task::new("cas-stall".into(), "stalled".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(if id_assignee { worker.id.clone() } else { worker.name.clone() });
    crate::store::open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
    let id = super::super::delivery::enqueue_worker_stall_nudge(&cas_dir, "provision-test", &worker.name, &task.id, "quiet", chrono::Utc::now() - chrono::Duration::seconds(900)).unwrap();
    (root, cas_dir, worker, id)
}

#[tokio::test]
pub async fn stalled_nudge_busy_closed_or_reassigned_task_withdraws_before_hold() {
    for update in ["status='closed'", "assignee='another-worker'"] {
        let (_root, cas_dir, _worker, id) = fixture(false);
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        conn.execute(&format!("UPDATE tasks SET {update} WHERE id='cas-stall'"), []).unwrap();
        daemon.process_prompt_queue().await.unwrap();
        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_some(),
            "a busy pane must not retain an obsolete task alarm: {update}");
        assert_eq!(queue.wake_gate_state(id).unwrap().0, 0);
    }
}

#[tokio::test]
pub async fn stalled_nudge_process_queue_holds_agent_id_assignee_instead_of_dropping() {
    let (_root, cas_dir, _worker, id) = fixture(true);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    daemon.process_prompt_queue().await.unwrap();
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let row = queue.queued_prompt(id).unwrap().unwrap();
    assert!(row.processed_at.is_none(), "an agent-id assignee must remain on the busy hold");
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let reason: Option<String> = conn.query_row("SELECT last_pending_reason FROM prompt_queue WHERE id = ?", [id], |r| r.get(0)).unwrap();
    assert_eq!(reason.as_deref(), Some("gated_not_ready"), "exercise the real process_queue busy path");
}

async fn make_worker_ready(daemon: &mut FactoryDaemon) {
    make_worker_ready_for(daemon, cas_mux::SupervisorCli::Codex).await;
}

pub(super) async fn make_worker_ready_for(daemon: &mut FactoryDaemon, harness: cas_mux::SupervisorCli) {
    let marker = harness.backend().ready_marker(&cas_mux::PaneKind::Worker).unwrap_or_default();
    make_worker_ready_with(daemon, harness, vec!["-c".into(), format!("printf '{marker} ready'; sleep 30")]).await;
}

pub async fn make_worker_ready_with(daemon: &mut FactoryDaemon, harness: cas_mux::SupervisorCli, args: Vec<String>) {
    let pty = cas_mux::Pty::spawn("worker-a", cas_mux::PtyConfig {
        command: "sh".into(), args,
        cwd: Some(std::env::temp_dir()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    let pane = cas_mux::Pane::with_pty("worker-a", cas_mux::PaneKind::Worker,
        pty, 24, 80, harness).unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    let bytes = super::super::provisioning_tests::await_ready_fixture_pane(daemon, "worker-a").await;
    assert!(bytes > 0);
    daemon.last_pane_output_bytes.insert("worker-a".into(), bytes);
    daemon.pane_silent_since.insert("worker-a".into(), Instant::now() - Duration::from_secs(46));
    assert!(daemon.app.mux.pane_ready_for_injection("worker-a"));
}

/// GH #2128: the other ways an actionable prompt reaches a Codex worker (its spawn
/// handoff and the respawn resume brief) wait for its tools like a wake.
/// cas-6527: an agy worker's launch turn ran on agy's built-in tools alone, so it
/// takes the same gated route; Claude keeps its launch argument.
#[tokio::test]
pub async fn codex_and_agy_workers_spawn_handoff_and_resume_brief_wait_for_their_cassy_tools() {
    use crate::factory::app::render_and_ops::epic_workers::{StartupHandoff, startup_handoff};
    assert_eq!(startup_handoff(cas_mux::SupervisorCli::Claude), StartupHandoff::LaunchArgument);
    for harness in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Agy, cas_mux::SupervisorCli::OpenCode] {
        assert_eq!(startup_handoff(harness), StartupHandoff::GatedQueue, "{harness:?} launches with no actionable prompt");
        let (_root, cas_dir, _worker, _nudge) = fixture(false);
        let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
        make_worker_ready_for(&mut daemon, harness).await;
        crate::factory_tools_ready::await_listing(&cas_dir, &daemon.session_name, "worker-a");
        let queue = open_prompt_queue_store(&cas_dir).unwrap();
        let spawn = crate::task_assignment::enqueue_spawn_message(&cas_dir, &daemon.session_name, "worker-a", "cas-1234", "your first instruction").unwrap();
        let resume = crate::factory::enqueue_context_resume_brief(&cas_dir, "supervisor", Some(&daemon.session_name), "worker-a").unwrap()
            .expect("the fixture worker holds a task, so a resume brief is queued");
        let rows = [("spawn handoff", spawn), ("resume brief", resume)];

        for _ in 0..4 {
            daemon.process_prompt_queue().await.unwrap();
            super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        }
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let transported = |row: i64| -> bool {
            let at: Option<String> = conn.query_row("SELECT transport_delivered_at FROM prompt_queue WHERE id = ?", [row], |r| r.get(0)).unwrap();
            at.is_some()
        };
        let pending = |row: i64| -> Option<String> {
            conn.query_row("SELECT last_pending_reason FROM prompt_queue WHERE id = ?", [row], |r| r.get(0)).unwrap()
        };
        for (name, row) in rows {
            assert!(!transported(row), "{harness:?} {name} waits for the worker's tools");
            assert_eq!(pending(row).as_deref(), Some("gated_not_ready"), "{harness:?} {name}");
        }

        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[
            ("CAS_AGENT_ROLE", "worker"),
            ("CAS_FACTORY_SESSION", daemon.session_name.as_str()),
            ("CAS_AGENT_NAME", "worker-a"),
        ]);
        crate::factory_tools_ready::note_tools_listed(&cas_dir, "1");
        for _ in 0..6 {
            daemon.process_prompt_queue().await.unwrap();
            super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        }
        for (name, row) in rows {
            assert!(transported(row), "{harness:?} {name} goes out once the tools are listed");
        }
    }
}

#[tokio::test]
pub async fn stalled_nudge_holds_back_off_and_spend_existing_decline_budget() {
    let (_root, cas_dir, _worker, id) = fixture(false);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(queue.wake_gate_state(id).unwrap().0, 1);
    for _ in 0..8 { daemon.process_prompt_queue().await.unwrap(); }
    assert_eq!(queue.wake_gate_state(id).unwrap().0, 1, "unchanged held rows must not probe each pass");
    for expected in 2..=MAX_CONSECUTIVE_WAKE_GATE_DECLINES {
        daemon.stall_nudge_gate_checks.get_mut(&id).unwrap().0 = Instant::now() - Duration::from_secs(1);
        daemon.process_prompt_queue().await.unwrap();
        assert_eq!(queue.wake_gate_state(id).unwrap().0, expected);
    }
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let next: Option<String> = conn.query_row("SELECT next_attempt_at FROM prompt_queue WHERE id = ?", [id], |r| r.get(0)).unwrap();
    assert!(next.is_some(), "exhausted hold budget must park the row");
}

#[tokio::test]
pub async fn stalled_nudge_successful_recheck_keeps_cadence_after_transport_retry() {
    let (root, cas_dir, _worker, id) = fixture(false);
    let blocked_config = root.path().join("blocked-claude-config");
    std::fs::write(&blocked_config, "a file cannot contain a team inbox").unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("CLAUDE_CONFIG_DIR", blocked_config.to_str()),
    ]);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    make_worker_ready_for(&mut daemon, cas_mux::SupervisorCli::Claude).await;
    daemon.teams = Some(super::super::teams::TeamsManager::new("provision-test"));
    daemon.process_prompt_queue().await.unwrap();
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none(),
        "a real team-inbox adapter failure must retain the row");
    assert!(daemon.stall_nudge_gate_checks.contains_key(&id),
        "successful premise validation must survive downstream retry");
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.execute("UPDATE tasks SET title=x'00' WHERE id='cas-stall'", []).unwrap();
    conn.execute("UPDATE prompt_queue SET next_attempt_at=NULL WHERE id=?", [id]).unwrap();
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(daemon.stall_nudge_gate_checks[&id].2, 0,
        "a retry inside the cadence must not reread the now-unreadable task");
    daemon.stall_nudge_gate_checks.get_mut(&id).unwrap().0 = Instant::now() - Duration::from_secs(1);
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(daemon.stall_nudge_gate_checks[&id].2, 1,
        "after the cadence expires, the premise is revalidated");
}

/// The daemon's claim takes one pass and the delivery a later one. The recheck
/// cadence is longer than a claim lives, so it skipped every delivering pass.
#[tokio::test]
pub async fn stalled_nudge_reaches_an_idle_pane_when_its_claim_takes_a_pass() {
    let (_root, cas_dir, _worker, id) = fixture(false);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    daemon.queue_jobs = super::super::prompt_queue_jobs::QueueJobs::start_with_private_writer(
        cas_dir.clone(),
        daemon.app.project_scope(),
    );
    make_worker_ready_for(&mut daemon, cas_mux::SupervisorCli::OpenCode).await;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(4) && !daemon.app.mux.inject_pending("worker-a") {
        daemon.process_prompt_queue().await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let row = open_prompt_queue_store(&cas_dir).unwrap().queued_prompt(id).unwrap();
    assert!(daemon.app.mux.inject_pending("worker-a"), "the nudge never reached the pane: {row:?}");
}

#[tokio::test]
pub async fn stalled_nudge_store_errors_back_off_and_bound_warning_incident() {
    use tracing::instrument::WithSubscriber;
    #[derive(Clone)]
    struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = output.clone();
    let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || Capture(captured.clone())).finish();
    let (_root, cas_dir, _worker, id) = fixture(false);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.execute("UPDATE tasks SET title=x'00' WHERE id='cas-stall'", []).unwrap();
    async {
        for expected in 1..=8 {
            if let Some(entry) = daemon.stall_nudge_gate_checks.get_mut(&id) {
                entry.0 = Instant::now() - Duration::from_secs(1);
            }
            daemon.process_prompt_queue().await.unwrap();
            for _ in 0..3 { daemon.process_prompt_queue().await.unwrap(); }
            assert_eq!(daemon.stall_nudge_gate_checks[&id].2, expected,
                "an unchanged error must not retry every pass");
        }
    }.with_subscriber(subscriber).await;
    let log = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert_eq!(log.matches("stall nudge revalidation failed; deferring row").count(), 3,
        "persistent store failure must have a finite warning budget: {log}");
    assert!(daemon.stall_nudge_gate_checks[&id].0.saturating_duration_since(Instant::now())
        >= Duration::from_secs(299));
    conn.execute("UPDATE tasks SET title='recovered' WHERE id='cas-stall'", []).unwrap();
    daemon.stall_nudge_gate_checks.get_mut(&id).unwrap().0 = Instant::now() - Duration::from_secs(1);
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(daemon.stall_nudge_gate_checks[&id].2, 0, "recovery resets the warning incident");
}

#[tokio::test]
pub async fn stalled_nudge_store_error_skips_row_and_continues_prompt_queue() {
    let (_root, cas_dir, _worker, id) = fixture(false);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    make_worker_ready(&mut daemon).await;
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.execute("UPDATE tasks SET title=x'00' WHERE id='cas-stall'", []).unwrap();
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let ordinary = queue.enqueue("supervisor", "worker-a", "ordinary next").unwrap();
    daemon.process_prompt_queue().await.unwrap();
    assert!(queue.queued_prompt(ordinary).unwrap().unwrap().processed_at.is_none(), "payload enqueue is not Delivered");
    super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
    assert!(queue.queued_prompt(id).unwrap().unwrap().processed_at.is_none());
    let row = queue.queued_prompt(ordinary).unwrap().unwrap();
    assert!(row.processed_at.is_some(), "one unreadable nudge task must not abandon later rows");
}

#[tokio::test]
pub async fn stalled_nudge_busy_hold_rechecks_real_worker_activity_before_release() {
    let (_root, cas_dir, worker, id) = fixture(false);
    let mut daemon = super::super::provisioning_tests::daemon(&cas_dir);
    daemon.process_prompt_queue().await.unwrap();
    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let row = queue.queued_prompt(id).unwrap().unwrap();
    assert!(row.processed_at.is_none());
    let mut event = cas_types::Event::new(cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task, "cas-stall", "progress after nudge").with_session(&worker.id);
    event.created_at = row.created_at + chrono::Duration::milliseconds(1);
    use cas_store::EventStore;
    cas_store::SqliteEventStore::open(&cas_dir).unwrap().record(&event).unwrap();
    make_worker_ready(&mut daemon).await;
    daemon.process_prompt_queue().await.unwrap();
    let row = queue.queued_prompt(id).unwrap().unwrap();
    assert!(row.processed_at.is_some(), "the actual busy→free queue transition must withdraw resumed work");
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let transported: Option<String> = conn.query_row("SELECT transport_delivered_at FROM prompt_queue WHERE id = ?", [id], |r| r.get(0)).unwrap();
    assert!(transported.is_none(), "resumed work must never receive the stale nudge");
}
