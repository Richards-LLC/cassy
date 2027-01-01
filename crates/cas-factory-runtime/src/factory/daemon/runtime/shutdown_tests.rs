//! cas-00d5 (GH #1190 Codex, GH #1195 Claude): `shutdown_workers` marked its
//! queue row processed, then left idle workers running. The daemon applies a
//! shutdown inside a loop pass whose store-wait budget (GH #1165) is often
//! already spent. Retiring the worker's Cassy identity then failed fast with
//! "this thread's store wait budget is spent", and the shutdown bailed before
//! it signalled the pane. These tests drive the real queue row, the real
//! pending-spawn consumer and real PTY processes under that condition.
use super::test_mcp_hooks::test_hooks;
use super::super::imports::*;
use super::delivery::delivery_host;
use super::provisioning_tests::daemon;
use cas_store::{SpawnLifecycleState, SpawnQueueStore};
pub mod fixtures;
use fixtures::{alive, hold_write_lock, idle_worker_pane, register_idle_worker};

pub const SESSION: &str = "provision-test";
pub const REPLACEMENT_STARTUP: &str = "REPLACEMENT CODEX: startup reached";

#[tokio::test]
pub async fn full_viewer_resize_does_not_debounce_the_owner_cas_4fde() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    daemon.listener.set_nonblocking(true).unwrap();
    let _owner = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    let mut viewer = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    daemon.owner_client_id = Some(0);
    daemon.cols = 120;
    daemon.rows = 40;
    daemon.clients.get_mut(&0).unwrap().client_cols = 120;
    daemon.clients.get_mut(&0).unwrap().client_rows = 40;

    // Leaving compact mode can change the remaining compact viewers' target,
    // just as entering compact or resizing within it can.
    for (owner_mode, mode, size, expected) in [
        (ClientViewMode::Full, ClientViewMode::Full, (150, 50), None),
        (ClientViewMode::Full, ClientViewMode::Full, (60, 20), Some((60, 20))),
        (ClientViewMode::Full, ClientViewMode::Compact, (70, 25), Some((70, 25))),
        (ClientViewMode::Full, ClientViewMode::Compact, (150, 50), Some((150, 50))),
        (ClientViewMode::Compact, ClientViewMode::Full, (100, 30), Some((100, 30))),
    ] {
        daemon.clients.get_mut(&0).unwrap().view_mode = owner_mode;
        daemon.clients.get_mut(&1).unwrap().view_mode = mode;
        daemon.clients.get_mut(&1).unwrap().needs_full_redraw = false;
        daemon.owner_last_activity = Instant::now();
        daemon.pending_resize = None;
        let mut frame = CONTROL_PREFIX.to_vec();
        frame.extend_from_slice(format!("resize;{};{}", size.0, size.1).as_bytes());
        frame.push(CONTROL_SUFFIX);
        viewer.write_all(&frame).unwrap();
        daemon.process_client_input().await.unwrap();
        assert_eq!(daemon.pending_resize, expected, "owner {owner_mode:?}, viewer {mode:?} -> {size:?}");
        assert_eq!(daemon.owner_client_id, Some(0));
        assert_eq!((daemon.cols, daemon.rows), (120, 40));
        assert_eq!((daemon.clients[&1].client_cols, daemon.clients[&1].client_rows), size);
        assert!(daemon.clients[&1].needs_full_redraw);
    }
}

#[tokio::test]
pub async fn same_size_keyboard_takeover_does_not_debounce_cas_4fde() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    daemon.listener.set_nonblocking(true).unwrap();
    let _owner = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    let mut viewer = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    let _smaller_full_viewer = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    daemon.clients.get_mut(&2).unwrap().client_cols = 100;
    daemon.clients.get_mut(&2).unwrap().client_rows = 30;
    let _compact_viewer = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    let compact = daemon.clients.get_mut(&3).unwrap();
    compact.view_mode = ClientViewMode::Compact;
    compact.client_cols = 60;
    compact.client_rows = 20;
    daemon.cols = 120;
    daemon.rows = 40;
    daemon.clients.get_mut(&0).unwrap().client_cols = 120;
    daemon.clients.get_mut(&0).unwrap().client_rows = 40;

    for (owner_mode, mode, size, expected) in [
        (ClientViewMode::Full, ClientViewMode::Full, (120, 40), None),
        (ClientViewMode::Full, ClientViewMode::Full, (100, 30), Some((100, 30))),
        (ClientViewMode::Full, ClientViewMode::Compact, (120, 40), Some((120, 40))),
        (ClientViewMode::Compact, ClientViewMode::Full, (120, 40), Some((120, 40))),
    ] {
        daemon.owner_client_id = Some(0);
        let owner = daemon.clients.get_mut(&0).unwrap();
        owner.view_mode = owner_mode;
        (owner.client_cols, owner.client_rows) = if owner_mode == ClientViewMode::Compact {
            (70, 25)
        } else {
            (120, 40)
        };
        daemon.owner_last_activity = Instant::now() - Duration::from_secs(INPUT_OWNER_IDLE_SECS + 1);
        daemon.pending_resize = None;
        let client = daemon.clients.get_mut(&1).unwrap();
        client.view_mode = mode;
        client.client_cols = size.0;
        client.client_rows = size.1;
        if owner_mode == ClientViewMode::Compact {
            assert_eq!(daemon.dims_for_mode(ClientViewMode::Compact), (70, 25));
        }
        viewer.write_all(b"\x1b[C").unwrap();
        assert!(daemon.process_client_input().await.unwrap());
        assert_eq!(daemon.owner_client_id, Some(1), "keyboard must still take ownership");
        assert_eq!(daemon.pending_resize, expected, "{owner_mode:?} -> {mode:?} takeover at {size:?}");
        assert_eq!(daemon.dims_for_mode(ClientViewMode::Full),
            if mode == ClientViewMode::Compact { (100, 30) } else { size });
        if owner_mode == ClientViewMode::Compact {
            assert_eq!(daemon.dims_for_mode(ClientViewMode::Compact), (60, 20));
        }
    }
}

/// cas-47995: a daemon with no terminal took `tput`'s 80x24, and one whose dashboard left at
/// 80x24 kept it. Beside one worker that leaves the supervisor 22 columns, where Codex cuts its
/// empty prompt short. Once no dashboard is attached, the headless terminal leaves it room, even
/// when the dashboard's last resize arrives with its detach.
#[tokio::test]
pub async fn a_headless_daemon_leaves_the_supervisor_room_for_its_prompt() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    daemon.listener.set_nonblocking(true).unwrap();
    let mut dashboard = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    let sup = daemon.app.supervisor_name().to_owned();
    let supervisor_cols = |daemon: &FactoryDaemon| daemon.app.dashboard_pane_size(&sup).map(|(cols, _)| cols);
    daemon.app.add_pending_worker("w1".into(), false);
    let frame = |body: &str| [CONTROL_PREFIX, body.as_bytes(), &[CONTROL_SUFFIX]].concat();
    async fn debounced(daemon: &mut FactoryDaemon) {
        daemon.process_client_input().await.unwrap();
        daemon.pending_resize_at = Instant::now() - Duration::from_millis(100);
        assert!(daemon.apply_debounced_resize().unwrap());
    }
    dashboard.write_all(&frame("resize;80;24")).unwrap();
    debounced(&mut daemon).await;
    assert_eq!(supervisor_cols(&daemon), Some(22), "the incident's geometry");
    dashboard.write_all(&[frame("resize;80;24"), frame("detach")].concat()).unwrap();
    drop(dashboard);
    debounced(&mut daemon).await;
    assert!(daemon.clients.is_empty() && !daemon.shutdown.load(Ordering::Relaxed));
    assert_eq!((daemon.cols, daemon.rows), crate::factory::app::HEADLESS_TERMINAL);
    // The next spawn lays out the headless terminal, not the departed dashboard's.
    daemon.app.add_pending_worker("w2".into(), false);
    let prompt = "› Ask Codex to do anything".chars().count() as u16;
    assert!(supervisor_cols(&daemon).is_some_and(|cols| cols >= prompt), "{:?}", supervisor_cols(&daemon));
}

/// macOS has no /proc discovery. Keep that OS boundary deterministic on CI
/// while retaining real PID checks, registry reads, PTYs and queue consumers.
pub struct EmptyProcessTable;

impl cas_runtime::agent_liveness::ProcessTable for EmptyProcessTable {
    fn pids(&self) -> Vec<u32> {
        Vec::new()
    }

    fn cmdline(&self, _pid: u32) -> Option<Vec<u8>> {
        None
    }

    fn environ(&self, _pid: u32) -> Option<Vec<u8>> {
        None
    }
}

pub struct Fixture {
    pub _dir: tempfile::TempDir,
    pub daemon: FactoryDaemon,
    pub request_id: i64,
    pub pids: Vec<(String, u32)>,
}

/// Two idle, clean workers (one Claude, one Codex) and a shutdown row the
/// daemon has already dequeued: `processed_at` is set, nothing has run yet.
fn processed_but_unexecuted_shutdown() -> Fixture {
    processed_but_unexecuted_shutdown_with_dead_worker(false)
}

fn processed_but_unexecuted_shutdown_with_dead_worker(include_dead: bool) -> Fixture {
    processed_shutdown_fixture(include_dead, false, false)
}

pub fn processed_shutdown_fixture(include_dead: bool, finish_tasks: bool, force: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let mut pids = Vec::new();
    let mut names = Vec::new();
    if include_dead {
        register_idle_worker(&cas_dir, "already-dead");
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut dead = agents.get("agent-already-dead").unwrap();
        dead.status = cas_types::AgentStatus::Stale;
        dead.pid = Some(i32::MAX as u32);
        agents.update(&dead).unwrap();
        names.push("already-dead".to_string());
    }
    for (name, harness) in [
        ("idle-claude", cas_mux::SupervisorCli::Claude),
        ("idle-codex", cas_mux::SupervisorCli::Codex),
    ] {
        register_idle_worker(&cas_dir, name);
        let pane = idle_worker_pane(name, harness);
        let pid = pane
            .process_group_id()
            .expect("the PTY child leads its group");
        daemon.app.adopt_worker_pane_for_test(pane);
        assert!(alive(pid));
        pids.push((name.to_string(), pid));
        names.push(name.to_string());
    }
    let queue = open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = if finish_tasks {
        let tasks = crate::store::open_task_store(&cas_dir).unwrap();
        for (index, name) in names.iter().enumerate() {
            let agents = open_agent_store(&cas_dir).unwrap();
            let mut worker = agents.get(&format!("agent-{name}")).unwrap();
            worker.factory_session = Some(SESSION.into());
            agents.update(&worker).unwrap();
            daemon.app.mux.get(name).unwrap().set_harness_session_id(&worker.id);
            let mut task = cas_types::Task::new(format!("cas-retire-{index}"), "Finished work".into());
            task.assignee = Some(name.clone());
            task.status = if index == 0 { cas_types::TaskStatus::Closed } else { cas_types::TaskStatus::Cancelled };
            tasks.add(&task).unwrap();
            crate::worker_lifecycle::retire_after_delivery(&cas_dir, &task.id).unwrap();
        }
        queue.peek(10).unwrap()[0].id
    } else {
        queue.enqueue_shutdown(None, &names, force, Some(SESSION)).unwrap()
    };
    daemon.enqueue_spawn_requests().unwrap();
    assert!(
        queue
            .peek(10)
            .unwrap()
            .iter()
            .all(|row| row.id != request_id),
        "the row is processed before the shutdown runs"
    );
    Fixture {
        _dir: dir,
        daemon,
        request_id,
        pids,
    }
}

pub fn shutdown_row_state(cas_dir: &std::path::Path, id: i64) -> (Option<String>, Option<String>) {
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.query_row(
        "SELECT spawn_state, spawn_detail FROM spawn_queue WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

pub fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    done()
}

#[tokio::test(flavor = "current_thread")]
pub async fn forced_shutdown_releases_its_cloud_claim_but_not_a_successors_cas_936a() {
    use std::sync::Mutex;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture { _dir, mut daemon, pids, request_id } = processed_shutdown_fixture(false, false, true);
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let agents = open_agent_store(&cas_dir).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let worker = "agent-idle-codex";
    let successor = "agent-successor";
    register_idle_worker(&cas_dir, "successor");
    let project = crate::cloud::resolve_canonical_id(&cas_dir).unwrap();
    let claim_key = |id| crate::cloud::peer_claims::claim_key(&project, id);
    let mut locks = HashMap::new();
    for (id, cloud_owner) in [("cas-released", worker), ("cas-successor", successor)] {
        let mut task = cas_types::Task::new(id.into(), id.into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some("idle-codex".into());
        tasks.add(&task).unwrap();
        assert!(agents.try_claim(id, worker, 1800, None).unwrap().is_success());

        let key = claim_key(id);
        let mut lease = serde_json::to_value(cas_types::TaskLease::new(key.clone(), cloud_owner.into(), 1800)).unwrap();
        lease["id"] = serde_json::json!(key);
        locks.insert(key, lease);
    }
    let locks = Arc::new(Mutex::new(locks));
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("sandbox-token".into()),
        ..Default::default()
    }.save_to_cas_dir(&cas_dir).unwrap();

    let read = Arc::clone(&locks);
    Mock::given(method("GET")).and(path_regex(r"^/api/agents/tasks/[^/]+/lock$"))
        .respond_with(move |request: &Request| {
            let key = request.url.path().split('/').nth(4).unwrap();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"lock": read.lock().unwrap().get(key)}))
        }).mount(&server).await;
    let release = Arc::clone(&locks);
    Mock::given(method("POST")).and(path_regex(r"^/api/agents/tasks/[^/]+/release$"))
        .respond_with(move |request: &Request| {
            let key = request.url.path().split('/').nth(4).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let mut locks = release.lock().unwrap();
            if locks.get(key).is_some_and(|lock| {
                lock["agent_id"] == body["agent_id"] && lock["epoch"] == body["expected_epoch"]
                    && lock["renewal_count"] == body["expected_renewal_count"]
            }) {
                locks.remove(key);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"status":"success"}))
            } else {
                ResponseTemplate::new(409).set_body_json(serde_json::json!({"error":"lock_snapshot_changed"}))
            }
        }).mount(&server).await;

    daemon.process_pending_spawns().await;

    assert_eq!(shutdown_row_state(&cas_dir, request_id).0.as_deref(), Some(SpawnLifecycleState::Stopped.as_str()));
    for (_, pid) in pids {
        assert!(wait_until(Duration::from_secs(5), || !alive(pid)));
    }
    assert!(agents.get_lease("cas-released").unwrap().is_none());
    assert!(agents.get_lease("cas-successor").unwrap().is_none());
    let locks = locks.lock().unwrap();
    assert!(!locks.contains_key(&claim_key("cas-released")));
    assert_eq!(locks[&claim_key("cas-successor")]["agent_id"], successor);
}

/// cas-94a0: standby stops a worker through the ordinary shutdown consumer, but
/// the consumer must not release what the worker held: its in-progress task keeps
/// its status and assignee so Resume can restore it. A worker that is not on
/// standby is released exactly as before.
#[tokio::test(flavor = "current_thread")]
pub async fn a_standby_shutdown_keeps_the_held_task_and_an_ordinary_one_releases_it_cas_94a0() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _dir,
        mut daemon,
        pids,
        ..
    } = processed_but_unexecuted_shutdown();
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, holder) in [("cas-standby-held", "idle-claude"), ("cas-ordinary-held", "idle-codex")] {
        let mut held = cas_types::Task::new(id.into(), format!("held by {holder}"));
        held.assignee = Some(holder.into());
        held.status = cas_types::TaskStatus::InProgress;
        tasks.add(&held).unwrap();
    }
    crate::factory_standby::enter(&cas_dir, &crate::factory_standby::Standby {
        session: daemon.session_name.clone(),
        since: chrono::Utc::now(),
        handoff: None,
        workers: vec![crate::factory_standby::HeldWorker {
            name: "idle-claude".into(),
            tasks: vec!["cas-standby-held".into()],
            cli: None,
        }],
    }).unwrap();

    daemon.process_pending_spawns().await;

    for (name, pid) in &pids {
        assert!(wait_until(Duration::from_secs(5), || !alive(*pid)), "{name} stops");
    }
    let kept = tasks.get("cas-standby-held").unwrap();
    assert_eq!(kept.status, cas_types::TaskStatus::InProgress, "standby leaves the task in progress");
    assert_eq!(kept.assignee.as_deref(), Some("idle-claude"), "and with its assignee");
    let released = tasks.get("cas-ordinary-held").unwrap();
    assert_ne!(released.assignee.as_deref(), Some("idle-codex"), "an ordinary shutdown still releases");
    assert_ne!(released.status, cas_types::TaskStatus::InProgress);
}

/// Contention that outlasts even the shutdown's own budget must not leave
/// the worker running: the process stops now, its retirement lands once the
/// store frees up, and the row still reaches a terminal state.
#[tokio::test(flavor = "current_thread")]
pub async fn shutdown_stops_the_worker_even_when_retirement_must_wait_cas_00d5() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _dir,
        mut daemon,
        request_id,
        pids,
    } = processed_but_unexecuted_shutdown();
    let cas_dir = daemon.app.cas_dir().to_path_buf();

    let hold = super::store_worker::SHUTDOWN_STORE_WAIT_BUDGET * 2 + Duration::from_millis(500);
    let lock = hold_write_lock(&cas_dir, hold);
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }
    for (name, pid) in &pids {
        assert!(
            wait_until(Duration::from_secs(5), || !alive(*pid)),
            "{name} (pid {pid}) must stop while the store is still locked"
        );
    }
    lock.join().unwrap();

    let agents = open_agent_store(&cas_dir).unwrap();
    for (name, _) in &pids {
        assert!(
            wait_until(Duration::from_secs(15), || {
                agents
                    .get(&format!("agent-{name}"))
                    .is_ok_and(|agent| agent.status == cas_types::AgentStatus::Shutdown)
            }),
            "{name}'s deferred retirement lands once the lock clears"
        );
    }
    assert!(
        wait_until(Duration::from_secs(15), || shutdown_row_state(
            &cas_dir, request_id
        )
        .0
        .is_some_and(
            |state| SpawnLifecycleState::from_str(&state).is_some_and(|state| state.is_terminal())
        )),
        "the row reaches a terminal state: {:?}",
        shutdown_row_state(&cas_dir, request_id)
    );
}

/// A background writer owns the pooled connection, as in the October 28
/// mixed dead/live batch. Reads needed to authorize a stop must still work;
/// retiring a dead identity must not prevent the held live pane from stopping.
#[tokio::test(flavor = "current_thread")]
pub async fn mixed_shutdown_survives_a_busy_shared_connection_cas_bc52() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture { _dir, mut daemon, request_id: request, pids } = processed_but_unexecuted_shutdown_with_dead_worker(true);
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let agents = open_agent_store(&cas_dir).unwrap();
    assert_ne!(agents.get("agent-already-dead").unwrap().status,
        cas_types::AgentStatus::Shutdown, "the dead worker still requires deferred retirement");
    let names = vec!["already-dead".to_string(), pids[0].0.clone(), pids[1].0.clone()];
    for name in &names {
        let mut agent = agents.get(&format!("agent-{name}")).unwrap();
        agent.factory_session = Some(SESSION.into());
        agents.update(&agent).unwrap();
    }
    let mut foreign = cas_types::Agent::new("foreign-dead-name".into(), "already-dead".into());
    foreign.role = cas_types::AgentRole::Worker;
    foreign.factory_session = Some("another-factory".into());
    foreign.pid = Some(std::process::id());
    agents.register(&foreign).unwrap();
    let metadata_path = crate::factory::session::metadata_path(SESSION);
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let metadata = crate::factory::session::create_metadata(
        SESSION, std::process::id(), "supervisor", &names, None, None, None,
    );
    std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    crate::factory::persist_session_metadata_worker_hold_at(&metadata_path, &pids[1].0, true).unwrap();
    daemon.app.set_factory_session(SESSION.into());
    daemon.app.refresh_data().unwrap();
    assert!(crate::factory::worker_holds_from_session_metadata_named(SESSION).unwrap().contains(&pids[1].0));
    let shared = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db")).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let _connection = shared.lock().unwrap();
        held_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    held_rx.recv().unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }
    release_tx.send(()).unwrap();
    blocker.join().unwrap();
    assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas_dir, request).0
        .is_some_and(|state| SpawnLifecycleState::from_str(&state).is_some_and(|state| state.is_terminal()))));
    let (state, detail) = shutdown_row_state(&cas_dir, request);
    assert_eq!(state.as_deref(), Some(SpawnLifecycleState::Stopped.as_str()), "mixed batch: {detail:?}");
    for (name, pid) in &pids {
        assert!(wait_until(Duration::from_secs(5), || !alive(*pid)), "{name} must stop despite pooled contention");
        assert!(!daemon.app.worker_names().contains(name), "{name} must leave the roster");
    }
    assert!(wait_until(Duration::from_secs(15), || names.iter().all(|name| {
        agents.get(&format!("agent-{name}")).is_ok_and(|agent| agent.status == cas_types::AgentStatus::Shutdown)
    })), "all identities retire after the writer releases the connection");
    assert_eq!(agents.get(&foreign.id).unwrap().status, foreign.status, "a same-name foreign identity is preserved");
    assert!(!crate::factory::worker_holds_from_session_metadata_named(SESSION).unwrap().contains(&pids[1].0), "the stopped worker's durable hold is cleared");
    for name in names {
        assert!(detail.as_deref().unwrap().contains(&name), "each outcome must be recorded: {detail:?}");
    }
}

/// cas-981e (GH #1185): a `clear_context` recycle runs the same shutdown, so
/// under a spent pass budget it used to abort before stopping the worker and
/// reported nothing: the worker kept its old context and the supervisor never
/// heard back. An outcome must reach both the queue row and the supervisor.
/// The recipe here passes routing policy, but
/// its Claude account holds a malformed `.claude.json`. Relaunch preflight
/// must catch that failure while the old worker still runs (cas-08e6), even
/// when this pass's store-wait budget is spent.
#[tokio::test(flavor = "current_thread")]
pub async fn recycle_under_a_spent_budget_keeps_an_unlaunchable_worker_running_cas_08e6() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let name = "idle-codex";
    register_idle_worker(&cas_dir, name);
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let pid = pane
        .process_group_id()
        .expect("the PTY child leads its group");
    daemon.app.adopt_worker_pane_for_test(pane);

    let account = tempfile::tempdir().unwrap();
    std::fs::write(account.path().join(".claude.json"), "{ not json").unwrap();
    let unlaunchable = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Claude,
        model: Some("claude-opus-5-5".to_string()),
        effort: Some(cas_mux::Effort::High),
        config_dir: Some(account.path().display().to_string()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    cas_factory::validate_explicit(&unlaunchable, &cas_factory::CapabilitySnapshot::default())
        .expect("fixture: the recipe passes routing policy, so the stop runs");
    let queue = open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = queue
        .enqueue_recycle(
            name,
            Some(&serde_json::to_string(&unlaunchable).unwrap()),
            Some(SESSION),
        )
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();

    let lock = hold_write_lock(&cas_dir, Duration::from_millis(300));
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }
    lock.join().unwrap();

    assert!(alive(pid), "known launch failure must be refused before stopping the worker");
    assert!(daemon.app.worker_names().iter().any(|worker| worker == name));
    assert!(
        wait_until(Duration::from_secs(15), || shutdown_row_state(
            &cas_dir, request_id
        )
        .0
        .as_deref()
            == Some(SpawnLifecycleState::Failed.as_str())),
        "the recycle row names its failure: {:?}",
        shutdown_row_state(&cas_dir, request_id)
    );
    let prompts = open_prompt_queue_store(&cas_dir).unwrap();
    assert!(
        wait_until(Duration::from_secs(15), || prompts
            .peek_all(50)
            .unwrap()
            .iter()
            .any(|row| row.target == daemon.app.supervisor_name()
                && row.prompt.contains(&format!("request {request_id}"))
                && row.prompt.contains(name))),
        "the supervisor is told the recycle failed"
    );
}

/// A director snapshot holding the shared connection must defer a recycle,
/// preserving its request and running pane until the next daemon pass.
#[tokio::test(flavor = "current_thread")]
pub async fn recycle_retries_shared_connection_contention_cas_aea9() {
    if run_hermetic_recycle_child("recycle_retries_shared_connection_contention_cas_aea9") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    let mut daemon = daemon(&cas_dir);
    daemon.app.set_factory_session_name_for_test(SESSION);
    let name = "contended-recycle";
    register_idle_worker(&cas_dir, name);
    let agents = open_agent_store(&cas_dir).unwrap();
    let mut old = agents.get(&format!("agent-{name}")).unwrap();
    old.factory_session = Some(SESSION.into());
    // A clone schedules cleanup, leaving one pass with no pane before relaunch.
    old.metadata.insert("clone_path".into(), dir.path().display().to_string());
    agents.update(&old).unwrap();
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let old_pid = pane.process_group_id().unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    let spec = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Codex,
        model: Some("gpt-6.1-sol".into()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-held".into(), "Retain started work".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(name.into());
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, &old.id, 1800, None).unwrap();
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, old.id);
    let spawns = open_spawn_queue_store(&cas_dir).unwrap();
    let original = spawns.enqueue_spawn_with_task_queue(
        1, &[name.into()], false, None, Some(SESSION), Some(&task.id), None, None,
        &[task.id.clone(), "cas-next".into(), "cas-last".into()],
    ).unwrap();
    assert_eq!(spawns.poll(SESSION, 1).unwrap()[0].id, original);
    let queues = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&cas_dir).unwrap();
    queues.bind_spawn(original, SESSION, name).unwrap();
    let mut started = queues.get(SESSION, name).unwrap();
    started.current_started = true;
    queues.save(SESSION, name, &mut started).unwrap();
    spawns.record_spawn_state(original, SpawnLifecycleState::Registered, Some(name), None).unwrap();
    let past = Instant::now() - Duration::from_secs(61);
    daemon.spawn_verifications.insert(name.into(), super::super::SpawnVerification {
        request_id: Some(original), launched_at: past, registered_at: Some(past),
        task_id: Some(task.id.clone()), assignment_unsettled: false, launched_wall: std::time::SystemTime::now(),
    });
    let request = open_spawn_queue_store(&cas_dir).unwrap().enqueue_recycle(
        name, Some(&serde_json::to_string(&spec).unwrap()), Some(SESSION),
    ).unwrap();
    daemon.enqueue_spawn_requests().unwrap();

    let shared = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db")).unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let _connection = shared.lock().unwrap();
        held_tx.send(()).unwrap();
        let _ = release_rx.recv();
    });
    held_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }
    // Release by event, rather than guessing when the daemon reached the read.
    release_tx.send(()).unwrap();
    blocker.join().unwrap();
    assert!(alive(old_pid), "contention leaves the old worker running");
    assert!(matches!(daemon.pending_spawns.front(),
        Some(super::super::PendingSpawn::Recycle { request_id, stopped: false, .. })
            if *request_id == request), "the same request survives for the next pass");
    assert_eq!(shutdown_row_state(&cas_dir, request).0.as_deref(),
        Some(SpawnLifecycleState::Provisioning.as_str()));

    daemon.process_pending_spawns().await;
    assert!(!alive(old_pid), "the next pass stops the predecessor");
    assert!(daemon.app.mux.get(name).is_none(), "cleanup defers the relaunch");
    daemon.reconcile_spawn_verifications().await;
    assert!(!daemon.dead_workers.contains(name));
    assert_eq!(shutdown_row_state(&cas_dir, original).0.as_deref(),
        Some(SpawnLifecycleState::Registered.as_str()));
    assert!(agents.list_agent_leases(&old.id).unwrap().is_empty());
    daemon.app.join_worker_worktree_cleanups();
    daemon.process_pending_spawns().await;
    assert_ne!(daemon.app.mux.pane_process_group_id(name), Some(old_pid));
    assert_eq!(daemon.spawn_verifications.get(name).unwrap().request_id, Some(request));
    let mut replacement = cas_types::Agent::new_with_role(
        daemon.app.mux.get(name).unwrap().harness_session_id().unwrap(),
        name.into(), cas_types::AgentRole::Worker,
    );
    replacement.factory_session = Some(SESSION.into());
    agents.register(&replacement).unwrap();
    daemon.reconcile_spawn_verifications().await;
    assert!(wait_until(Duration::from_secs(15), ||
        shutdown_row_state(&cas_dir, request).0.as_deref()
            == Some(SpawnLifecycleState::Registered.as_str())));
    assert_eq!(queues.get(SESSION, name).unwrap(), started);
    let held = tasks.get(&task.id).unwrap();
    assert_eq!(held.assignee.as_deref(), Some(name));
    assert_eq!(held.status, cas_types::TaskStatus::InProgress);
    agents.try_claim(&task.id, &replacement.id, 1800, None).unwrap();
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, replacement.id);
}

/// cas-8a12: recycle requests met steady-tiger-3's pending close, and each
/// refusal woke the supervisor: 12 wakes in 25 seconds. The request now waits
/// for the close and recycles once, telling nobody; a close that outlives the
/// hold is reported once.
#[tokio::test(flavor = "current_thread")]
pub async fn recycle_waits_silently_for_a_pending_close_cas_8a12() {
    if run_hermetic_recycle_child("recycle_waits_silently_for_a_pending_close_cas_8a12") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for stuck in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
        env.set("CAS_ROOT", &cas_dir);
        let mut daemon = daemon(&cas_dir);
        daemon.app.set_factory_session_name_for_test(SESSION);
        let name = "closing-worker";
        register_idle_worker(&cas_dir, name);
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut old = agents.get(&format!("agent-{name}")).unwrap();
        old.factory_session = Some(SESSION.into());
        agents.update(&old).unwrap();
        let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
        let old_pid = pane.process_group_id().unwrap();
        daemon.app.adopt_worker_pane_for_test(pane);
        let spec = cas_mux::WorkerSpec {
            cli: cas_mux::SupervisorCli::Codex,
            model: Some("gpt-6.1-sol".into()),
            ..cas_mux::WorkerSpec::builtin_default()
        };
        // The worker's close holds its lock shared until CLOSE_OUTCOME.
        let close = cas_recovery::close_guards::shutdown_guards(
            &cas_dir, [old.id.as_str()],
        ).unwrap();
        fs2::FileExt::lock_shared(&close[0]).unwrap();
        let request = open_spawn_queue_store(&cas_dir).unwrap().enqueue_recycle(
            name, Some(&serde_json::to_string(&spec).unwrap()), Some(SESSION),
        ).unwrap();
        ingest_spawn_rows(&mut daemon, 1).await;
        let supervisor = daemon.app.supervisor_name().to_string();
        let supervisor_rows = || open_prompt_queue_store(&cas_dir).unwrap().peek_all(100).unwrap()
            .into_iter().filter(|row| row.target == supervisor).count();

        for _ in 0..3 {
            daemon.process_pending_spawns().await;
        }
        assert!(alive(old_pid), "a pending close keeps its worker");
        assert_eq!(shutdown_row_state(&cas_dir, request).0.as_deref(),
            Some(SpawnLifecycleState::Provisioning.as_str()));
        assert_eq!(supervisor_rows(), 0, "a pending close wakes nobody");

        if stuck {
            for pending in daemon.pending_spawns.iter_mut() {
                if let super::super::PendingSpawn::Recycle { hold_until, .. } = pending {
                    assert!(hold_until.is_some(), "the refusal started a bounded hold");
                    *hold_until = Some(Instant::now());
                }
            }
            for _ in 0..3 {
                daemon.process_pending_spawns().await;
            }
            assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas_dir, request).0.as_deref()
                == Some(SpawnLifecycleState::Failed.as_str())));
            assert!(wait_until(Duration::from_secs(15), || supervisor_rows() == 1));
            assert!(daemon.pending_spawns.is_empty(), "the failed request is not retried");
            assert!(alive(old_pid), "the stuck close still keeps its worker");
            continue;
        }

        drop(close);
        daemon.process_pending_spawns().await;
        assert!(!alive(old_pid), "the pass after the close stops the predecessor");
        assert_ne!(daemon.app.mux.pane_process_group_id(name), Some(old_pid));
        assert_eq!(daemon.spawn_verifications.get(name).unwrap().request_id, Some(request));
        assert_eq!(supervisor_rows(), 0);
    }
}

/// cas-033a: a recycle whose recipe routing policy refuses never stops the
/// worker. The row still ends `failed` and the supervisor still hears why,
/// even under a spent pass budget.
#[tokio::test(flavor = "current_thread")]
pub async fn recycle_with_a_refused_recipe_keeps_the_worker_running_cas_033a() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let name = "idle-codex";
    register_idle_worker(&cas_dir, name);
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let pid = pane
        .process_group_id()
        .expect("the PTY child leads its group");
    daemon.app.adopt_worker_pane_for_test(pane);

    daemon.spawn_verifications.insert(name.into(), super::super::SpawnVerification {
        request_id: None, launched_at: Instant::now(), registered_at: Some(Instant::now()),
        task_id: None, assignment_unsettled: false, launched_wall: std::time::SystemTime::now(),
    });
    let refused = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Codex,
        model: Some("claude-opus-5-5".to_string()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    assert!(
        cas_factory::validate_explicit(&refused, &cas_factory::CapabilitySnapshot::default())
            .is_err(),
        "fixture: the incident recipe (codex + a Claude model) is refused"
    );
    let queue = open_spawn_queue_store(&cas_dir).unwrap();
    let request_id = queue
        .enqueue_recycle(
            name,
            Some(&serde_json::to_string(&refused).unwrap()),
            Some(SESSION),
        )
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }

    assert!(
        wait_until(Duration::from_secs(15), || shutdown_row_state(
            &cas_dir, request_id
        )
        .0
        .as_deref()
            == Some(SpawnLifecycleState::Failed.as_str())),
        "the recycle row names its failure: {:?}",
        shutdown_row_state(&cas_dir, request_id)
    );
    assert!(daemon.spawn_verifications.contains_key(name), "the live boot watch survives refusal");
    assert!(alive(pid), "a refused recipe must not stop the worker");
    assert!(
        daemon
            .app
            .worker_names()
            .iter()
            .any(|worker| worker == name),
        "the worker keeps its pane"
    );
    let prompts = open_prompt_queue_store(&cas_dir).unwrap();
    assert!(
        wait_until(Duration::from_secs(15), || prompts
            .peek_all(50)
            .unwrap()
            .iter()
            .any(|row| row.target == daemon.app.supervisor_name()
                && row.prompt.contains(&format!("request {request_id}"))
                && row.prompt.contains("the worker keeps running"))),
        "the supervisor is told the recycle was refused before the stop"
    );
}

/// The check before a recycle settles what the worker's own transport reads, so
/// over ACP the operator's global Antigravity settings are neither read nor written.
#[test]
pub fn a_recycle_over_acp_leaves_global_antigravity_settings_alone() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let config = env.home().join(".gemini/config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("hooks.json"), "not json").unwrap();
    let spec = cas_mux::WorkerSpec { cli: cas_mux::SupervisorCli::Agy, model: None, effort: None, ..cas_mux::WorkerSpec::builtin_default() };
    assert!(daemon.app.preflight_worker_recycle("idle-agy", None, &spec).is_err(), "a terminal worker needs them");
    std::fs::write(cas_dir.join("config.toml"), "[harness.antigravity]\ntransport = \"acp\"\n").unwrap();
    daemon.app.preflight_worker_recycle("idle-agy", None, &spec).unwrap();
    let private = cas_dir.join("agy/agents/idle-agy/config/hooks.json");
    std::fs::write(private, "broken").unwrap();
    let error = daemon.app.preflight_worker_recycle("idle-agy", None, &spec).unwrap_err().to_string();
    assert!(error.contains("hooks.json"), "{error}");
    assert_eq!(std::fs::read_dir(&config).unwrap().count(), 1);
    assert_eq!(std::fs::read_to_string(config.join("hooks.json")).unwrap(), "not json");
}

/// The real ingress polls the queue on its own lane: wait for `rows` pending spawns.
async fn ingest_spawn_rows(daemon: &mut FactoryDaemon, rows: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon.pending_spawns.len() < rows {
        daemon.enqueue_spawn_requests().unwrap();
        assert!(Instant::now() < deadline, "{rows} spawn rows never reached the daemon");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// cas-83b8: a checkpoint recycle and the worker's own respawn request both
/// queue a recycle for one worker. The second request used to run against the
/// first one's half-built replacement: it failed with "not found" or "already
/// active", told the supervisor the recycle did not take effect, and released
/// the worker's task, so the replacement booted with nothing to resume.
#[tokio::test(flavor = "current_thread")]
pub async fn a_duplicate_recycle_leaves_the_replacement_and_its_task_binding_alone_cas_83b8() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let spec = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Codex,
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let queue = open_spawn_queue_store(&cas_dir).unwrap();
    let recycle = |name: &str| {
        queue
            .enqueue_recycle(name, Some(&serde_json::to_string(&spec).unwrap()), Some(SESSION))
            .unwrap()
    };
    let hold = |name: &str, id: &str| {
        let mut task = cas_types::Task::new(id.into(), "Held across a duplicate recycle".into());
        task.assignee = Some(name.into());
        task.status = cas_types::TaskStatus::InProgress;
        tasks.add(&task).unwrap();
    };
    let held = |id: &str| {
        let task = tasks.get(id).unwrap();
        (task.status, task.assignee)
    };
    let registered = |daemon: &FactoryDaemon, request: i64| {
        wait_until(Duration::from_secs(15), || {
            shutdown_row_state(daemon.app.cas_dir(), request).0.as_deref()
                == Some(SpawnLifecycleState::Registered.as_str())
        })
    };

    // The first request already stopped the old process and waits to relaunch;
    // the second pops with no pane and no registration to stop.
    let name = "dup-sibling";
    hold(name, "cas-dup-sibling");
    let (first, second) = (recycle(name), recycle(name));
    ingest_spawn_rows(&mut daemon, 2).await;
    daemon.pending_spawns.pop_front();
    daemon.pending_spawns.push_back(super::super::PendingSpawn::Recycle {
        request_id: first,
        name: name.into(),
        spec: Some(spec.clone()),
        dead_worker_recovery: false,
        stopped: true,
        hold_until: None,
    });
    daemon.process_pending_spawns().await;
    assert!(
        registered(&daemon, second),
        "the duplicate ends without failing: {:?}",
        shutdown_row_state(&cas_dir, second)
    );
    assert_eq!(
        held("cas-dup-sibling"),
        (cas_types::TaskStatus::InProgress, Some(name.to_string())),
        "the duplicate must not release the worker's task"
    );

    // The first request's replacement is running and still booting.
    let name = "dup-booting";
    hold(name, "cas-dup-booting");
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let pid = pane.process_group_id().unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    let third = recycle(name);
    daemon.spawn_verifications.insert(
        name.into(),
        super::super::SpawnVerification {
            request_id: Some(third - 1),
            launched_at: Instant::now(),
            registered_at: None,
            task_id: None,
            assignment_unsettled: false,
            launched_wall: std::time::SystemTime::now(),
        },
    );
    daemon.pending_spawns.clear();
    ingest_spawn_rows(&mut daemon, 1).await;
    daemon.process_pending_spawns().await;
    let still_running = alive(pid) && daemon.app.mux.pane_process_group_id(name) == Some(pid);
    let ended = registered(&daemon, third);
    if daemon.app.mux.get(name).is_some() {
        daemon.app.mux.kill_worker(name, true).await.unwrap();
    }
    assert!(still_running, "the duplicate must not stop the booting replacement");
    assert!(ended, "{:?}", shutdown_row_state(&cas_dir, third));
    assert_eq!(
        held("cas-dup-booting"),
        (cas_types::TaskStatus::InProgress, Some(name.to_string()))
    );
}

pub fn register_supervisor(cas_dir: &std::path::Path) -> String {
    let mut agent = cas_types::Agent::new("agent-test-supervisor".into(), "test-supervisor".into());
    agent.role = cas_types::AgentRole::Supervisor;
    open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
    agent.id
}

/// cas-b06f (spec-6194 P2.6, GH #197): a shutdown the supervisor asked for is
/// not N deaths. Two workers stopped on request yield one recorded outcome
/// naming each worker and the task it released, and no Critical `worker_died`
/// relay. The held task is still released, as GH #197 requires.
#[tokio::test(flavor = "current_thread")]
pub async fn ct2_p2_requested_shutdown_one_receipt_cas_b06f() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _dir,
        mut daemon,
        request_id,
        pids,
    } = processed_but_unexecuted_shutdown();
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let supervisor_id = register_supervisor(&cas_dir);
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let mut held = cas_types::Task::new("cas-held1".into(), "held by idle-claude".into());
    held.assignee = Some("idle-claude".into());
    held.status = cas_types::TaskStatus::InProgress;
    tasks.add(&held).unwrap();
    daemon.app.set_factory_session_name_for_test(SESSION);
    for (name, _) in &pids {
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut worker = agents.get(&format!("agent-{name}")).unwrap();
        worker.factory_session = Some(SESSION.into());
        agents.update(&worker).unwrap();
    }
    let mut elsewhere = cas_types::Agent::new("agent-elsewhere".into(), "idle-codex".into());
    elsewhere.role = cas_types::AgentRole::Worker;
    elsewhere.factory_session = Some("another-session".into());
    open_agent_store(&cas_dir).unwrap().register(&elsewhere).unwrap();
    for (id, holder, status) in [
        ("cas-held2", "agent-idle-codex", cas_types::TaskStatus::Open),
        ("cas-held3", "agent-idle-codex", cas_types::TaskStatus::Blocked),
        ("cas-foreign", "agent-elsewhere", cas_types::TaskStatus::Open),
    ] {
        let mut task = cas_types::Task::new(id.into(), format!("held by {holder}"));
        task.assignee = Some(holder.into());
        task.status = status;
        tasks.add(&task).unwrap();
    }

    daemon.process_pending_spawns().await;

    for (name, pid) in &pids {
        assert!(
            wait_until(Duration::from_secs(5), || !alive(*pid)),
            "{name} stops"
        );
    }
    assert_ne!(
        tasks.get("cas-held1").unwrap().assignee.as_deref(),
        Some("idle-claude"),
        "GH #197: the stopped worker's task is released"
    );
    for id in ["cas-held2", "cas-held3"] {
        assert_eq!(tasks.get(id).unwrap().assignee, None, "{id} is held by id and released");
    }
    assert_eq!(tasks.get("cas-foreign").unwrap().assignee.as_deref(), Some("agent-elsewhere"));
    let notices = crate::store::open_supervisor_queue_store(&cas_dir)
        .unwrap()
        .peek(&supervisor_id, 50)
        .unwrap();
    assert!(
        notices
            .iter()
            .all(|notice| notice.event_type != "worker_died"),
        "a requested shutdown raises no death alarm: {:?}",
        notices
            .iter()
            .map(|notice| &notice.event_type)
            .collect::<Vec<_>>()
    );
    assert!(wait_until(Duration::from_secs(10), || shutdown_row_state(&cas_dir, request_id).1.is_some()));
    let detail = shutdown_row_state(&cas_dir, request_id).1.unwrap();
    for (name, _) in &pids {
        assert!(detail.contains(name.as_str()), "{name} is listed: {detail}");
    }
    for id in ["cas-held1", "cas-held2", "cas-held3"] {
        assert!(detail.contains(id), "the released task is listed: {detail}");
    }
    assert!(!detail.contains("cas-foreign"), "{detail}");
    let rows = open_prompt_queue_store(&cas_dir).unwrap().peek_all(100).unwrap();
    assert!(
        rows.iter().all(|row| !row.source.contains("worker-died")
            && !row.prompt.contains(&format!("shutdown request {request_id}"))),
        "no death relay and no shutdown receipt: {rows:#?}"
    );
}

/// cas-c1a2 (GH #1178): a recycle relaunches the SAME pane name, and the
/// daemon's pane buffers are keyed by name and only ever appended to
/// (relay.rs `buffer_pane_output`). The replacement's register-timeout
/// diagnostic therefore quoted the previous session's transcript ("the pane
/// still showed the old session's transcript"), so the operator could not see
/// what the relaunched Codex actually printed. A successful stop drops its
/// buffer; a refused launch must preserve the still-running session instead.
#[tokio::test(flavor = "current_thread")]
pub async fn recycle_refusal_preserves_the_running_sessions_pane_buffer_cas_08e6() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    let name = "idle-codex";
    register_idle_worker(&cas_dir, name);
    daemon
        .app
        .adopt_worker_pane_for_test(idle_worker_pane(name, cas_mux::SupervisorCli::Codex));
    daemon.buffer_pane_output(name, b"OLD SESSION TRANSCRIPT: every prior delivery\r\n");

    // A known launch refusal leaves the existing pane and its transcript
    // untouched. Successful relaunch transcript clearing is covered below.
    let refused = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Claude,
        model: Some("claude-haiku-4-5".to_string()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    open_spawn_queue_store(&cas_dir)
        .unwrap()
        .enqueue_recycle(
            name,
            Some(&serde_json::to_string(&refused).unwrap()),
            Some(SESSION),
        )
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    daemon.process_pending_spawns().await;

    let tail = daemon
        .pane_buffers
        .get(name)
        .map(|buffer| buffer.as_plain_text())
        .unwrap_or_default();
    assert!(
        tail.contains("OLD SESSION TRANSCRIPT"),
        "a refused relaunch must retain the running session's transcript: {tail}"
    );
}

/// Exercise a real same-name relaunch with more old output than the replay
/// buffer can hold. The fake Codex emits one short startup line and stays
/// alive without registering, so the real timeout path has to diagnose it.
#[tokio::test(flavor = "current_thread")]
pub async fn long_transcript_recycle_timeout_quotes_only_replacement_cas_c1a2() {
    if !run_hermetic_recycle_child(
        "long_transcript_recycle_timeout_quotes_only_replacement_cas_c1a2",
    ) {
        long_transcript_recycle(false, cas_mux::SupervisorCli::Codex).await;
    }
}

/// Block the store worker until the real recycle has queued the replacement's
/// brief, reproducing cleanup that loses a race with an unregistered successor.
#[tokio::test(flavor = "current_thread")]
pub async fn dead_pane_recycle_preserves_resume_after_store_worker_catches_up_cas_b0ac() {
    if run_hermetic_recycle_child(
        "dead_pane_recycle_preserves_resume_after_store_worker_catches_up_cas_b0ac",
    ) {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&cas_dir);
    daemon.app.set_factory_session_name_for_test(SESSION);
    let name = "dead-pane-recycle";
    register_idle_worker(&cas_dir, name);
    let agents = open_agent_store(&cas_dir).unwrap();
    let mut old = agents.get(&format!("agent-{name}")).unwrap();
    old.factory_session = Some(SESSION.into());
    // SessionEnd may retire the old identity before its pane disappears.
    // Its dead PID cannot vouch for the unregistered same-name replacement.
    old.status = cas_types::AgentStatus::Shutdown;
    old.pid = Some(i32::MAX as u32);
    agents.update(&old).unwrap();
    assert!(!daemon.app.worker_names().iter().any(|worker| worker == name));
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-resume-race".into(), "Continue held work".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(name.into());
    tasks.add(&task).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let spec = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Codex,
        model: Some("gpt-6.1-sol".into()),
        effort: Some(cas_mux::Effort::High),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let (blocked_tx, blocked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let store_worker = super::store_worker::global();
    assert!(store_worker.submit("pause before dead-worker cleanup", move || {
        blocked_tx.send(()).unwrap();
        // Dropping the sender on assertion failure also releases the worker.
        let _ = release_rx.recv();
    }));
    blocked_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    open_spawn_queue_store(&cas_dir).unwrap().enqueue_recycle(
        name, Some(&serde_json::to_string(&spec).unwrap()), Some(SESSION),
    ).unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    daemon.process_pending_spawns().await;
    let brief = queue.peek_all(100).unwrap().into_iter().find(|row| {
        row.target == name && row.prompt.contains(&task.id)
    }).expect("the replacement's resume brief is queued before the store worker catches up");
    assert!(daemon.app.mux.get(name).is_some(), "replacement pane launched");
    assert_eq!(agents.list(None).unwrap().len(), 1, "replacement has not registered");
    release_tx.send(()).unwrap();
    assert!(store_worker.wait_idle(Duration::from_secs(10)), "delayed cleanup completed");
    assert_eq!(agents.get(&old.id).unwrap().status, cas_types::AgentStatus::Shutdown);
    daemon.process_prompt_queue().await.unwrap();
    assert_ne!(queue.message_delivery_report(brief.id).unwrap().unwrap().pending_reason,
        Some(cas_store::PendingReason::ShutdownCancelled),
        "selection must preserve the unregistered replacement's resume brief");
    let mut replacement = cas_types::Agent::new("replacement-id".into(), name.into());
    replacement.factory_session = Some(SESSION.into());
    agents.register(&replacement).unwrap();
    let inbox = queue.poll_unseen_for_recipient(name, Some(SESSION), 100).unwrap();
    assert!(inbox.iter().any(|row| row.id == brief.id), "replacement receives its resume brief");
    let held = tasks.get(&task.id).unwrap();
    assert_eq!(held.status, cas_types::TaskStatus::InProgress);
    assert_eq!(held.assignee.as_deref(), Some(name), "recycle retains the replacement's work");
}

/// cas-35f6: both supervisor recovery routes keep the dead worker's checkout.
#[tokio::test(flavor = "current_thread")]
pub async fn same_name_spawn_recovers_dead_pane_cas_35f6() {
    if !run_hermetic_recycle_child("same_name_spawn_recovers_dead_pane_cas_35f6") {
        recover_worker(false, Some(cas_types::AgentStatus::Stale), "own").await;
    }
}

/// Recover a worker holding a local-only commit: by recycle or same-name spawn when
/// it died with `death`, or by recycle while it is still alive (`None`). `ownership`
/// names who holds a build in its worktree, or `none` for no build.
pub async fn recover_worker(recycle: bool, death: Option<cas_types::AgentStatus>, ownership: &str) {
    use crate::worktree::{WorktreeConfig, WorktreeManager};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let account = env.home().join(".codex");
    std::fs::create_dir(&account).unwrap();
    std::fs::write(account.join("auth.json"), "{}").unwrap();
    let repo = env.home().join("project");
    std::fs::create_dir(&repo).unwrap();
    env.set_current_dir(&repo);
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git").current_dir(cwd).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&repo, &["init", "-qb", "main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.invalid"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "base"]);
    let cas = crate::store::init_cas_dir(&repo).unwrap();
    // Recovery tests preserve unpublished work; disk admission has its own
    // coverage and must not depend on the runner's available tmpfs space.
    std::fs::write(cas.join("config.toml"), "[factory]\nspawn_min_free_gib = 0\n").unwrap();
    env.set("CAS_ROOT", &cas);
    // Concurrent test processes (nextest's own run and the whole-module child)
    // run this fixture at once. A Stale row's liveness falls back to a host-wide
    // CAS_AGENT_NAME scan, so a shared name lets one process's live pane make
    // the other's dead worker look alive.
    let name = format!("recover-worker-{}", std::process::id());
    let name = name.as_str();
    let branch = format!("factory/{name}-cas-beef");
    let mut manager = WorktreeManager::new(&repo, WorktreeConfig {
        enabled: true, base_path: cas.join("worktrees").display().to_string(),
        branch_prefix: "factory/".into(), cleanup_on_close: false,
        ..Default::default()
    }).unwrap();
    let worker = manager.create_for_worker(name).unwrap().path.clone();
    git(&worker, &["switch", "-qc", &branch]);
    std::fs::write(worker.join("precious"), "unpublished work").unwrap();
    git(&worker, &["add", "precious"]);
    git(&worker, &["commit", "-qm", "unpublished"]);
    let tip = git(&worker, &["rev-parse", "HEAD"]);
    assert_eq!(git(&worker, &["rev-list", "--count", "main..HEAD"]), "1");
    let mut daemon = daemon(&cas);
    daemon.app.set_factory_session_name_for_test(SESSION);
    daemon.app.set_worktree_manager_for_test(manager);
    register_idle_worker(&cas, name);
    let agents = open_agent_store(&cas).unwrap();
    let mut old = agents.get(&format!("agent-{name}")).unwrap();
    old.factory_session = Some(SESSION.into());
    old.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    old.metadata.insert("clone_path".into(), worker.display().to_string());
    old.metadata.insert("worker_cli".into(), "codex".into());
    old.metadata.insert("worker_model".into(), "gpt-6.1-sol".into());
    let tasks = crate::store::open_task_store_local(&cas).unwrap();
    let mut task = cas_types::Task::new("cas-recover".into(), "Continue unpublished work".into());
    task.assignee = Some(name.into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let pid = pane.process_group_id().unwrap();
    old.pid = Some(pid);
    agents.update(&old).unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    assert!(daemon.app.prepare_worker_spawn(Some(name), true, None).is_err(),
        "a live same-name worker is never replaced by spawn");
    let package = worker.join("apps/backend");
    std::fs::create_dir_all(&package).unwrap();
    if ownership == "lost-package-run" {
        let log = cas.join("lost-run.log");
        std::fs::write(&log, "").unwrap();
        let now = chrono::Utc::now();
        assert!(crate::factory_worker_runs::register(&cas, &package, &log, now - chrono::Duration::minutes(3))
            .unwrap().is_some());
        crate::factory_worker_runs::reconcile(&cas, Some(SESSION), now).unwrap();
        let run = crate::factory_worker_runs::snapshot(&cas, name, None, now).unwrap();
        assert!(!run.running);
        assert_eq!(run.completion.unwrap().exit_code, None);
    }
    struct Build(std::process::Child);
    impl Drop for Build {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let mut build = if recycle && !matches!(ownership, "none" | "lost-package-run") {
        let log = cas.join("build.log");
        std::fs::write(&log, "").unwrap();
        let run = crate::factory_worker_runs::register(&cas, &package, &log, chrono::Utc::now()).unwrap().unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "factory_app_tests::shutdown::recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6", "--test-threads=1"])
            .env("CAS_63ED_BUILD", &cas).env("CAS_63ED_WORKTREE", &worker).env("CAS_63ED_RUN", &run)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
            .spawn().unwrap();
        let mut child = Build(child);
        tokio::time::timeout(Duration::from_secs(20), async {
            while !cas.join("build-ready").exists() {
                assert!(child.0.try_wait().unwrap().is_none());
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(crate::factory_target_cache::owner::for_retirement(&cas, &worker).err().unwrap().kind(), std::io::ErrorKind::WouldBlock);
        // Replay holders that must remain visible instead of waiting forever.
        let path = cas.join("worker-runs").join(format!("{run}.json"));
        let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        match ownership {
            "foreign-session" => record["session"] = "another-session".into(),
            "unregistered" => record["worker_id"] = "unregistered-worker".into(),
            "completed" => {
                record["finished_at"] = chrono::Utc::now().to_rfc3339().into();
                record["exit_code"] = 0.into();
            }
            "own" | "own-stuck" => {}
            _ => panic!("unknown fixture ownership"),
        }
        std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        Some(child)
    } else { None };
    if let Some(status) = death {
        // Kill only this fixture's child; consume its real PTY exit event.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (_, events) = daemon.app.mux.poll_batch();
                if events.iter().any(|event| matches!(event, cas_mux::MuxEvent::PaneExited { pane_id, .. } if pane_id == name)) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("killed worker emits its exit");
        // The crash handler retains the checkout because the worker holds work.
        daemon.app.mark_worker_crashed(name).await;
        daemon.app.join_worker_worktree_cleanups();
        old.status = status;
        agents.update(&old).unwrap();
    }
    let spec = cas_mux::WorkerSpec {
        cli: cas_mux::SupervisorCli::Codex, model: Some("gpt-6.1-sol".into()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    if recycle {
        let core = test_hooks().core(cas.clone());
        let service = core.service();
        let action = if ownership == "lost-package-run" { "clear_context" } else { "recycle_worker" };
        let req = serde_json::from_value(serde_json::json!({"action":action, "target":name})).unwrap();
        service.factory_request(rmcp::handler::server::wrapper::Parameters(req))
            .await.expect("supervisor can recycle a worker whose unpublished work is committed");
        daemon.enqueue_spawn_requests().unwrap();
        let request_id = match daemon.pending_spawns.front().unwrap() {
            super::super::PendingSpawn::Recycle { request_id, .. } => *request_id,
            _ => panic!("unexpected lifecycle action"),
        };
        let supervisor = daemon.app.supervisor_name().to_string();
        let supervisor_rows = || open_prompt_queue_store(&cas).unwrap().peek_all(100).unwrap()
            .into_iter().filter(|row| row.target == supervisor).map(|row| row.id).collect::<Vec<_>>();
        let before = supervisor_rows();
        daemon.process_pending_spawns().await;
        if let Some(child) = build.as_mut().filter(|_| !ownership.starts_with("own")) {
            assert!(!daemon.pending_spawns.iter().any(|pending| matches!(pending,
                super::super::PendingSpawn::Recycle { request_id: id, .. } if *id == request_id)));
            assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas, request_id).0.as_deref() == Some(SpawnLifecycleState::Failed.as_str())));
            assert!(!daemon.spawn_verifications.contains_key(name));
            assert!(wait_until(Duration::from_secs(15), || supervisor_rows().len() == before.len() + 1));
            use std::io::Write;
            child.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
            assert!(child.0.wait().unwrap().success());
            assert_eq!(git(&worker, &["rev-parse", "HEAD"]), tip);
            assert_eq!(std::fs::read_to_string(worker.join("precious")).unwrap(), "unpublished work");
            return;
        }
        if let Some(child) = build.as_mut() {
            assert!(daemon.pending_spawns.iter().any(|pending| matches!(pending,
                super::super::PendingSpawn::Recycle { request_id: id, name: held, .. } if *id == request_id && held == name)));
            assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas, request_id).0.as_deref() == Some(SpawnLifecycleState::Provisioning.as_str())));
            assert!(!daemon.spawn_verifications.contains_key(name));
            assert_eq!(supervisor_rows(), before);
            use std::io::Write;
            if ownership == "own-stuck" {
                for pending in daemon.pending_spawns.iter_mut() {
                    if let super::super::PendingSpawn::Recycle { hold_until, .. } = pending {
                        assert!(hold_until.is_some(), "waiting for a live build started a bounded hold");
                        *hold_until = Some(Instant::now());
                    }
                }
                daemon.process_pending_spawns().await;
                assert!(daemon.pending_spawns.is_empty(), "the failed request is not retried");
                assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas, request_id).0.as_deref() == Some(SpawnLifecycleState::Failed.as_str())));
                assert!(wait_until(Duration::from_secs(15), || supervisor_rows().len() == before.len() + 1));
                assert!(child.0.try_wait().unwrap().is_none(), "the stuck build is not stopped");
                child.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
                assert!(child.0.wait().unwrap().success());
                return;
            }
            child.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
            assert!(child.0.wait().unwrap().success());
        }
        daemon.process_pending_spawns().await;
        daemon.app.join_worker_worktree_cleanups();
        daemon.process_pending_spawns().await;
        assert!(daemon.spawn_verifications.contains_key(name), "replacement launched: {:?}", daemon.app.error_message);
        let mut replacement = cas_types::Agent::new_with_role(
            daemon.app.mux.get(name).unwrap().harness_session_id().unwrap(), name.into(), cas_types::AgentRole::Worker);
        replacement.factory_session = Some(SESSION.into());
        agents.register(&replacement).unwrap();
        daemon.reconcile_spawn_verifications().await;
        assert!(wait_until(Duration::from_secs(15), || shutdown_row_state(&cas, request_id).0.as_deref() == Some(SpawnLifecycleState::Registered.as_str())));
        assert_eq!(supervisor_rows(), before);
    } else {
        // The named spawn consumer uses this same prepare/provision/finish path.
        let prep = daemon.app.prepare_worker_spawn(Some(name), true, None).unwrap();
        let prepared = crate::factory::app::with_spawn_available_bytes_for_test(
            5 * 1024 * 1024 * 1024,
            || prep.run(),
        ).unwrap();
        daemon.app.finish_worker_spawn(prepared, None, Some(spec), None)
            .expect("same-name spawn reaps the exited pane");
    }
    assert_ne!(daemon.app.mux.pane_process_group_id(name), Some(pid));
    let cwd = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(cwd) = std::fs::read_to_string(env.home().join("replacement-cwd"))
                && cwd.ends_with('\n')
            {
                break cwd;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("replacement publishes its complete working directory");
    assert_eq!(std::fs::canonicalize(cwd.trim()).unwrap(), std::fs::canonicalize(&worker).unwrap());
    assert_eq!(git(&worker, &["branch", "--show-current"]), branch);
    assert_eq!(git(&worker, &["rev-parse", "HEAD"]), tip);
    assert_eq!(std::fs::read_to_string(worker.join("precious")).unwrap(), "unpublished work");
    assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(name));
    daemon.app.mux.kill_worker(name, true).await.unwrap();
}

/// Keep harness discovery local to a child process, including the CAS binary
/// required by the Codex PTY preflight. Neither stand-in uses the host install.
pub fn run_hermetic_recycle_child(test_name: &str) -> bool {
    let test_name = if test_name.contains("::") {
        test_name.to_owned()
    } else {
        format!("factory::daemon::runtime::shutdown_tests::{test_name}")
    };
    use std::os::unix::fs::PermissionsExt;

    if std::env::var_os("CAS_C1A2_RECYCLE_CHILD").is_some() {
        return false;
    }
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for (name, script) in [
        (
            "codex",
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'codex-cli 0.0.0-test\\n'; exit 0; fi\nif [ \"$1\" = login ] && [ \"$2\" = status ]; then exit 0; fi\npwd > \"$HOME/replacement-cwd\"\nprintf '\\033[32m{REPLACEMENT_STARTUP}\\033[0m\\n'\nexec /bin/sleep 300\n"
            ),
        ),
        ("codex-code-mode-host", "#!/bin/sh\nexit 0\n".into()),
        ("claude", format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.316 (Claude Code)'; exit 0; fi\nif [ \"$1\" = --help ]; then echo '--mcp-config --strict-mcp-config --effort'; exit 0; fi\nprintf '%s\\n' \"$CAS_ROOT\" > \"$CAS_ROOT/replacement-root\"\nfor last; do :; done\nbrief=$(printf '%s\\n' \"$last\" | tail -n 1 | sed 's/^\"//; s/\"$//')\nif [ -f \"$brief\" ]; then cat \"$brief\" > \"$CAS_ROOT/replacement-brief\"; fi\nprintf '{REPLACEMENT_STARTUP}\\n'\nif [ -f \"$CAS_ROOT/exit-on-input\" ]; then read -r input; exit 0; fi\nexec /bin/sleep 300\n")),
        ("cas", "#!/bin/sh\nexit 0\n".into()),
    ] {
        let executable = bin.join(name);
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths([bin, "/usr/bin".into(), "/bin".into()]).unwrap();
    let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join(".config"))
        .env("PATH", path)
        .env("CAS_C1A2_RECYCLE_CHILD", "1")
        .arg(&test_name)
        .arg("--exact")
        .arg("--test-threads=1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "hermetic {test_name}:\n{stdout}\n{stderr}"
    );
    crate::test_child::assert_passed(&stdout, &test_name);
    true
}

pub async fn consume_queued_shutdowns(daemon: &mut FactoryDaemon) -> Vec<i64> {
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let controls: Vec<_> = open_spawn_queue_store(&cas_dir)
        .unwrap()
        .peek(100)
        .unwrap()
        .into_iter()
        .filter(|request| request.action == cas_store::SpawnAction::Shutdown)
        .map(|request| request.id)
        .collect();
    // The real job lanes poll ingress asynchronously: do not mistake a
    // submitted-but-unconsumed shutdown for a surviving replacement.
    let deadline = Instant::now() + Duration::from_secs(10);
    while controls.iter().any(|id| {
        !matches!(
            shutdown_row_state(&cas_dir, *id).0.as_deref(),
            Some("stopped" | "failed")
        )
    }) {
        daemon.enqueue_spawn_requests().unwrap();
        daemon.process_pending_spawns().await;
        assert!(
            Instant::now() < deadline,
            "shutdown controls never consumed: {controls:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    controls
}

pub async fn long_transcript_recycle(register_replacement: bool, cli: cas_mux::SupervisorCli) {
    const NAME: &str = "long-history-codex";
    const OLD: &str = "OLD SESSION TRANSCRIPT: prior delivery\r\n";
    const NEW: &str = REPLACEMENT_STARTUP;
    // Native nextest cases and the scrubbed whole-module child run in parallel.
    // Containment scopes use session + worker name, so each process needs its
    // own session even though its registry and HOME are already isolated.
    let factory_session = format!("{SESSION}-{}", std::process::id());
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    // Status honors CAS_ROOT; read this fixture's registry rather than temp_home's.
    env.set("CAS_ROOT", &cas_dir);
    env.set_current_dir(dir.path());

    let mut daemon = daemon(&cas_dir);
    daemon.session_name = factory_session.clone();
    register_idle_worker(&cas_dir, NAME);
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let handoff = {
        let artifacts = crate::config::resolved_factory_artifacts_root(
            crate::config::Config::load(&cas_dir).unwrap_or_default().factory().artifacts_root.as_deref(),
        );
        let [directory, _] = crate::config::factory_task_artifact_dirs(&cas_dir, &artifacts, "cas-recycled-held");
        directory.join("HANDOFF.md")
    };
    if register_replacement {
        std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        std::fs::write(&handoff, "checkpoint").unwrap();
        // The daemon fixture otherwise has no factory session and refuses
        // phantom teardown before it can ever enqueue the shutdown.
        daemon.app.set_factory_session_name_for_test(&factory_session);
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut old_registration = agents.get(&format!("agent-{NAME}")).unwrap();
        old_registration.factory_session = Some(factory_session.clone());
        agents.update(&old_registration).unwrap();
        let mut held =
            cas_types::Task::new("cas-recycled-held".into(), "Resume after recycle".into());
        held.assignee = Some(NAME.into());
        held.status = cas_types::TaskStatus::InProgress;
        tasks.add(&held).unwrap();
        agents.try_claim(&held.id, &old_registration.id, 1800, None).unwrap();
        let peer = "roster-peer";
        register_idle_worker(&cas_dir, peer);
        let mut registration = agents.get(&format!("agent-{peer}")).unwrap();
        registration.factory_session = Some(factory_session.clone());
        agents.update(&registration).unwrap();
        daemon.app.adopt_worker_pane_for_test(idle_worker_pane(peer, cas_mux::SupervisorCli::Codex));
        // This is how a zero-worker boot precedes later dynamic spawns.
        let metadata = crate::factory::create_metadata(
            &factory_session, std::process::id(), daemon.app.supervisor_name(), &[], None,
            Some(dir.path().to_str().unwrap()), None,
        );
        crate::factory::SessionManager::new().save_metadata(&metadata).unwrap();
    }
    let old = idle_worker_pane(NAME, cas_mux::SupervisorCli::Codex);
    let old_pid = old.process_group_id().unwrap();
    daemon.app.adopt_worker_pane_for_test(old);
    let old_generation = daemon.app.phantom_worker_target(NAME);
    daemon.buffer_pane_output(NAME, OLD.repeat(4_000).as_bytes());
    daemon.buffer_pane_output("unrelated-worker", b"unrelated live output");
    assert!(
        daemon.pane_buffers[NAME]
            .as_plain_text()
            .contains(OLD.trim())
    );

    let account = dir.path().join("selected-account");
    std::fs::create_dir(&account).unwrap();
    let spec = cas_mux::WorkerSpec {
        cli,
        model: Some(if cli == cas_mux::SupervisorCli::Claude { "claude-opus-5-5" } else { "gpt-6.1-sol" }.into()),
        effort: Some(cas_mux::Effort::High),
        config_dir: (cli == cas_mux::SupervisorCli::Claude).then(|| account.display().to_string()),
        ..cas_mux::WorkerSpec::builtin_default()
    };
    let request_id = open_spawn_queue_store(&cas_dir)
        .unwrap()
        .enqueue_recycle(
            NAME,
            Some(&serde_json::to_string(&spec).unwrap()),
            Some(&factory_session),
        )
        .unwrap();
    daemon.enqueue_spawn_requests().unwrap();
    daemon.process_pending_spawns().await;
    assert!(
        !alive(old_pid),
        "the old process stopped before the relaunch: {:?}",
        shutdown_row_state(&cas_dir, request_id)
    );
    let verification = daemon.spawn_verifications.get(NAME).unwrap_or_else(|| {
        panic!(
            "relaunch awaits registration: {:?}",
            shutdown_row_state(&cas_dir, request_id)
        )
    });
    assert_eq!(verification.request_id, Some(request_id));
    assert_eq!(daemon.app.harness_for(NAME), cli);
    assert_eq!(daemon.app.mux.effective_worker_spec(NAME, None), spec);
    if register_replacement && cli == cas_mux::SupervisorCli::Codex {
        // SessionStart runs while the predecessor's lease has been released,
        // before the replacement can register or re-take it.
        assert_eq!(test_hooks().cleanup_orphaned_tasks(&cas_dir), 0);
        assert_eq!(tasks.get("cas-recycled-held").unwrap().status, cas_types::TaskStatus::InProgress);
    }

    // Drive the real mux output handler; the child, not the test, emits NEW.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, events) = daemon.app.mux.poll_batch();
        for event in events {
            daemon.handle_mux_event(event).await;
        }
        if daemon
            .pane_buffers
            .get(NAME)
            .is_some_and(|buffer| buffer.as_plain_text().contains(NEW))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "replacement startup line never arrived"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    if register_replacement {
        if cli == cas_mux::SupervisorCli::Claude {
            assert_eq!(std::fs::read_to_string(cas_dir.join("replacement-root")).unwrap().trim(), cas_dir.to_str().unwrap());
            let launch_brief = std::fs::read_to_string(cas_dir.join("replacement-brief"))
                .expect("a Claude replacement is launched with the resume brief");
            assert!(launch_brief.contains("cas-recycled-held"), "{launch_brief}");
            assert!(launch_brief.contains(handoff.to_str().unwrap()), "{launch_brief}");
            // ... and the gated queue does not send it a second copy.
            assert!(
                open_prompt_queue_store(&cas_dir)
                    .unwrap()
                    .peek_all(100)
                    .unwrap()
                    .iter()
                    .all(|row| row.target != NAME || !row.prompt.contains("cas-recycled-held")),
                "only a Codex replacement takes its brief through the queue"
            );
        }
        let replacement_pid = daemon.app.mux.pane_process_group_id(NAME).unwrap();
        assert_ne!(replacement_pid, old_pid, "recycle started a new process");
        // The old registration is retired, but the replacement has not
        // registered. A write makes this a changed-DB director snapshot.
        // Under load the bounded first attempt can lose to a busy store: the row is
        // marked stale and retirement is deferred to the store worker, which must
        // still finish it.
        let retirement_deadline = Instant::now() + Duration::from_secs(30);
        let old_registration = loop {
            let row = open_agent_store(&cas_dir)
                .unwrap()
                .get(&format!("agent-{NAME}"))
                .unwrap();
            if row.status == cas_types::AgentStatus::Shutdown || Instant::now() >= retirement_deadline {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(old_registration.status, cas_types::AgentStatus::Shutdown);
        let mut held = tasks.get("cas-recycled-held").unwrap();
        held.notes = "Replacement is waiting to register".into();
        tasks.update(&held).unwrap();

        // Drive the actual async read -> apply -> store-worker dispatch in
        // lifecycle.rs, rather than the synchronous refresh shortcut.
        daemon.queue_jobs =
            super::prompt_queue_jobs::QueueJobs::start(cas_dir.clone(), daemon.app.project_scope());
        let mut refresh = super::director_refresh::DirectorRefresh::new()
            .with_process_table(|| Box::new(EmptyProcessTable));
        let store_worker = super::store_worker::StoreWorker::start();
        let progress = super::loop_watchdog::LoopProgress::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut due = true;
        loop {
            if daemon
                .director_refresh_pass(&mut refresh, due, &store_worker, &progress)
                .await
            {
                break;
            }
            due = false;
            assert!(
                Instant::now() < deadline,
                "async director snapshot never applied"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            store_worker.wait_idle(Duration::from_secs(5)),
            "phantom dispatch never completed"
        );
        store_worker.drain(Duration::from_secs(5));
        let session = daemon
            .app
            .mux
            .get(NAME)
            .unwrap()
            .harness_session_id()
            .unwrap();
        let mut replacement = cas_types::Agent::new(session, NAME.into());
        replacement.role = cas_types::AgentRole::Worker;
        replacement.factory_session = Some(factory_session.clone());
        if cli == cas_mux::SupervisorCli::Codex {
            replacement.metadata.insert("worker_cli".into(), "codex".into());
            replacement.metadata.insert("clone_path".into(), dir.path().display().to_string());
            replacement.metadata.insert("worker_account_dir".into(), account.display().to_string());
            let sessions = account.join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            let rollout = sessions.join("rollout-retired-native.jsonl");
            let write_usage = |input| {
                let meta = serde_json::json!({"type":"session_meta", "payload":{
                    "cwd":dir.path(), "source":"cli", "originator":"codex-tui"}});
                let usage = serde_json::json!({"type":"event_msg", "payload":{"type":"token_count",
                    "info":{"last_token_usage":{"input_tokens":input}, "model_context_window":475000}}});
                std::fs::write(&rollout, format!("{meta}\n{usage}\n")).unwrap();
            };
            write_usage(426726);
            let boundary = crate::factory_context_reset::worker_recycle_boundary(&cas_dir, &factory_session, NAME).unwrap();
            let retired_at: std::time::SystemTime = (boundary - chrono::Duration::seconds(10)).into();
            std::fs::File::open(&rollout).unwrap().set_modified(retired_at).unwrap();
            let path = cas_observe::transcripts::worker_transcript_path_for_agent(&cas_dir, &replacement).unwrap();
            assert_eq!(cas_observe::context_usage::worker_context_usage(&cas_dir, &replacement, &path), None);
            // Valid current-session usage can precede CAS registration.
            write_usage(427372);
            let current_at: std::time::SystemTime = (boundary + (replacement.registered_at - boundary) / 2).into();
            std::fs::File::open(&rollout).unwrap().set_modified(current_at).unwrap();
            assert_eq!(cas_observe::context_usage::worker_context_usage(&cas_dir, &replacement, &path).unwrap().input_tokens, 427372);
            write_usage(28000);
            assert_eq!(cas_observe::context_usage::worker_context_usage(&cas_dir, &replacement, &path).unwrap().input_tokens, 28000);
        }
        open_agent_store(&cas_dir)
            .unwrap()
            .register(&replacement)
            .unwrap();
        if cli == cas_mux::SupervisorCli::Claude {
            crate::factory_hook_canary::record_session_start(&cas_dir, NAME, &replacement.id).unwrap();
        }
        // A delayed store-worker callback for the retired generation must
        // also remain harmless after same-name registration.
        crate::factory::app::queue_phantom_worker_teardowns(
            &cas_dir,
            &factory_session,
            &[old_generation],
        );
        let controls = consume_queued_shutdowns(&mut daemon).await;
        let held = tasks.get("cas-recycled-held").unwrap();
        assert_eq!(
            daemon.app.mux.pane_process_group_id(NAME),
            Some(replacement_pid),
            "retired-session shutdown must preserve replacement; controls={controls:?}, task={:?}/{:?}",
            held.status,
            held.assignee,
        );
        assert!(
            wait_until(Duration::from_secs(5), || cas_runtime::process_liveness::pid_alive(replacement_pid)),
            "replacement pid {replacement_pid} did not become live before the deadline; controls={controls:?}"
        );
        let held = tasks.get("cas-recycled-held").unwrap();
        assert_eq!(held.status, cas_types::TaskStatus::InProgress);
        assert_eq!(held.assignee.as_deref(), Some(NAME));
    } else {
        // Expire verification without sleeping through the registration timeout.
        daemon
            .spawn_verifications
            .get_mut(NAME)
            .unwrap()
            .launched_at = Instant::now() - Duration::from_secs(600);
    }
    daemon.reconcile_spawn_verifications().await;
    let (state, detail) = shutdown_row_state(&cas_dir, request_id);
    if register_replacement {
        assert_eq!(
            state.as_deref(),
            Some(SpawnLifecycleState::Registered.as_str()),
            "{detail:?}"
        );
        let output = daemon.pane_buffers[NAME].as_plain_text();
        // A PTY can also echo its startup cursor-position reply. Assert the
        // session boundary independently of that terminal handshake.
        assert!(output.contains(NEW), "replacement output is retained");
        assert!(
            !output.contains(OLD.trim()),
            "a registered replacement must not replay the old session"
        );
        assert!(
            output.len() < 2_000,
            "the short new output is not padded with old history"
        );
        // A real two-pane spawn/recycle must durably retain both names,
        // including while the same-name replacement registers.
        let store_worker = super::store_worker::StoreWorker::start();
        daemon.flush_epic_focus_write(&store_worker);
        assert!(store_worker.wait_idle(Duration::from_secs(5)));
        let session = crate::factory::SessionManager::new().find_session(Some(&factory_session)).unwrap().unwrap();
        let mut names: Vec<_> = session.metadata.workers.iter().map(|worker| worker.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec![NAME, "roster-peer"]);
        let status = delivery_host().build_bridge_status(&session, &cas_dir, 20).unwrap();
        assert_eq!(
            status["session"]["workers"].as_array().map(Vec::len), Some(2),
            "Team status retains both lanes; observed={:?}, metadata={names:?}",
            status["session"]["workers"],
        );

        // A teardown of this actual generation must still reap it and
        // release its binding; generation checks are not a blanket bypass.
        let target = daemon.app.phantom_worker_target(NAME);
        let replacement_pid = target.process_group_id.unwrap();
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut retired = agents
            .get(target.harness_session_id.as_deref().unwrap())
            .unwrap();
        retired.status = cas_types::AgentStatus::Shutdown;
        agents.update(&retired).unwrap();
        crate::factory::app::queue_phantom_worker_teardowns(&cas_dir, &factory_session, &[target]);
        consume_queued_shutdowns(&mut daemon).await;
        assert!(daemon.app.mux.pane_process_group_id(NAME).is_none());
        assert!(!cas_runtime::process_liveness::pid_alive(replacement_pid));
        assert_eq!(
            tasks.get("cas-recycled-held").unwrap().status,
            cas_types::TaskStatus::Open,
        );
        daemon.flush_epic_focus_write(&store_worker);
        assert!(store_worker.wait_idle(Duration::from_secs(5)));
        let session = crate::factory::SessionManager::new().find_session(Some(&factory_session)).unwrap().unwrap();
        assert_eq!(session.metadata.workers.iter().map(|worker| worker.name.as_str()).collect::<Vec<_>>(), vec!["roster-peer"]);
    } else {
        assert_eq!(
            state.as_deref(),
            Some(SpawnLifecycleState::Failed.as_str()),
            "{detail:?}"
        );
        let detail = detail.expect("timeout has a persisted reason");

        assert!(
            detail.contains(NEW),
            "timeout names the replacement's startup line: {detail}"
        );
        assert!(
            !detail.contains(OLD.trim()),
            "timeout must exclude the old transcript: {detail}"
        );
        let notices: Vec<_> = open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(100)
            .unwrap()
            .into_iter()
            .filter(|row| row.target == daemon.app.supervisor_name())
            .map(|row| row.prompt)
            .collect();
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("stage=register") && notice.contains(NEW)),
            "{notices:?}"
        );
        assert!(
            notices.iter().all(|notice| !notice.contains(OLD.trim())),
            "{notices:?}"
        );
    }
    assert_eq!(
        daemon.pane_buffers["unrelated-worker"].as_plain_text(),
        "unrelated live output"
    );
}
