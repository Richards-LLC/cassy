use super::super::lifecycle::lifecycle_test_hooks;
use super::super::supervisor_single_turn_tests::known_build_hash;
use super::*;

// app-test #[test]
pub fn opencode_supervisor_idle_boundary_uses_its_projected_session() {
    use cas_mux::{OpenCodeLiveness, OpenCodeSessionState, SupervisorCli};

    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut agent = cas_types::Agent::new_with_role(
        "opencode-lead".into(), "lead".into(), cas_types::AgentRole::Supervisor,
    );
    agent.factory_session = Some("factory-a".into());
    crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
    let idle = |session| command_turn_idle(&root, session, "lead", SupervisorCli::OpenCode);
    assert_eq!(idle("factory-a"), None);

    let path = cas_mux::opencode_session_state_path(&root, &agent.id);
    let mut state = OpenCodeSessionState::new(&agent.id, dir.path().to_string_lossy());
    state.opencode_session_id = Some("ses_lead".into());
    for (liveness, expected) in [(OpenCodeLiveness::Busy, false), (OpenCodeLiveness::Idle, true)] {
        state.liveness = liveness;
        state.last_event_at = Utc::now().timestamp_millis() as u64;
        cas_mux::persist_opencode_session_state(&path, &state).unwrap();
        assert_eq!(idle("factory-a"), Some(expected));
    }
    assert_eq!(idle("factory-b"), None);
}

// app-test #[test]
pub fn a_grok_turn_end_from_before_the_newest_turn_start_does_not_make_it_idle() {
    let dir = tempfile::tempdir().unwrap();
    let (updates, events) = (dir.path().join("updates.jsonl"), dir.path().join("events.jsonl"));
    let row = |kind: &str, time: &str| format!("{{\"type\":\"{kind}\",\"timestamp\":\"2026-12-10T{time}:00Z\"}}\n");
    std::fs::write(&updates, row("turn_started", "13:00") + &row("turn_started", "13:02")).unwrap();
    std::fs::write(&events, row("turn_ended", "13:01")).unwrap();
    assert_eq!(native_turn_idle(&updates, cas_mux::SupervisorCli::Grok), Some(false));
    std::fs::write(&events, row("turn_ended", "13:01") + &row("turn_ended", "13:03")).unwrap();
    assert_eq!(native_turn_idle(&updates, cas_mux::SupervisorCli::Grok), Some(true));
}

/// Claude Code's rewind menu as its docs list the options: an open native picker with no prompt.
fn rewind_picker() -> &'static str {
    "\x1bc\x1b[8;1HRewind\r\n\r\n  Restore code and conversation\r\n  Restore conversation\r\n  Restore code\r\n  Summarize from here\r\n  Never mind"
}
struct Child(std::process::Child);
impl Drop for Child { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
fn process() -> Child { Child(crate::bounded_process::Command::new("/bin/sleep").arg("120").spawn().unwrap()) }
/// A child that exited and is not reaped until dropped: it keeps its PID and start time.
fn zombie() -> Child {
    let child = Child(crate::bounded_process::Command::new("/bin/true").spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cas_runtime::process_liveness::pid_is_zombie(child.0.id()) {
        assert!(Instant::now() < deadline, "the child exits unreaped");
        std::thread::sleep(Duration::from_millis(1));
    }
    child
}
/// Register `pid` as the supervisor's live Cassy MCP, running `version`.
fn record(daemon: &FactoryDaemon, pid: u32, version: Option<&str>) {
    use cas_store::HistoryStore;
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.pid = Some(pid);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, pid);
    store.update(&agent).unwrap();
    let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), known_build_hash());
    epoch.pid = Some(pid.into()); epoch.version = version.map(str::to_owned);
    cas_store::SqliteHistoryStore::open(daemon.app.cas_dir()).unwrap().record_epoch(&epoch).unwrap();
}
/// The daemon's poll loop samples PTY silence; these fixtures do not run it.
fn quiet_for(daemon: &mut FactoryDaemon, name: &str, quiet: Duration) {
    let bytes = daemon.app.mux.pane_bytes_received(name).unwrap();
    daemon.last_pane_output_bytes.insert(name.into(), bytes);
    daemon.pane_silent_since.insert(name.into(), Instant::now() - quiet);
}

async fn wait_for_fixture_submit(daemon: &FactoryDaemon, root: &std::path::Path, previous_len: usize) {
    let input = root.join("input");
    // The harness can read the CR before the writer clears the pane's pending submit.
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.mux.pane_inject_busy(daemon.app.supervisor_name())
            || !std::fs::read(&input).unwrap()[previous_len..].ends_with(b"\r")
        {
            tokio::task::yield_now().await;
        }
    }).await.expect("the fixture received a new submit and the pane released it");
}

// app-test #[tokio::test(flavor = "current_thread")]
pub async fn queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    fn restart(mut daemon: FactoryDaemon) -> FactoryDaemon {
        let root = daemon.app.cas_dir().to_path_buf();
        let name = daemon.app.supervisor_name().to_owned();
        let pane = daemon.app.mux.remove_pane(&name);
        drop(daemon);
        for socket in ["test.sock", "gui.sock"] { std::fs::remove_file(root.join(socket)).unwrap(); }
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        if let Some(pane) = pane { daemon.app.mux.add_pane(pane); }
        daemon
    }
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.cc_session_id = Some("command-restart".into()); store.update(&agent).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let transcript = projects.join("command-restart.jsonl");
    let open = serde_json::json!({"type":"user","timestamp":Utc::now(),"message":{"role":"user","content":"work"}});
    std::fs::write(&transcript, format!("{open}\n")).unwrap();
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let run = Request::Run { command: Command::Compact, confirmed: false };
    let queued = daemon.dispatch_supervisor_command(run.clone(), "restart-queue".into(), owner.clone()).await.unwrap();
    assert!(matches!(queued, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    // A same-named earlier birth (reused PID, different start) left a queued
    // row, and a malformed row exists. Neither may be typed or block restore.
    let earlier = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"earlier-birth","command":"compact","phase":"queued","detail":"","output":"","interactive":false},
        "at":Utc::now(),"before":"","before_command":"","reload_before":null,"birth":{"daemon_pid":std::process::id(),"daemon_pid_starttime":0}});
    let malformed = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"malformed"}});
    for row in [earlier, malformed] {
        assert!(durable::write(daemon.app.cas_dir(), &daemon.session_name, &name, &row, durable::Write::Reserve).unwrap());
    }
    daemon = restart(daemon);
    let restored = daemon.dispatch_supervisor_command(Request::Status, "restart-queue".into(), owner.clone()).await.unwrap();
    assert!(matches!(restored, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    let earlier = daemon.dispatch_supervisor_command(Request::Status, "earlier-birth".into(), owner.clone()).await.unwrap();
    assert!(matches!(earlier, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
    // Stored terminal, so retention can collect it.
    assert!(durable::load(daemon.app.cas_dir(), &daemon.session_name, &name).unwrap().iter()
        .any(|row| row["receipt"]["client_ref"] == "earlier-birth" && row["receipt"]["phase"] == "refused"));
    let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
    assert!(daemon.dispatch_supervisor_command(Request::Status, "restart-queue".into(), foreign).await.is_err());
    daemon.dispatch_supervisor_command(run.clone(), "restart-queue".into(), owner.clone()).await.unwrap();
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    let end = serde_json::json!({"type":"assistant","timestamp":Utc::now(),"message":{"role":"assistant","stop_reason":"end_turn"}});
    std::fs::write(&transcript, format!("{open}\n{end}\n")).unwrap();
    assert_eq!(command_turn_idle(daemon.app.cas_dir(), &daemon.session_name, &name, cas_mux::SupervisorCli::Claude), Some(true));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            // Recovery and delivery must work without browser polling.
            daemon.advance_queued_command();
            if std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let input = std::fs::read(root.path().join("input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&input).matches("/compact").count(), 1);
    daemon = restart(daemon);
    let replay = daemon.dispatch_supervisor_command(run, "restart-queue".into(), owner.clone()).await.unwrap();
    assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
    assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯ draft".as_bytes()).unwrap();
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "never-sent".into(), owner.clone()).await.unwrap();
    // A long-running turn must not expire its fresh terminal refusal.
    let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "never-sent".into())).unwrap();
    record.at -= chrono::Duration::minutes(11);
    record.started -= Duration::from_secs(11 * 60);
    daemon.app.mux.get_mut(&name).unwrap().mark_exited(Some(0));
    let abandoned = daemon.dispatch_supervisor_command(Request::Status, "never-sent".into(), owner.clone()).await.unwrap();
    assert!(matches!(abandoned, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
    assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
    drop(daemon.app.mux.remove_pane(&name));
    daemon = restart(daemon);
    let abandoned = daemon.dispatch_supervisor_command(Request::Status, "never-sent".into(), owner).await.unwrap();
    assert!(matches!(abandoned, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Refused));
    // PTY teardown may write newline/EOT; neither is a command replay.
    let input = std::fs::read(root.path().join("input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&input).matches("/compact").count(), 1);
    assert!(!input.windows(b"/finish".len()).any(|bytes| bytes == b"/finish"));
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn reload_cassy_requires_a_replacement_live_registry_pid_and_version() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    use cas_store::HistoryStore;
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::reload_cassy_requires_a_replacement_live_registry_pid_and_version") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // cas-8c4f: proof is the installed build, so the fixture names one.
    *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
    // The fixture servers record this test binary's own build hash.
    *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
    let command: Command = serde_json::from_str("\"mcp\"").unwrap();
    let owner = MessageAttribution { device_id: Some("reload-owner".into()), operator_verified: true, ..Default::default() };
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok, cas_mux::SupervisorCli::OpenCode] {
        let (root, mut daemon) = fixture_for(cli).await;
        let name = daemon.app.supervisor_name().to_owned();
        // Each harness's own empty prompt: Codex draws `›`.
        let prompt = if cli == cas_mux::SupervisorCli::Codex { "\x1bc\x1b[20;1H›" } else { "\x1bc\x1b[20;1H❯" };
        daemon.app.mux.get_mut(&name).unwrap().feed(prompt.as_bytes()).unwrap();
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        let run = Request::Run { command, confirmed: false };
        if cli != cas_mux::SupervisorCli::Claude {
            // Codex, Grok and agy may restart their supervisor, so they are confirmed first; others are unsupported.
            let error = daemon.dispatch_supervisor_command(run, "reload".into(), owner.clone()).await.unwrap_err();
            assert!(daemon.supervisor_commands.records.is_empty(), "nothing is admitted: {error}");
            assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
            if cli == cas_mux::SupervisorCli::Codex {
                // Confirmed, it waits for the rollout's turn end, then restarts
                // the pane instead of typing anything into it.
                let old = process();
                record(&daemon, old.0.id(), Some("9.99.1"));
                let sid = "019f84af-3121-7950-ba14-b01db2dad6c8";
                let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
                let mut agent = store.get("single-sup").unwrap();
                agent.cc_session_id = Some(sid.into());
                agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
                store.update(&agent).unwrap();
                std::fs::create_dir_all(root.path().join("sessions")).unwrap();
                let rollout = root.path().join(format!("sessions/rollout-{sid}.jsonl"));
                let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
                let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}});
                std::fs::write(&rollout, format!("{meta}\n{}\n", turn("task_started"))).unwrap();
                let confirmed = Request::Run { command, confirmed: true };
                let receipt = daemon.dispatch_supervisor_command(confirmed, "reload-codex".into(), owner.clone()).await.unwrap();
                assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
                assert!(daemon.supervisor_commands.restart.is_none(), "an open Codex turn is never restarted");
                std::fs::write(&rollout, format!("{meta}\n{}\n{}\n", turn("task_started"), turn("task_complete"))).unwrap();
                let receipt = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload-codex".into(), owner.clone()).await.unwrap()
                            else { panic!("status returns a receipt") };
                        if receipt.phase != Phase::Queued { break receipt; }
                        tokio::task::yield_now().await;
                    }
                }).await.expect("the queued Codex reload acts at the turn end");
                assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "a Codex reload types nothing");
                match receipt.phase {
                    Phase::Submitted => assert!(daemon.supervisor_commands.restart.is_some(), "{}", receipt.detail),
                    Phase::Refused => assert!(daemon.supervisor_commands.restart.is_none() && !daemon.app.mux.supervisor().unwrap().has_exited(), "a refused restart keeps the pane: {}", receipt.detail),
                    phase => panic!("unexpected Codex reload phase {phase:?}: {}", receipt.detail),
                }
            }
            continue;
        }
        let old = process();
        record(&daemon, old.0.id(), Some("9.99.1"));
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("reload-version".into());
        store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let transcript = projects.join("reload-version.jsonl");
        for version in [None, Some("2.1.310")] {
            std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"user","sessionId":"reload-version","version":version}))).unwrap();
            let error = daemon.dispatch_supervisor_command(run.clone(), "reload-unverified".into(), owner.clone()).await.unwrap_err();

            assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        }
        for version in ["2.1.311", "2.1.316"] {
            std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"user","sessionId":"reload-version","version":version}))).unwrap();
            verify_claude_reload_version(daemon.app.cas_dir(), &daemon.session_name, &name)
                .unwrap_or_else(|error| panic!("live-proved Claude {version} must permit reload: {error}"));
        }
        // cas-4e11: /mcp sent while the native turn is open (a Stop hook
        // re-opened it) queues, then is typed once when that turn ends.
        let at = Utc::now();
        let row = |kind: &str, message: serde_json::Value, ms: i64| serde_json::json!({"type":kind,"sessionId":"reload-version","version":"2.1.316","timestamp":at + chrono::Duration::milliseconds(ms),"message":message});
        let open = row("user", serde_json::json!({"role":"user","content":"Stop hook feedback"}), 0);
        std::fs::write(&transcript, format!("{open}\n")).unwrap();
        let receipt = daemon.dispatch_supervisor_command(run.clone(), "reload".into(), owner.clone()).await.unwrap();
        assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        daemon.dispatch_supervisor_command(run, "reload".into(), owner.clone()).await.unwrap();
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "an open turn receives no command");
        std::fs::write(&transcript, format!("{open}\n{}\n", row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"}), 1))).unwrap();
        let key = ("reload-owner".to_owned(), "reload".to_owned());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") || daemon.supervisor_commands.records[&key].reload_sent().is_none() {
                daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
                tokio::task::yield_now().await;
            }
        }).await.expect("the queued /mcp is delivered at the turn boundary");
        let writes = std::fs::read(root.path().join("input")).unwrap();
        assert_eq!(String::from_utf8_lossy(&writes).matches("/mcp reconnect cas").count(), 1, "one native command, even on replay");
        daemon.app.mux.get_mut(&name).unwrap().feed("\x1bcSuccessfully reconnected to cas\r\n❯".as_bytes()).unwrap();
        // cas-7894: a brief holder of the shared connection, on a pass whose
        // budget is spent, must not turn this poll into a failure.
        let shared = cas_store::shared_db::shared_connection(&daemon.app.cas_dir().join("cas.db")).unwrap();
        let (held_tx, held) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = shared.lock().unwrap();
            held_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(40));
        });
        held.recv().unwrap();
        let echo = {
            let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
            daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
        };
        holder.join().unwrap();
        assert!(matches!(echo, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        // Same PID and then an unversioned replacement both fail to prove reload.
        let sent = daemon.supervisor_commands.records[&key].reload_sent();
        assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_none());
        let replacement = process();
        record(&daemon, replacement.0.id(), None);
        assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_none());
        // A replacement that is not the installed build fails, with a next step.
        let stale = process();
        record(&daemon, stale.0.id(), Some("9.99.0"));
        assert!(matches!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent), Some((Phase::Unconfirmed, _))));
        record(&daemon, replacement.0.id(), None);
        // GH #2183: the replacement records its startup epoch while
        // another factory process holds the write lock. Daemon startup
        // logs a failed epoch write and serves on (daemon.rs:1096), so
        // the outcome is judged by what status and Reload Cassy see.
        let db = daemon.app.cas_dir().join("cas.db");
        let (held, release) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let other = rusqlite::Connection::open(db).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            other.execute("INSERT INTO history_epochs (epoch_kind, started_at, pid, recorded_at)
                    VALUES ('daemon_start', '2026-11-19T20:47:00Z', 7, '2026-11-19T20:47:00Z')", []).unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        release.recv().unwrap();
        let mut epoch = crate::history::epochs::current_daemon_epoch(&Utc::now().to_rfc3339(), known_build_hash());
        epoch.pid = Some(replacement.0.id().into()); epoch.version = Some("9.99.2".into());
        let _ = cas_store::SqliteHistoryStore::open(daemon.app.cas_dir()).unwrap().record_epoch(&epoch);
        writer.join().unwrap();
        let status = crate::factory_binary_skew::snapshot_with_installed(daemon.app.cas_dir(), "9.99.2", Utc::now()).unwrap();
        let shown = status.servers.iter().filter(|server| server.name == name).map(|server| (server.pid, server.version.clone(), server.session.clone())).collect::<Vec<_>>();
        let reload = registered_cassy_server(daemon.app.cas_dir(), &daemon.session_name, &name).map(|server| (server.pid, server.version, server.session));
        assert_eq!(shown, [(replacement.0.id(), Some("9.99.2".to_owned()), Some(daemon.session_name.clone()))], "status names the replacement");
        assert_eq!(reload.as_ref(), shown.first(), "Reload Cassy selects the server status shows");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let response = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
                if let DaemonMessage::SupervisorCommandReceipt { receipt } = response {
                    if receipt.phase == Phase::Observed { break; }
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("registry replacement must complete the original receipt");
        let replay = Request::Run { command, confirmed: false };
        let timeout_owner = ("reload-owner".into(), "reload".into());
        // Exercise an expired submitted receipt without issuing a second
        // native command while the original paced input is still draining.
        let record = daemon.supervisor_commands.records.get_mut(&timeout_owner).unwrap();
        record.receipt.phase = Phase::Submitted;
        record.started -= Duration::from_secs(91);
        let run_timeout = daemon.dispatch_supervisor_command(replay, "reload".into(), owner.clone()).await.unwrap();
        let DaemonMessage::SupervisorCommandReceipt { receipt: run_timeout } = run_timeout else { panic!("owned reload receipt") };
        assert_eq!(run_timeout.phase, Phase::Unconfirmed);

        daemon.supervisor_commands.records.get_mut(&timeout_owner).unwrap().receipt.phase = Phase::Submitted;
        let status_timeout = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap();
        assert!(matches!(status_timeout, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed && receipt.detail == run_timeout.detail));
        // On the installed build already: the badge says so and nothing is typed.
        let typed = std::fs::read(root.path().join("input")).unwrap();
        let current = daemon.dispatch_supervisor_command(Request::Run { command, confirmed: false }, "reload-current".into(), owner.clone()).await.unwrap();
        assert!(matches!(current, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), typed);
        // The status bar keeps the loaded build until the next reload.
        daemon.refresh_supervisor_cassy_badge();
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.app.supervisor_cassy_badge.is_none() { tokio::task::yield_now().await; daemon.refresh_supervisor_cassy_badge(); }
        }).await.expect("status bar badge");
        assert!(daemon.app.supervisor_cassy_badge.as_deref().is_some_and(|badge| badge.contains("9.99.2")));
        // cas-724e: a rebuild installed at the same version is not current.
        *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = Some("another-build".into());
        let rebuilt = daemon.dispatch_supervisor_command(Request::Run { command, confirmed: false }, "reload-rebuild".into(), owner.clone()).await.unwrap();
        assert!(matches!(rebuilt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase != Phase::Observed));
        assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_some_and(|(phase, _)| phase == Phase::Unconfirmed),
            "the same-version replacement on the old build does not prove the reload");
    }
}
/// cas-b8ab: a supervisor whose Cassy MCP disconnected (no live row) or left a stale
/// duplicate (two live rows on the installed build) is reloaded, never refused or called
/// current, and only a Cassy born after the reload was sent (Claude: its Enter written) proves it.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // A Codex reload restarts the supervisor; a stand-in codex takes the relaunch.
    let bin = tempfile::tempdir().unwrap();
    for (tool, script) in [("codex", "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.0.0-test'; exit 0; fi\nif [ \"$1\" = login ]; then exit 0; fi\nexec /bin/sleep 300\n"),
        ("codex-code-mode-host", "#!/bin/sh\nexit 0\n")] {
        std::fs::write(bin.path().join(tool), script).unwrap();
        std::fs::set_permissions(bin.path().join(tool), <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755)).unwrap();
    }
    env.set("PATH", std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap());
    *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
    *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
    // The harness is the parent of every Cassy it starts, so each recorded child is live for it.
    fn adopt(daemon: &FactoryDaemon) {
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.pid = Some(std::process::id());
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, std::process::id());
        store.update(&agent).unwrap();
    }
    async fn observed(daemon: &mut FactoryDaemon, owner: &MessageAttribution) {
        let mut last = String::new();
        let done = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
                    else { panic!("status returns a receipt") };
                if receipt.phase == Phase::Observed { break; }
                last = format!("{:?}: {}", receipt.phase, receipt.detail);
                tokio::task::yield_now().await;
            }
        }).await;
        assert!(done.is_ok(), "the replacement completes the receipt; last {last}");
    }
    let owner = MessageAttribution { device_id: Some("reload-owner".into()), operator_verified: true, ..Default::default() };
    let key = ("reload-owner".to_owned(), "reload".to_owned());
    let run = Request::Run { command: Command::ReloadCassy, confirmed: true };
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        for duplicated in [false, true] {
            let (root, mut daemon) = fixture_for(cli).await;
            let (cas, session, name) = (daemon.app.cas_dir().to_path_buf(), daemon.session_name.clone(), daemon.app.supervisor_name().to_owned());
            let prompt = if cli == cas_mux::SupervisorCli::Codex { "\x1bc\x1b[20;1H›" } else { "\x1bc\x1b[20;1H❯" };
            daemon.app.mux.get_mut(&name).unwrap().feed(prompt.as_bytes()).unwrap();
            quiet_for(&mut daemon, &name, COMMAND_SETTLE);
            let first = daemon.app.mux.pane_process_group_id(&name);
            if cli == cas_mux::SupervisorCli::Codex {
                daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch { name: name.clone(), cwd: root.path().into(), cas_root: Some(cas.clone()),
                    cli, worker_cli: cli, model: None, effort: None, teams: None, gateway_routed: false });
            }
            let stale = process();
            // A later clock tick, so `current` is the newest by start time.
            std::thread::sleep(Duration::from_millis(20));
            let current = process();
            let dead = zombie();
            record(&daemon, dead.0.id(), Some("9.99.2"));
            adopt(&daemon);
            if duplicated {
                record(&daemon, stale.0.id(), Some("9.99.2"));
                record(&daemon, current.0.id(), Some("9.99.2"));
                adopt(&daemon);
            }
            assert_eq!(registered_cassy_servers(&cas, &session, &name).unwrap().iter().map(|server| server.pid).collect::<Vec<_>>(),
                if duplicated { vec![current.0.id(), stale.0.id()] } else { Vec::new() }, "only live rows, newest first");
            assert!(registered_cassy_server(&cas, &session, &name).is_none(), "the pre-fix admission found no single live Cassy");
            // Claude at an idle prompt reconnects at once, as in the incident. Otherwise the
            // reload waits for the open turn to end; Codex then restarts.
            let queued = cli == cas_mux::SupervisorCli::Codex || duplicated;
            let store = crate::store::open_agent_store(&cas).unwrap();
            let mut agent = store.get("single-sup").unwrap();
            let (transcript, open, ended) = if cli == cas_mux::SupervisorCli::Claude {
                agent.cc_session_id = Some("reload-recover".into());
                let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
                std::fs::create_dir_all(&projects).unwrap();
                let row = |kind: &str, message: serde_json::Value| serde_json::json!({"type":kind,"sessionId":"reload-recover","version":"2.1.316","timestamp":Utc::now(),"message":message}).to_string();
                (projects.join("reload-recover.jsonl"), row("user", serde_json::json!({"role":"user","content":"work"})),
                    row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"})))
            } else {
                let sid = "019f84af-3121-7950-ba14-b01db2dad6c8";
                agent.cc_session_id = Some(sid.into());
                agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
                std::fs::create_dir_all(root.path().join("sessions")).unwrap();
                let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
                let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}}).to_string();
                (root.path().join(format!("sessions/rollout-{sid}.jsonl")), format!("{meta}\n{}", turn("task_started")), turn("task_complete"))
            };
            store.update(&agent).unwrap();
            std::fs::write(&transcript, if queued { format!("{open}\n") } else { format!("{open}\n{ended}\n") }).unwrap();
            // A Cassy born before the reload is sent, which the admission never saw, is the racer.
            let mut racer = process();
            let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(run.clone(), "reload".into(), owner.clone()).await.unwrap()
                else { panic!("reload returns a receipt") };
            assert_eq!(receipt.phase, if queued { Phase::Queued } else { Phase::Submitted }, "{cli:?} duplicated={duplicated}: {}", receipt.detail);
            if queued {
                // The turn ends. The readiness read that lets the reload go completes, then the
                // racer is born, then the next pass consumes that read and sends the reload.
                std::fs::write(&transcript, format!("{open}\n{ended}\n")).unwrap();
                if let Some(job) = daemon.supervisor_commands.readiness.take() { job.abort(); }
                daemon.supervisor_commands.readiness_polled = None;
                daemon.advance_queued_command();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !daemon.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
                }).await.expect("the readiness read completes");
                racer = process();
                daemon.advance_queued_command();
                let receipt = &daemon.supervisor_commands.records[&key].receipt;
                assert_eq!(receipt.phase, Phase::Submitted, "the ended turn sends the reload: {}", receipt.detail);
            }
            record(&daemon, racer.0.id(), Some("9.99.2"));
            if duplicated { adopt(&daemon); }
            let before = if duplicated { vec![current.0.id(), stale.0.id()] } else { Vec::new() };
            assert_eq!(daemon.supervisor_commands.records[&key].reload_before, before);
            let _typed = if cli == cas_mux::SupervisorCli::Claude {
                // The reconnect is typed; its Enter waits out the pane's settle delay on this
                // thread's runtime. A Cassy born a clock tick later, before that Enter, is no replacement.
                std::thread::sleep(Duration::from_millis(20));
                let typed = process();
                record(&daemon, typed.0.id(), Some("9.99.2"));
                if duplicated { adopt(&daemon); }
                assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a pending Enter has sent nothing");
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") || daemon.supervisor_commands.records[&key].reload_sent().is_none() {
                        tokio::task::yield_now().await;
                    }
                }).await.expect("the reconnect is typed and submitted");
                assert_eq!(String::from_utf8(std::fs::read(root.path().join("input")).unwrap()).unwrap().matches("/mcp reconnect cas").count(), 1);
                Some(typed)
            } else {
                assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "a Codex reload types nothing");
                // The reload is a restart. A Cassy born before the old supervisor is torn down is no replacement.
                let torn = process();
                record(&daemon, torn.0.id(), Some("9.99.2"));
                if duplicated { adopt(&daemon); }
                assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a pending restart has sent nothing");
                tokio::time::timeout(Duration::from_secs(15), async {
                    while daemon.supervisor_commands.restart.is_some() {
                        let (_, events) = daemon.app.mux.poll_batch();
                        for event in events { daemon.handle_mux_event(event).await; }
                        daemon.advance_supervisor_restart().await;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }).await.expect("the supervisor restarts");
                assert!(daemon.app.mux.pane_process_group_id(&name).is_some_and(|pid| Some(pid) != first), "a new supervisor replaced the old one");
                Some(torn)
            };
            // Neither racer nor a pre-reload duplicate, on the installed build and live, is the replacement.
            let sent = daemon.supervisor_commands.records[&key].reload_sent();
            assert!(sent.is_some(), "the reload marks when it was sent");
            assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "a Cassy born before the reload was sent never proves it");
            let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "reload".into(), owner.clone()).await.unwrap()
                else { panic!("status returns a receipt") };
            assert_eq!(receipt.phase, Phase::Submitted, "no replacement yet: {}", receipt.detail);
            if duplicated {
                // The newest pre-reload Cassy exits: an older one is no replacement either.
                drop(current);
                assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "an older pre-reload duplicate never proves the reload");
            }
            // A later clock tick than the mark: the genuine replacement is born after the reload was sent.
            std::thread::sleep(Duration::from_millis(20));
            let exited = zombie();
            record(&daemon, exited.0.id(), Some("9.99.2"));
            adopt(&daemon);
            assert!(reload_observation(&cas, &session, &name, &before, sent).is_none(), "a Cassy that exited after the send never proves the reload");
            let replacement = process();
            record(&daemon, replacement.0.id(), Some("9.99.2"));
            if duplicated { adopt(&daemon); }
            let previous = before.first().map_or("no live Cassy before".to_owned(), |pid| format!("previous PID {pid}"));
            assert!(reload_observation(&cas, &session, &name, &before, sent)
                .is_some_and(|(phase, detail)| phase == Phase::Observed && detail.contains(&format!("PID {}, {previous}", replacement.0.id()))));
            // Negative control: sent after the replacement was born, it no longer proves the reload.
            assert!(reload_observation(&cas, &session, &name, &before, start_clock_at((Instant::now(), std::time::SystemTime::now()))).is_none());
            observed(&mut daemon, &owner).await;
            if cli == cas_mux::SupervisorCli::Claude && !duplicated {
                // Now the lone live Cassy runs the installed build, so a second reload sends nothing.
                let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(run.clone(), "reload-again".into(), owner.clone()).await.unwrap()
                    else { panic!("reload returns a receipt") };
                assert!(receipt.phase == Phase::Observed && receipt.detail.starts_with("Already current"), "{}", receipt.detail);
            }
        }
    }
    // Grok reloads from its MCP panel. Its reload key sends the reload once it reaches the pane, so
    // a Cassy born while that key waits behind a stalled pane is no replacement.
    let (_root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Grok).await;
    let (cas, session, name) = (daemon.app.cas_dir().to_path_buf(), daemon.session_name.clone(), daemon.app.supervisor_name().to_owned());
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[3;1H  MCP Servers\r\n\r\n  › cas [ready]\r\n  Tab tabs | r refresh | x remove\x1b[20;1H│ ❯ │".as_bytes()).unwrap();
    daemon.restore_supervisor_commands().unwrap();
    daemon.record_command(key.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
    let mut menu = Menu::new(daemon.app.mux.get(&name).unwrap());
    menu.acted -= reload_menu::KEY_PACE;
    daemon.supervisor_commands.records.get_mut(&key).unwrap().menu = Some(menu);
    let child = libc::pid_t::try_from(daemon.app.mux.pane_process_group_id(&name).unwrap()).unwrap();
    // SAFETY: stops this fixture's own pane process; it resumes below.
    assert_eq!(unsafe { libc::kill(child, libc::SIGSTOP) }, 0);
    daemon.app.mux.get(&name).unwrap().write(&vec![b' '; 192 * 1024]).await.unwrap();
    daemon.advance_reload_menu().await;
    assert_eq!(daemon.supervisor_commands.records[&key].menu.as_ref().map(|menu| menu.stage), Some(Stage::Working), "the reload key is sent");
    let pressed = process();
    record(&daemon, pressed.0.id(), Some("9.99.2"));
    assert_eq!(daemon.supervisor_commands.records[&key].reload_sent(), None, "a queued key has sent nothing");
    // SAFETY: resumes the process stopped above.
    assert_eq!(unsafe { libc::kill(child, libc::SIGCONT) }, 0);
    tokio::time::timeout(Duration::from_secs(10), async {
        while daemon.supervisor_commands.records[&key].reload_sent().is_none() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.expect("the reload key reaches the pane");
    let sent = daemon.supervisor_commands.records[&key].reload_sent();
    assert!(reload_observation(&cas, &session, &name, &[], sent).is_none(), "a Cassy born before the key landed never proves it");
    std::thread::sleep(Duration::from_millis(20));
    let replacement = process();
    record(&daemon, replacement.0.id(), Some("9.99.2"));
    let menu = daemon.supervisor_commands.records.get_mut(&key).unwrap().menu.as_mut().unwrap();
    menu.stage = Stage::Verifying;
    menu.acted -= reload_menu::VERIFY_POLL;
    tokio::time::timeout(Duration::from_secs(10), async {
        while daemon.supervisor_commands.records[&key].menu.is_some() {
            daemon.advance_reload_menu().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the walk sees the replacement");
    observed(&mut daemon, &owner).await;
}
/// Grok prints plan usage only in its `/usage` panel: Commander types it, reads the panel,
/// records the snapshot, and closes the panel itself.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Grok).await;
    let name = daemon.app.supervisor_name().to_owned();
    let idle = "\x1bc\x1b[20;1H│ ❯ │";
    daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    let sent = daemon.dispatch_supervisor_command(Request::Run { command: Command::Usage, confirmed: false }, "grok-usage".into(), owner.clone()).await.unwrap();
    assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.mux.pane_inject_busy(&name) || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/usage").count(), 1);
    let panel = "\x1bc\x1b[3;1H  Weekly limit (X Premium+)\r\n\r\n  ░░░░░░░░  12%\r\n  Resets: December 17, 08:25\r\n\r\n  Credits: $100.00\x1b[20;1H│ ❯ │";
    daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
    let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "grok-usage".into(), owner.clone()).await.unwrap()
        else { panic!("status returns a receipt") };
    assert!(receipt.phase == Phase::Submitted && receipt.output.contains("12% used"), "{receipt:?}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\x1b") { tokio::task::yield_now().await; }
    }).await.expect("the panel is closed with Escape");
    let home = dirs::home_dir().unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(home.join(".grok/.cas-grok-usage.json")).unwrap()).unwrap();
    assert_eq!(stored["windows"][0]["used_percent"].as_f64(), Some(12.0));
    assert!(lifecycle_test_hooks().grok_usage(&home).observed_at.is_some(), "the reader finds what the daemon wrote");
    daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
    let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "grok-usage".into(), owner).await.unwrap()
        else { panic!("status returns a receipt") };
    assert!(receipt.phase == Phase::Observed && !receipt.interactive, "{receipt:?}");
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Agy).await;
    let name = daemon.app.supervisor_name().to_owned();
    let owner: Owner = ("device-a".into(), "reload".into());
    let panel = "\x1bc\x1b[3;1HMCP Servers\r\n\r\n>  ✓ cas\r\n\r\nKeyboard: ↑/↓ Navigate  enter Actions  esc Exit\x1b[20;1H│ ❯ │";
    let idle = "\x1bc\x1b[20;1H│ ❯ │";
    let held = |daemon: &FactoryDaemon| daemon.app.mux.get(&name).unwrap().is_composer_dirty();
    for transcript in [
        "● The agy panel lists:\r\nMCP Servers\r\n  cas, violet",
        "MCP Servers\r\n  cas\r\nKeyboard: x\r\nDescription: y",
        "MCP Servers\r\n>  ✓ cas\r\n\r\nKeyboard: ↑/↓ Navigate  enter Actions  esc Exit\r\n\r\n──\r\n>\r\n──",
    ] {
        daemon.app.mux.get_mut(&name).unwrap().feed(format!("\x1bc\x1b[3;1H{transcript}\x1b[20;1H│ ❯ │").as_bytes()).unwrap();
        daemon.advance_reload_menu().await;
        assert!(!held(&daemon), "transcript text is not a panel (cas-1837): {transcript:?}");
    }
    daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
    daemon.advance_reload_menu().await;
    assert!(held(&daemon), "a panel no record knows of, as after a daemon reexec");
    daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
    daemon.advance_reload_menu().await;
    assert!(!held(&daemon), "the panel is gone");
    daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
    daemon.record_command(owner.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
    let menu = Menu::new(daemon.app.mux.get(&name).unwrap());
    daemon.supervisor_commands.records.get_mut(&owner).unwrap().menu = Some(menu);
    daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x1b[B", cas_mux::UserInputKind::KeyStream).await.unwrap();
    for _ in 0..2 {
        daemon.advance_reload_menu().await;
        let record = &daemon.supervisor_commands.records[&owner];
        assert!(record.receipt.phase == Phase::Cancelled && record.menu.is_none(), "{:?}", record.receipt);
        assert!(held(&daemon), "the walk lost the pane and its panel is still up");
    }
    daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
    daemon.advance_reload_menu().await;
    assert!(!held(&daemon), "the panel is gone");

    // cas-1837, as on prowl: the panel redraws away mid-restart, the walk is cancelled, and the
    // panel is back with nobody walking it. Nothing closed it, so it held every message for 53 minutes.
    let incident: Owner = ("device-a".into(), "reload-2".into());
    daemon.record_command(incident.clone(), Command::ReloadCassy, Vec::new(), Phase::Submitted, "submitted".into(), None).unwrap();
    let mut menu = Menu::new(daemon.app.mux.get(&name).unwrap());
    (menu.stage, menu.opened) = (Stage::Working, true);
    daemon.supervisor_commands.records.get_mut(&incident).unwrap().menu = Some(menu);
    daemon.advance_reload_menu().await;
    assert!(daemon.supervisor_commands.records[&incident].receipt.detail.contains("MCP panel was closed"), "{:?}", daemon.supervisor_commands.records[&incident].receipt);
    daemon.app.mux.get_mut(&name).unwrap().feed(panel.as_bytes()).unwrap();
    let input = || std::fs::read(root.path().join("input")).unwrap();
    let backdate = |daemon: &mut FactoryDaemon| daemon.supervisor_commands.stray_panel.as_mut().unwrap().1 = Instant::now().checked_sub(reload_menu::STRAY_GRACE).unwrap();
    daemon.advance_reload_menu().await;
    assert!(held(&daemon), "a stray panel still holds the pane through its grace");
    backdate(&mut daemon);
    daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x1b[B", cas_mux::UserInputKind::KeyStream).await.unwrap();
    daemon.advance_reload_menu().await;
    assert!(held(&daemon) && !input().ends_with(b"\x1b"), "an operator who just typed in the panel keeps it");
    backdate(&mut daemon);
    daemon.advance_reload_menu().await;
    tokio::time::timeout(Duration::from_secs(5), async { while !input().ends_with(b"\x1b") { tokio::task::yield_now().await; } }).await
        .expect("a panel nobody touched for the grace is closed with Escape");
    assert!(input().ends_with(b"\x1b[B\x1b"), "one Escape, and none while the operator was in the panel");
    daemon.app.mux.get_mut(&name).unwrap().feed(idle.as_bytes()).unwrap();
    daemon.advance_reload_menu().await;
    assert!(!held(&daemon), "the closed panel releases the pane");

    // cas-1837: at 46 columns the recorded actions panel's key footer wraps before `esc Cancel`;
    // it is still the live panel.
    let actions = include_str!("../fixtures/native-models/agy-085218-mcp-actions2.txt");
    let rows = &actions[actions.find("MCP Servers").unwrap()..actions.find("esc Cancel").unwrap() + "esc Cancel".len()];
    let pane = daemon.app.mux.get_mut(&name).unwrap();
    pane.resize(24, 46).unwrap();
    pane.feed(format!("\x1bc{}", rows.replace('\n', "\r\n")).as_bytes()).unwrap();
    daemon.advance_reload_menu().await;
    assert!(held(&daemon), "a wrapped key footer is still the panel's");
}
/// cas-cc14: an install leaves a supervisor that is always mid-turn on its old Cassy MCP, and
/// the front cannot swap it (the tool schemas changed). The daemon reconnects it once per
/// installed build, at the turn boundary and never into an open turn.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    *crate::factory_binary_skew::INSTALLED_VERSION_FOR_TEST.lock().unwrap() = Some("9.99.2".into());
    *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = known_build_hash().map(str::to_owned);
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Claude).await;
    let name = daemon.app.supervisor_name().to_owned();
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let old = process();
    record(&daemon, old.0.id(), Some("9.99.1"));
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.cc_session_id = Some("auto-reload".into());
    store.update(&agent).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let transcript = projects.join("auto-reload.jsonl");
    let at = Utc::now();
    let row = |kind: &str, message: serde_json::Value, ms: i64| serde_json::json!({"type":kind,"sessionId":"auto-reload","version":"2.1.316","timestamp":at + chrono::Duration::milliseconds(ms),"message":message});
    let open = row("user", serde_json::json!({"role":"user","content":"keep working"}), 0);
    std::fs::write(&transcript, format!("{open}\n")).unwrap();
    let typed = || std::fs::read(root.path().join("input")).unwrap();
    // The daemon loop's order: restore receipts, then look at the build.
    async fn pass(daemon: &mut FactoryDaemon) {
        daemon.advance_queued_command();
        daemon.advance_auto_reload();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.supervisor_commands.auto_reload.lagging.is_none() { pass(&mut daemon).await; }
    }).await.expect("the lagging build is found while the turn is open");
    for _ in 0..60 { pass(&mut daemon).await; }
    assert!(typed().is_empty(), "an open turn receives no reconnect");
    // An idle sample finished before an operator command (here a restart) took the prompt is dropped
    // with the block: the turn is open again when the block lifts, and the old verdict must not type into it.
    daemon.supervisor_commands.auto_reload.idle = Some(tokio::task::spawn_blocking(|| Some(true)));
    while !daemon.supervisor_commands.auto_reload.idle.as_ref().is_some_and(|job| job.is_finished()) { tokio::time::sleep(Duration::from_millis(5)).await; }
    daemon.supervisor_commands.restart = Some(PendingRestart { killed_at: Instant::now(), exited: false });
    daemon.advance_auto_reload();
    daemon.supervisor_commands.restart = None;
    for _ in 0..60 { pass(&mut daemon).await; }
    assert!(typed().is_empty(), "an idle sample from before the operator command never reconnects the reopened turn");
    // A busy marker on the screen vetoes the reconnect even when the transcript says the turn ended.
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1b[19;1H✻ Cogitating… (3s · esc to interrupt)".as_bytes()).unwrap();
    std::fs::write(&transcript, format!("{open}\n{}\n", row("assistant", serde_json::json!({"role":"assistant","stop_reason":"end_turn"}), 1))).unwrap();
    for _ in 0..60 { pass(&mut daemon).await; }
    assert!(typed().is_empty(), "a busy screen refuses the reconnect");
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !typed().ends_with(b"\r") { pass(&mut daemon).await; }
    }).await.expect("the reconnect is typed at the turn boundary");
    // The old server is still registered: a later scan finds it behind and types nothing more.
    daemon.supervisor_commands.auto_reload.scanned = None;
    for _ in 0..60 { pass(&mut daemon).await; }
    assert_eq!(String::from_utf8_lossy(&typed()).matches("/mcp reconnect cas").count(), 1, "one reconnect per installed build");
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for mode in ["idle", "busy", "unknown"] {
        let mid_turn = mode == "busy";
        let (root, mut daemon) = fixture().await;
        let name = daemon.app.supervisor_name().to_owned();
        let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.cc_session_id = Some("finish-background".into());
        store.update(&agent).unwrap();
        let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
        std::fs::create_dir_all(&projects).unwrap();
        let at = Utc::now() - chrono::Duration::seconds(2);
        let start = serde_json::json!({"type":"user","timestamp":at,"message":{"role":"user","content":"Prior work"}});
        let end = serde_json::json!({"type":"assistant","timestamp":at + chrono::Duration::seconds(1),"message":{"role":"assistant","stop_reason":"end_turn"}});
        let transcript = projects.join("finish-background.jsonl");
        std::fs::write(&transcript, if mid_turn { format!("{start}\n") } else { format!("{start}\n{end}\n") }).unwrap();
        if mode == "unknown" { std::fs::remove_file(&transcript).unwrap(); }
        let pty = cas_mux::Pty::spawn(&name, cas_mux::PtyConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "stty raw -echo; printf '\\033cPrevious turn: ✢ Working… esc to interrupt\\033[20;1H❯'; (while :; do printf '\\0337\\033[24;1H1 running background task\\0338'; sleep 0.05; done) & repaint=$!; trap 'kill \"$repaint\"' EXIT; cat > \"$1\"".into(),
                "fixture".into(), root.path().join("finish-input").to_str().unwrap().into()],
            cwd: Some(root.path().into()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        let mut pane = cas_mux::Pane::with_pty(&name, cas_mux::PaneKind::Supervisor, pty, 24, 80, cas_mux::SupervisorCli::Claude).unwrap();
        pane.backdate_spawn_for_test(Duration::from_secs(6));
        daemon.app.mux.add_pane(pane);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pane = daemon.app.mux.get_mut(&name).unwrap();
                pane.drain_output();
                if pane.dump_row(19).unwrap().trim() == "❯" && screen(pane).contains("running background task") && root.path().join("finish-input").exists() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        if mode == "unknown" { quiet_for(&mut daemon, &name, COMMAND_SETTLE); }
        if mode == "idle" {
            // cas-99e7: /exit and /mcp share this admission path. Old
            // spinner text and shell repaint cannot contradict native end.
            tokio::time::timeout(COMMAND_SETTLE_WAIT, daemon.wait_for_command_prompt())
                .await.expect("native idle admits the first request")
                .expect("completed Claude turn must admit commands despite old busy text");
        } else {
            assert!(daemon.wait_for_command_prompt().await.is_err(), "busy or unknown native state cannot override the busy screen");
        }
        let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
        let receipt = daemon.dispatch_supervisor_command(
            Request::Run { command: Command::Finish, confirmed: true }, "finish-background".into(),
            owner.clone(),
        ).await.expect("native turn ended and the prompt is empty: background repaint must not refuse Finish");
        assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
        if mid_turn || mode == "unknown" {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !daemon.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
            }).await.unwrap();
            let pending = daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), owner.clone()).await.unwrap();
            assert!(matches!(pending, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
            assert!(std::fs::read(root.path().join("finish-input")).unwrap().is_empty(), "a truly active turn receives no command");
            if mode == "unknown" { continue; }
            let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
            assert!(daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), foreign).await.is_err());
            // Waiting on a long turn cannot expire the not-yet-submitted command.
            daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-background".into())).unwrap().started = Instant::now() - REPLAY_WINDOW - Duration::from_secs(1);
            assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "another-command".into(), owner.clone()).await.is_err());
            // Replay is caller-owned and cannot create another queued mutation.
            daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "finish-background".into(), owner.clone()).await.unwrap();
            std::fs::write(&transcript, format!("{start}\n{end}\n")).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read(root.path().join("finish-input")).unwrap().ends_with(b"\r") {
                daemon.dispatch_supervisor_command(Request::Status, "finish-background".into(), owner.clone()).await.unwrap();
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("finish-input")).unwrap()).matches("/finish").count(), 1);
    }
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn command_immediately_after_real_reply_waits_for_silence_then_sends() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::command_immediately_after_real_reply_waits_for_silence_then_sends") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    // A real PTY reply, not feed() or a backdated silence sample. The
    // command arrives as soon as the reply's empty prompt is visible.
    let pty = cas_mux::Pty::spawn(&name, cas_mux::PtyConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "stty raw -echo; printf '\\033c\\033[20;1HReply complete\\r\\n❯'; exec cat > \"$1\"".into(),
            "fixture".into(), root.path().join("command-input").to_str().unwrap().into()],
        cwd: Some(root.path().into()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    let mut pane = cas_mux::Pane::with_pty(&name, cas_mux::PaneKind::Supervisor, pty, 24, 80, cas_mux::SupervisorCli::Claude).unwrap();
    // Only skip harness startup grace; command silence still uses real time.
    pane.backdate_spawn_for_test(Duration::from_secs(6));
    daemon.app.mux.add_pane(pane);
    daemon.last_pane_output_bytes.remove(&name);
    daemon.pane_silent_since.remove(&name);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let pane = daemon.app.mux.get_mut(&name).unwrap();
            pane.drain_output();
            if idle_prompt(&screen(pane)) && root.path().join("command-input").exists() { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let replied = Instant::now();
    let receipt = tokio::time::timeout(Duration::from_secs(4), daemon.dispatch_supervisor_command(
        Request::Run { command: Command::Exit, confirmed: true }, "cmd-after-reply".into(),
        MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() },
    )).await.expect("idle command must settle within a short bound").expect("a fresh idle reply must not cause a final busy refusal");
    assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    assert!(replied.elapsed() >= COMMAND_SETTLE, "do not type before real silence is observed");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("command-input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    let input = std::fs::read(root.path().join("command-input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&input).matches("/exit").count(), 1);
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let finish = Request::Run { command: Command::Finish, confirmed: true };
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯ draft".as_bytes()).unwrap();
    let queued = daemon.dispatch_supervisor_command(finish.clone(), "stuck-finish".into(), owner.clone()).await.unwrap();
    assert!(matches!(queued, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    daemon.supervisor_commands.records.get_mut(&("device-a".into(), "stuck-finish".into())).unwrap().started -= REPLAY_WINDOW;
    let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
    assert!(daemon.dispatch_supervisor_command(Request::Cancel, "stuck-finish".into(), foreign).await.is_err());
    let cancelled = daemon.dispatch_supervisor_command(Request::Cancel, "stuck-finish".into(), owner.clone()).await.unwrap();
    assert!(matches!(cancelled, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled && !receipt.interactive));
    // Cancellation and a replay must never type the queued Finish.
    let replay = daemon.dispatch_supervisor_command(finish, "stuck-finish".into(), owner.clone()).await.unwrap();
    assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled));
    daemon.advance_queued_command();
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "dismiss-chooser".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.mux.pane_inject_busy(&name) || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    let input = std::fs::read(root.path().join("input")).unwrap();
    daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
    let chooser = daemon.dispatch_supervisor_command(Request::Status, "dismiss-chooser".into(), owner.clone()).await.unwrap();
    assert!(matches!(chooser, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && receipt.interactive));
    let cancelled = daemon.dispatch_supervisor_command(Request::Cancel, "dismiss-chooser".into(), owner.clone()).await.unwrap();
    assert!(matches!(cancelled, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Cancelled && !receipt.interactive));
    assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input);
    // Dismiss does not type Escape or bypass a real native modal.
    assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "modal-exit".into(), owner.clone()).await.is_err());
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let exit = daemon.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "exit-after-cancel".into(), owner.clone()).await.unwrap();
    assert!(matches!(exit, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    // Dismiss cannot release a genuinely submitted command for another mutation.
    assert!(daemon.dispatch_supervisor_command(Request::Cancel, "exit-after-cancel".into(), owner.clone()).await.is_err());
    assert!(daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "blocked-finish".into(), owner).await.is_err());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("input")).unwrap()[input.len()..].ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    let exit_input = std::fs::read(root.path().join("input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&exit_input[input.len()..]).matches("/exit").count(), 1);
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let request = Request::Run { command: Command::Rewind, confirmed: true };
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H✢ Flambéing… (7s · ↓ 633 tokens)\r\n❯".as_bytes()).unwrap();
    assert!(daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), owner.clone()).await.is_err());
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let mut untrusted = owner.clone(); untrusted.operator_verified = false;
    assert!(daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), untrusted).await.is_err());
    let first = daemon.dispatch_supervisor_command(request.clone(), "cmd-panel".into(), owner.clone()).await.unwrap();
    assert!(matches!(first, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    daemon.dispatch_supervisor_command(request, "cmd-panel".into(), owner.clone()).await.unwrap();
    wait_for_fixture_submit(&daemon, root.path(), 0).await;
    let writes = std::fs::read(root.path().join("input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&writes).matches("/rewind").count(), 1);
    let mut foreign = owner.clone(); foreign.device_id = Some("device-b".into());
    assert!(daemon.dispatch_supervisor_command(Request::Status, "cmd-panel".into(), foreign).await.is_err());
    daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
    let opened = daemon.dispatch_supervisor_command(Request::Status, "cmd-panel".into(), owner.clone()).await.unwrap();
    assert!(matches!(opened, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && receipt.interactive));
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    // cas-f1a2: Commander stops polling observed choosers. A new Run must
    // discover that the native pane closed it without a Step or Status.
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "cmd-rewind".into(), owner).await.unwrap();
    let closed = &daemon.supervisor_commands.records[&("device-a".into(), "cmd-panel".into())].receipt;
    assert_eq!(closed.phase, Phase::Observed);
    assert!(!closed.interactive);
    // Pane names are human names; the registry's primary key is a different ID.
    let cas_dir = daemon.app.cas_dir();
    let store = crate::store::open_agent_store(cas_dir).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.cc_session_id = Some("finish-fixture".into()); store.update(&agent).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let at = Utc::now();
    std::fs::write(projects.join("finish-fixture.jsonl"), format!("{}\n{}\n",
        serde_json::json!({"type":"user","timestamp":at,"message":{"content":"<command-name>/finish</command-name>"}}),
        serde_json::json!({"type":"assistant","timestamp":at,"message":{"stop_reason":"end_turn"}}))).unwrap();
    assert!(finish_observation(cas_dir, &daemon.session_name, &name, cas_mux::SupervisorCli::Claude, at, "finish").is_some());
    assert!(finish_observation(cas_dir, "another-session", &name, cas_mux::SupervisorCli::Claude, at, "finish").is_none());
    let (root, mut codex) = super::super::supervisor_single_turn_tests::fixture_for(cas_mux::SupervisorCli::Codex).await;
    let name = codex.app.supervisor_name().to_owned();
    codex.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[19;1H• Model changed to old-model high for this conversation\r\n›".as_bytes()).unwrap();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    // Codex can pause past the silence window under an idle-looking
    // prompt. Its real rollout must still refuse a command (cas-3980).
    let store = crate::store::open_agent_store(codex.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    let sid = "019f84af-3121-7950-ba14-b01db2dad6c7";
    agent.cc_session_id = Some(sid.into());
    agent.metadata.insert("supervisor_account_dir".into(), root.path().to_str().unwrap().into());
    store.update(&agent).unwrap();
    let sessions = root.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join(format!("rollout-{sid}.jsonl"));
    let meta = serde_json::json!({"type":"session_meta","payload":{"id":sid,"cwd":root.path(),"originator":"codex-tui","source":"cli"}});
    let turn = |kind: &str| serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":"t1"}});
    std::fs::write(&rollout, format!("{meta}\n{}\n", turn("task_started"))).unwrap();
    assert!(supervisor_transcript(codex.app.cas_dir(), &codex.session_name, &name, cas_mux::SupervisorCli::Codex).is_some());
    quiet_for(&mut codex, &name, COMMAND_SETTLE);
    let input = std::fs::read(root.path().join("input")).unwrap();
    let streaming = codex.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "cmd-streaming".into(), owner.clone()).await.unwrap();
    assert!(matches!(streaming, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "a streaming turn must receive no command");
    codex.dispatch_supervisor_command(Request::Cancel, "cmd-streaming".into(), owner.clone()).await.unwrap();
    std::fs::write(&rollout, format!("{meta}\n{}\n{}\n", turn("task_started"), turn("task_complete"))).unwrap();
    quiet_for(&mut codex, &name, COMMAND_SETTLE);
    agent.metadata.insert("supervisor_model".into(), "old-model".into());
    store.update(&agent).unwrap();
    codex.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
        name: name.clone(),
        cwd: root.path().to_path_buf(),
        cas_root: Some(codex.app.cas_dir().to_path_buf()),
        cli: cas_mux::SupervisorCli::Codex,
        worker_cli: cas_mux::SupervisorCli::Codex,
        model: Some("old-model".into()),
        effort: Some("high".into()),
        teams: None,
        gateway_routed: false,
    });
    // Only a model and effort the account's list holds reach the pane (cas-b8cf).
    std::fs::write(root.path().join("models_cache.json"), serde_json::json!({"models":[
        {"slug":"gpt-6.1-sol","display_name":"GPT-6.1-Sol","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"xhigh"}]},
    ]}).to_string()).unwrap();
    let pick = |id: &str, effort| Request::Model { pick: ModelPick { id: Some(id.into()), effort, speed: None } };
    for unlisted in [pick("not-a-model", None), pick("gpt-6.1-sol", Some(ModelEffort::Low))] {
        assert!(codex.dispatch_supervisor_command(unlisted, "cmd-unlisted".into(), owner.clone()).await.is_err());
    }
    assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "an unlisted pick types nothing");
    codex.dispatch_supervisor_command(pick("gpt-6.1-sol", Some(ModelEffort::Xhigh)), "cmd-select".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/model gpt-6.1-sol --reasoning=xhigh").count(), 1);
    // The old history line already on screen is not this pick's answer.
    let waiting = codex.dispatch_supervisor_command(Request::Status, "cmd-select".into(), owner.clone()).await.unwrap();
    assert!(matches!(waiting, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    assert_eq!(store.get("single-sup").unwrap().metadata.get("supervisor_model").map(String::as_str), Some("old-model"));
    assert_eq!(codex.app.mux.supervisor_launch().and_then(|l| l.model.as_deref()), Some("old-model"));
    let changed = "\x1bc\x1b[19;1H• Model changed to gpt-6.1-sol xhigh for this session only\r\n›";
    codex.app.mux.get_mut(&name).unwrap().feed(changed.as_bytes()).unwrap();
    codex.buffer_pane_output(&name, changed.as_bytes());
    let settled = codex.dispatch_supervisor_command(Request::Status, "cmd-select".into(), owner.clone()).await.unwrap();
    assert!(matches!(settled, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Observed), "{settled:?}");
    let observed = store.get("single-sup").unwrap();
    assert_eq!(observed.metadata.get("supervisor_model").map(String::as_str), Some("gpt-6.1-sol"));
    assert_eq!(observed.metadata.get("supervisor_effort").map(String::as_str), Some("xhigh"));
    let launch = codex.app.mux.supervisor_launch().expect("supervisor launch updated");
    assert_eq!(launch.model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(launch.effort.as_deref(), Some("xhigh"));
    // cas-47995: a headless 80x24 daemon left this pane 22 columns beside one worker, where
    // codex-cli 0.177.3 cuts its faint placeholder one column short of the edge. Finish is
    // still typed there.
    fn shows_prompt(codex: &mut FactoryDaemon, name: &str, screen: &str) -> bool {
        codex.app.mux.get_mut(name).unwrap().feed(screen.as_bytes()).unwrap();
        pane_prompt(codex.app.mux.get(name).unwrap(), true)
    }
    let rule = "─".repeat(22);
    let composer = |lines: &str| format!("\x1bc\x1b[19;1H{rule}\r\n{lines}\r\n{rule}\r\n  gpt-6.1-sol xhigh");
    let faint = |text: &str| format!("\x1b[2m{text}\x1b[0m");
    let placeholder = |shown: &str| composer(format!("› {}", faint(shown)).as_str());
    // Typed or recalled text is not faint: the review's recalled `› Ask Codex` and a typed
    // copy of the whole placeholder on a wide pane are drafts.
    codex.app.mux.get_mut(&name).unwrap().resize(24, 80).unwrap();
    assert!(shows_prompt(&mut codex, &name, &placeholder("Ask Codex to do anything")));
    assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do anything")), "a typed copy of the placeholder");
    assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex")), "a recalled prefix");
    assert!(!shows_prompt(&mut codex, &name, &placeholder("Ask Codex")), "a faint prefix short of the edge is not cut");
    codex.app.mux.get_mut(&name).unwrap().resize(24, 22).unwrap();
    assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do any")), "a typed lookalike exactly the cut width");
    assert!(!shows_prompt(&mut codex, &name, &composer("› Ask Codex to do\r\n  anything")), "codex-cli 0.177.3 draws a typed draft of the placeholder's words so");
    assert!(shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do anyt"), faint("hing")).as_str())), "split mid-word");
    assert!(shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do"), faint("anything")).as_str())), "split at a word");
    assert!(!shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  hing", faint("Ask Codex to do anyt")).as_str())), "typed text under a faint row");
    assert!(!shows_prompt(&mut codex, &name, &composer(format!("› {}\r\n  {}", faint("Ask Codex to do"), faint("anything more")).as_str())), "a split that runs past the placeholder");
    // Only the composer, the last prompt line, is judged: one above it is history.
    let recalled = |history: &str| format!("\x1bc\x1b[17;1H{history}\r\n{rule}\r\n› fix it\r\n{rule}\r\n  gpt-6.1-sol xhigh");
    for history in [format!("› {}", faint("Ask Codex to do any")), "›".into(), ">".into(), "❯".into(), "❯ Try \"fix lint errors\"".into()] {
        assert!(!shows_prompt(&mut codex, &name, &recalled(&history)), "{history:?} above a recalled draft");
    }
    codex.app.mux.get_mut(&name).unwrap().resize(24, 13).unwrap();
    assert!(shows_prompt(&mut codex, &name, &placeholder("Ask Codex ")), "a cut that ends on a space");
    codex.app.mux.get_mut(&name).unwrap().resize(24, 22).unwrap();
    let cut = placeholder("Ask Codex to do any");
    let typed = |from: usize| String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()[from..]).into_owned();
    let from = std::fs::read(root.path().join("input")).unwrap().len();
    codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
    codex.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "cmd-finish".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while codex.app.mux.pane_inject_busy(&name) || !typed(from).ends_with('\r') {
            codex.advance_queued_command();
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(typed(from).contains("finish") && !typed(from).contains("$finish"), "Codex's skill picker must not consume the command submit");
    codex.supervisor_commands.records.get_mut(&("device-a".into(), "cmd-finish".into())).unwrap().receipt.phase = Phase::Observed;
    // A wrapped draft holds the next Finish, and its receipt says why.
    let from = std::fs::read(root.path().join("input")).unwrap().len();
    codex.app.mux.get_mut(&name).unwrap().feed(composer("› Ask Codex to do\r\n  anything else").as_bytes()).unwrap();
    codex.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "cmd-held".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !codex.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
    }).await.unwrap();
    let held = codex.dispatch_supervisor_command(Request::Status, "cmd-held".into(), owner.clone()).await.unwrap();
    let hold = "/finish is queued: the supervisor's empty prompt is not on screen. Nothing has been typed yet.";
    assert!(matches!(held, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued && receipt.detail == hold), "{held:?}");
    // A recalled `› │` is a draft, not Grok's boxed prompt: no keystroke marked the composer
    // dirty, and still nothing is typed.
    codex.app.mux.get_mut(&name).unwrap().feed(composer("› │").as_bytes()).unwrap();
    assert!(!codex.app.mux.get(&name).unwrap().is_composer_dirty());
    codex.supervisor_commands.readiness_polled = None;
    codex.advance_queued_command();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !codex.supervisor_commands.readiness.as_ref().is_some_and(|job| job.is_finished()) { tokio::task::yield_now().await; }
    }).await.unwrap();
    let held = codex.dispatch_supervisor_command(Request::Status, "cmd-held".into(), owner.clone()).await.unwrap();
    assert!(matches!(held, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued && receipt.detail == hold), "{held:?}");
    assert!(typed(from).is_empty() && !codex.app.mux.pane_inject_busy(&name), "nothing is sent behind a recalled `› │`");
    // An Exit whose own receipt cannot be reserved leaves the held Finish queued, whether it
    // would be typed now or queued behind a turn.
    let taken = serde_json::json!({"receipt": {"device_id": "device-a", "client_ref": "cmd-exit-taken"}});
    assert!(durable::write(codex.app.cas_dir(), &codex.session_name, &name, &taken, durable::Write::Reserve).unwrap());
    let exit_taken = || Request::Run { command: Command::Exit, confirmed: true };
    codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
    assert!(codex.dispatch_supervisor_command(exit_taken(), "cmd-exit-taken".into(), owner.clone()).await.is_err(), "typed now");
    std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"))).unwrap();
    assert!(codex.dispatch_supervisor_command(exit_taken(), "cmd-exit-taken".into(), owner.clone()).await.is_err(), "queued");
    let held = &codex.supervisor_commands.records[&("device-a".into(), "cmd-held".into())].receipt;
    assert_eq!((held.phase.clone(), held.detail.as_str(), typed(from)), (Phase::Queued, hold, String::new()));
    // Exit takes the held command's place while a turn runs, and is typed once it ends.
    std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"))).unwrap();
    let exit = codex.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "cmd-exit".into(), owner).await.unwrap();
    assert!(matches!(exit, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Queued), "{exit:?}");
    let held = &codex.supervisor_commands.records[&("device-a".into(), "cmd-held".into())].receipt;
    assert_eq!(held.phase, Phase::Cancelled);
    assert_eq!(held.detail, "Queued command cancelled by /exit. Nothing was typed.");
    codex.app.mux.get_mut(&name).unwrap().feed(cut.as_bytes()).unwrap();
    std::fs::write(&rollout, format!("{meta}\n{}\n{}\n{}\n{}\n", turn("task_started"), turn("task_complete"), turn("task_started"), turn("task_complete"))).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !typed(from).ends_with('\r') {
            codex.advance_queued_command();
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert_eq!((typed(from).matches("/exit").count(), typed(from).matches("finish").count()), (1, 0));
}
/// cas-7629: receipts past the replay window are evicted, so command 257
/// still runs, while a replay inside the window returns its stored receipt.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let compact = Request::Run { command: Command::Compact, confirmed: false };
    let aged = Instant::now().checked_sub(REPLAY_WINDOW + Duration::from_secs(1)).unwrap();
    for n in 0..=RECEIPT_CAP {
        let reference = format!("cmd-{n}");
        let sent = daemon.dispatch_supervisor_command(compact.clone(), reference.clone(), owner.clone()).await
            .unwrap_or_else(|error| panic!("command {n} refused: {error:#}"));
        assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
        tokio::time::timeout(Duration::from_secs(5), async {
            while daemon.app.mux.pane_inject_busy(&name) { tokio::task::yield_now().await; }
        }).await.unwrap();
        // The harness outcome was observed; all but the newest are past the window.
        let record = daemon.supervisor_commands.records.get_mut(&("device-a".to_owned(), reference)).unwrap();
        record.receipt.phase = Phase::Observed;
        if n < RECEIPT_CAP { record.started = aged; }
    }
    let runs = || String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/compact").count();
    tokio::time::timeout(Duration::from_secs(5), async { while runs() < RECEIPT_CAP + 1 { tokio::task::yield_now().await; } }).await.unwrap();
    assert_eq!(runs(), RECEIPT_CAP + 1);
    let newest = format!("cmd-{RECEIPT_CAP}");
    let replay = daemon.dispatch_supervisor_command(compact, newest, owner).await.unwrap();
    assert!(matches!(replay, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed),
        "a replay inside the window returns the stored receipt");
    assert_eq!(runs(), RECEIPT_CAP + 1, "a replay inside the window must not run the command again");
}
/// cas-4039: Commander's `!` line is typed once, exactly as the operator would type it.
/// Claude's own transcript brings the unescaped output back; Codex's screen does the same
/// for its history cell.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    // The line from the live Claude Code 2.1.332 probe: stdout, stderr and a failing status.
    let line = r#"echo "a<b>&c" >&2; printf "one\ntwo\n"; false"#;
    let bang = || Request::Shell { input: ShellInput::try_from(line.to_owned()).unwrap() };

    let (codex_root, mut codex) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    let codex_name = codex.app.supervisor_name().to_owned();
    codex.app.mux.get_mut(&codex_name).unwrap().feed("\x1bc\x1b[20;1H› \x1b[2mAsk Codex to do anything\x1b[0m".as_bytes()).unwrap();
    quiet_for(&mut codex, &codex_name, COMMAND_SETTLE);
    codex.dispatch_supervisor_command(bang(), "bang-codex".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while codex.app.mux.pane_inject_busy(&codex_name) || !std::fs::read(codex_root.path().join("input")).unwrap().ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    let typed = String::from_utf8_lossy(&std::fs::read(codex_root.path().join("input")).unwrap()).into_owned();
    assert_eq!(typed.matches(&format!("!{line}")).count(), 1, "{typed:?}");
    let ran = format!("\x1bc• You ran {line}\r\n  └ a<b>&c\r\n    one\r\n    two\r\n\x1b[20;1H› Ask Codex to do anything");
    codex.app.mux.get_mut(&codex_name).unwrap().feed(ran.as_bytes()).unwrap();
    let DaemonMessage::SupervisorCommandReceipt { receipt } = codex.dispatch_supervisor_command(Request::Status, "bang-codex".into(), owner.clone()).await.unwrap()
        else { panic!("status returns a receipt") };
    assert!(receipt.phase == Phase::Observed && receipt.output == "a<b>&c\none\ntwo", "{}", receipt.detail);
    assert_eq!(receipt.detail, shell_detail(&receipt.output, false));

    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.cc_session_id = Some("bang-claude".into()); store.update(&agent).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let path = projects.join("bang-claude.jsonl");
    let user = |at: DateTime<Utc>, content: &str| serde_json::json!({"type":"user","timestamp":at,"message":{"role":"user","content":content}});
    let ended = serde_json::json!({"type":"assistant","timestamp":Utc::now() - chrono::Duration::seconds(10),"message":{"role":"assistant","stop_reason":"end_turn"}});
    // An earlier run of the very same line is not this run's output. Its turn has ended.
    let stale = format!("{}\n{}\n", user(Utc::now() - chrono::Duration::seconds(20), &format!("<bash-input>{line}</bash-input>")),
        user(Utc::now() - chrono::Duration::seconds(20), "<bash-stdout>stale</bash-stdout><bash-stderr></bash-stderr>"));
    std::fs::write(&path, format!("{stale}{ended}\n")).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();

    let sent = daemon.dispatch_supervisor_command(bang(), "bang-claude".into(), owner.clone()).await.unwrap();
    assert!(matches!(sent, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.command == Command::Shell && receipt.phase == Phase::Submitted && receipt.output.is_empty()));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.dispatch_supervisor_command(Request::Status, "bang-claude".into(), owner.clone()).await.unwrap();
            if !daemon.app.mux.pane_inject_busy(&name) && std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let typed = String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).into_owned();
    assert_eq!(typed.matches(&format!("!{line}")).count(), 1, "{typed:?}");
    // Neither the durable receipt nor its debug form carries the line.
    assert!(!format!("{:?}", bang()).contains("printf"));
    assert!(!durable::load(daemon.app.cas_dir(), &daemon.session_name, &name).unwrap().iter().any(|row| row.to_string().contains("printf")));

    let at = daemon.supervisor_commands.records[&("device-a".to_owned(), "bang-claude".to_owned())].at;
    let later = at + chrono::Duration::seconds(1);
    std::fs::write(&path, format!("{stale}{ended}\n{}\n{}\n", user(later, &format!("<bash-input>{line}</bash-input>")),
        user(later, "<bash-stdout></bash-stdout><bash-stderr>a&lt;b&gt;&amp;c\none\ntwo\n</bash-stderr>"))).unwrap();
    let receipt = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "bang-claude".into(), owner.clone()).await.unwrap()
                else { panic!("status returns a receipt") };
            if receipt.phase != Phase::Submitted { break receipt; }
            tokio::task::yield_now().await;
        }
    }).await.expect("the shell run is read back from the harness transcript");
    assert_eq!(receipt.phase, Phase::Observed, "{}", receipt.detail);
    assert_eq!(receipt.output, "a<b>&c\none\ntwo");
    assert_eq!(receipt.detail, shell_detail(&receipt.output, true));
    assert_ne!(shell_detail(&receipt.output, true), shell_detail(&receipt.output, false));
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.cc_session_id = Some("finish-late".into()); store.update(&agent).unwrap();
    let projects = dirs::home_dir().unwrap().join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects).unwrap();
    let path = projects.join("finish-late.jsonl");
    let prior = serde_json::json!({"type":"assistant","timestamp":Utc::now() - chrono::Duration::seconds(2),"message":{"role":"assistant","stop_reason":"end_turn"}});
    std::fs::write(&path, format!("{prior}\n")).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "finish-late".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
            if !daemon.app.mux.pane_inject_busy(&name) && std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap();
    // Incident: Finish arrived at 21:39:20.866 and ended at 21:41:04.029.
    let at = record.at;
    record.started -= Duration::from_secs(104);
    let prompt = serde_json::json!({"type":"user","timestamp":at,"message":{"content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}});
    std::fs::write(&path, format!("{prompt}\n")).unwrap();
    let pending = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
    assert!(matches!(pending, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
    // Drain the first observation: absence of a completion must stay uncertain.
    if let Some(job) = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap().hook.take() {
        assert!(job.await.unwrap().is_none());
    }
    let done = serde_json::json!({"type":"assistant","timestamp":at + chrono::Duration::seconds(104),"message":{"stop_reason":"end_turn"}});
    std::fs::write(&path, format!("{prompt}\n{done}\n")).unwrap();
    daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
    let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap();
    let job = record.hook.as_mut().expect("late Finish must still read its native outcome");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !job.is_finished() { tokio::task::yield_now().await; }
    }).await.unwrap();
    let observed = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner).await.unwrap();
    assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
    assert_eq!(String::from_utf8_lossy(&std::fs::read(root.path().join("input")).unwrap()).matches("/finish").count(), 1);
}
// app-test #[test]
pub fn finish_needs_its_own_completed_harness_turn_not_an_echo_or_unrelated_reply() {
    use cas_mux::SupervisorCli::{Claude, Codex};
    use serde_json::json;
    let at = Utc::now();
    for (cli, prompt, done) in [
        (Claude, json!({"type":"user","timestamp":at,"message":{"content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}}),
            json!({"type":"assistant","timestamp":at,"message":{"stop_reason":"end_turn"}})),
        (Codex, json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"finish"}]}}),
            json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_complete"}})),
    ] {
        assert!(!finish_turn_handled(&[prompt.clone()], cli, at, "finish"));
        assert!(!finish_turn_handled(&[done.clone()], cli, at, "finish"));
        assert!(finish_turn_handled(&[prompt.clone(), done.clone()], cli, at, "finish"));
        // The standby request is its own turn: a finish turn never satisfies it.
        assert!(!finish_turn_handled(&[prompt.clone(), done.clone()], cli, at, "standby"));
        assert!(!finish_turn_handled(&[prompt, done], cli, at + chrono::Duration::seconds(1), "finish"));
    }
}
// app-test #[test]
pub fn codex_rollout_is_busy_from_turn_start_until_its_end_even_past_one_tail_window() {
    use std::io::Write;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let event = |kind: &str, turn: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}}).to_string() + "\n";
    // A killed earlier turn left its start unclosed; the last marker decides.
    std::fs::write(&path, event("task_started", "killed") + &event("task_started", "t1") + &event("task_complete", "t1")).unwrap();
    assert_eq!(codex_turn_open(&path), Some(false));
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    // Streamed output larger than the first tail window, quoting an end marker as text.
    let text = format!("{} \"type\":\"task_complete\"", "7\n".repeat(200 * 1024));
    let item = json!({"type":"event_msg","payload":{"type":"item_completed","item":{"text":text}}}).to_string() + "\n";
    write!(file, "{}{item}", event("task_started", "t2")).unwrap();
    assert_eq!(codex_turn_open(&path), Some(true), "Codex is mid-turn while its output is silent");
    write!(file, "{}", event("task_complete", "t2")).unwrap();
    assert_eq!(codex_turn_open(&path), Some(false));
}
// app-test #[test]
pub fn command_echo_is_not_execution_and_codex_model_selection_reads_only_its_own_info_cell() {
    let reload: Command = serde_json::from_str("\"mcp\"").expect("Commander must accept its semantic Reload Cassy command");
    assert_eq!(reload.mapping(cas_mux::SupervisorCli::Claude), Some("/mcp reconnect cas"));
    assert_eq!((reload.mapping(cas_mux::SupervisorCli::Grok), reload.mapping(cas_mux::SupervisorCli::Agy)), (Some("/mcps"), Some("/mcp")));
    for cli in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::OpenCode] {
        assert_eq!(reload.mapping(cli), None);
    }
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok, cas_mux::SupervisorCli::Agy] {
        assert_eq!(Command::Clear.mapping(cli), Some("/clear"));
    }
    assert_eq!(Command::Clear.mapping(cas_mux::SupervisorCli::OpenCode), None);
    assert!(native_observation(reload, "❯", "❯ /mcp reconnect cas\nSuccessfully reconnected to cas\n❯", "").is_none(), "only registry process/version evidence may confirm reload");
    assert!(native_observation(Command::Rewind, "❯", "Rewind\nRestore conversation\nNever mind", "").is_some_and(|(_, open)| open));
    assert!(native_observation(Command::Rewind, "│ ❯ │", "│ ❯ │\nSelect a message to rewind to", "").is_some_and(|(_, open)| open), "Grok keeps its prompt drawn under an overlay");
    assert!(native_observation(Command::Rewind, "❯", "❯", "").is_none(), "an unchanged idle prompt opened nothing");
    assert!(native_observation(Command::Rewind, ">", "> /rewind\n>", "").is_none(), "agy echoes the typed line, which is not a picker");
    for (cli, capture) in [
        (cas_mux::SupervisorCli::Codex, include_str!("../fixtures/native-models/codex-082842-shell.txt")),
        (cas_mux::SupervisorCli::Grok, include_str!("../fixtures/native-models/grok-083113-shell.txt")),
        (cas_mux::SupervisorCli::Agy, include_str!("../fixtures/native-models/agy-083344-shell.txt")),
    ] {
        assert_eq!(shell_screen_output(cli, capture, "echo probe-shell").as_deref(), Some("probe-shell"), "{cli:?}");
        assert_eq!(shell_screen_output(cli, capture, "echo another-line"), None, "{cli:?}: another line's run is not this one's output");
    }
    for (command, capture) in [
        (Command::Compact, include_str!("../fixtures/native-models/grok-083108-compact.txt")),
        (Command::Compact, include_str!("../fixtures/native-models/agy-083329-compact.txt")),
        (Command::Clear, include_str!("../fixtures/native-models/grok-083120-clear.txt")),
        (Command::Clear, include_str!("../fixtures/native-models/agy-083347-clear.txt")),
    ] {
        assert!(native_observation(command, "", capture, "").is_some(), "{command:?}: {capture}");
    }
    assert!(native_observation(Command::Compact, "❯", "❯ /compact\n❯", "").is_none());
    assert!(native_observation(Command::Compact, "›", "• Context compacted · 44s\n›", "").is_some());
    for (text, expected) in [
        ("• Model changed to gpt-6.1-sol xhigh for this conversation\n›", ("gpt-6.1-sol", Some("xhigh"))),
        ("• Model changed to gpt-6.2-sol high fast for this session only\n›", ("gpt-6.2-sol", Some("high"))),
        ("• Model changed to gpt-6-luna for this session only\n›", ("gpt-6-luna", None)),
    ] {
        assert_eq!(codex_model_selection(text), Some((expected.0.to_owned(), expected.1.map(str::to_owned))), "{text}");
    }
    for text in ["Select model\ngpt-6.1-sol", "› /model gpt-6.1-sol", "Model changed to gpt-6.1-sol xhigh", "• Failed to save default model: error"] {
        assert!(codex_model_selection(text).is_none(), "{text}");
    }
    assert_eq!(
        codex_model_selection("• Model changed to gpt-6-sol high for this session only\n• Model changed to gpt-6-luna medium for this session only\n›"),
        Some(("gpt-6-luna".to_owned(), Some("medium".to_owned()))), "the newest confirmation on screen is this pick");
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn a_rewind_picker_can_be_observed_and_closed_even_after_timeout() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::a_rewind_picker_can_be_observed_and_closed_even_after_timeout") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let name = daemon.app.supervisor_name().to_owned();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "rewind-capture".into(), owner.clone()).await.unwrap();
    // A real view can only open after the paced command submit reaches
    // the harness. Do not race that submit with this fixture's Escape.
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.mux.pane_inject_busy(&name)
            || !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\r") {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    // The original 90-second outcome expired before the picker arrived.
    daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap().started -= Duration::from_secs(91);
    let expired = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
    assert!(matches!(expired, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
    daemon.app.mux.get_mut(&name).unwrap().feed(rewind_picker().as_bytes()).unwrap();
    let observed = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
    assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == Phase::Observed && receipt.interactive), "{observed:?}");
    // Commander stops polling at Unconfirmed: its recovery Close must work
    // without first receiving the late observation above.
    let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap();
    record.receipt.phase = Phase::Unconfirmed;
    record.receipt.interactive = false;
    daemon.dispatch_supervisor_command(Request::Step { key: Key::Cancel }, "rewind-capture".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("input")).unwrap().ends_with(b"\x1b") { tokio::task::yield_now().await; }
    }).await.unwrap();
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1H❯".as_bytes()).unwrap();
    let closed = daemon.dispatch_supervisor_command(Request::Status, "rewind-capture".into(), owner.clone()).await.unwrap();
    assert!(matches!(closed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed && !receipt.interactive));
    let input = std::fs::read(root.path().join("input")).unwrap();
    assert_eq!(String::from_utf8_lossy(&input).matches("/rewind").count(), 1, "Close must not replay the uncertain command");
    // A stale recovery control must not send Escape to the idle prompt, nor into a turn the
    // operator started after the picker closed.
    for stale in ["\x1bc\x1b[10;1H✢ Working… (esc to interrupt)\x1b[20;1H❯", "\x1bc\x1b[20;1H❯"] {
        daemon.app.mux.get_mut(&name).unwrap().feed(stale.as_bytes()).unwrap();
        daemon.supervisor_commands.records.get_mut(&("device-a".into(), "rewind-capture".into())).unwrap().receipt.phase = Phase::Unconfirmed;
        daemon.dispatch_supervisor_command(Request::Step { key: Key::Cancel }, "rewind-capture".into(), owner.clone()).await.unwrap();
        assert_eq!(std::fs::read(root.path().join("input")).unwrap(), input, "{stale:?}");
    }
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Rewind, confirmed: true }, "rewind-next".into(), owner).await.unwrap();
}
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn native_clear_and_a_repeat_codex_compact_are_observed() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::native_clear_and_a_repeat_codex_compact_are_observed") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    let name = daemon.app.supervisor_name().to_owned();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc\x1b[20;1HREADY\r\n›".as_bytes()).unwrap();
    let owner = MessageAttribution { device_id: Some("device-a".into()), operator_verified: true, ..Default::default() };
    let submitted = daemon.dispatch_supervisor_command(
        Request::Run { command: Command::Clear, confirmed: true }, "cmd-clear".into(), owner.clone(),
    ).await.unwrap();
    assert!(matches!(submitted, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Submitted));
    wait_for_fixture_submit(&daemon, root.path(), 0).await;
    daemon.app.mux.get_mut(&name).unwrap().feed(
        "\x1bc\x1b[1;1HOpenAI Codex (v0.165.0)\r\nTip: Use the desktop app.\r\n\x1b[20;1H› Ask Codex to do anything".as_bytes(),
    ).unwrap();
    let observed = daemon.dispatch_supervisor_command(Request::Status, "cmd-clear".into(), owner.clone()).await.unwrap();
    assert!(matches!(observed, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Observed));
    // A repeat /compact prints the same cell; its old copy scrolls away and
    // the screen is unchanged, so only the pane's new output proves it (cas-7ec8).
    let status = "\x1bc\x1b[12;1H• Context compacted · 44s\r\n\x1b[20;1H› \x1b[2mAsk Codex to do anything\x1b[0m";
    daemon.app.mux.get_mut(&name).unwrap().feed(status.as_bytes()).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    let input = std::fs::read(root.path().join("input")).unwrap().len();
    daemon.dispatch_supervisor_command(Request::Run { command: Command::Compact, confirmed: false }, "cmd-status".into(), owner.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read(root.path().join("input")).unwrap()[input..].ends_with(b"\r") { tokio::task::yield_now().await; }
    }).await.unwrap();
    async fn daemon_status(daemon: &mut FactoryDaemon, client_ref: &str, owner: &MessageAttribution) -> Phase {
        match daemon.dispatch_supervisor_command(Request::Status, client_ref.into(), owner.clone()).await.unwrap() {
            DaemonMessage::SupervisorCommandReceipt { receipt } => receipt.phase,
            _ => unreachable!(),
        }
    }
    daemon.app.mux.get_mut(&name).unwrap().feed(status.as_bytes()).unwrap();
    assert_eq!(daemon_status(&mut daemon, "cmd-status", &owner).await, Phase::Submitted, "an unchanged screen alone proves nothing");
    daemon.buffer_pane_output(&name, status.as_bytes());
    assert_eq!(daemon_status(&mut daemon, "cmd-status", &owner).await, Phase::Observed);
}
/// Keep the same registered supervisor alive while the hub test changes its listing.
pub async fn claude_gateway_picker(account: &std::path::Path) -> (tempfile::TempDir, impl AsyncFn(&str) -> anyhow::Result<String>) {
    let (project, daemon) = super::super::supervisor_single_turn_tests::fixture().await;
    let store = crate::store::open_agent_store(daemon.app.cas_dir()).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.metadata.insert("supervisor_account_dir".into(), account.display().to_string());
    agent.metadata.insert("supervisor_transport".into(), "gateway".into());
    store.update(&agent).unwrap();
    (project, async move |id: &str| {
        daemon.checked_model_line(ModelPick { id: Some(id.into()), effort: None, speed: None }).await
    })
}

// app-test #[test]
pub fn a_model_pick_types_only_what_the_served_list_holds_in_each_harness_own_form() {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
    let model = |id: &str, efforts: &[&str], speeds: &[&str]| ModelOption {
        id: id.into(), label: id.into(), group: String::new(),
        efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
        speeds: speeds.iter().map(|speed| crate::factory::model_catalog::ModelSpeed { id: (*speed).to_owned(), label: (*speed).to_owned() }).collect(),
    };
    let list = [model("alpha", &["low", "high"], &["standard", "priority"]), model("beta", &[], &[])];
    let pick = |id: Option<&str>, effort: Option<ModelEffort>, speed: Option<ModelSpeed>| ModelPick { id: id.map(str::to_owned), effort, speed };
    let (low, high, priority) = (Some(ModelEffort::Low), Some(ModelEffort::High), Some(ModelSpeed::Priority));
    for (cli, picked, typed) in [
        (Claude, pick(Some("alpha"), None, None), "/model alpha"),
        (Claude, pick(None, high, None), "/effort high"),
        (Codex, pick(Some("alpha"), high, priority), "/model alpha --reasoning=high --speed=priority"),
        (Codex, pick(Some("beta"), None, None), "/model beta"),
        (Grok, pick(Some("alpha"), low, None), "/model alpha low"),
        (Agy, pick(Some("alpha"), high, None), "/model alpha-high"),
        (Agy, pick(Some("beta"), None, None), "/model beta"),
    ] {
        assert_eq!(model_line(cli, &picked, &list), Ok(typed.to_owned()), "{cli:?}");
    }
    for (cli, picked) in [
        (Claude, pick(Some("gamma"), None, None)),
        (Claude, pick(Some("alpha\r/exit"), None, None)),
        (Claude, pick(Some("alpha"), high, None)),
        (Claude, pick(None, None, None)),
        (Claude, pick(None, Some(ModelEffort::Xhigh), None)),
        (Codex, pick(None, high, None)),
        (Codex, pick(Some("alpha"), Some(ModelEffort::Xhigh), None)),
        (Codex, pick(Some("beta"), None, priority)),
        (Grok, pick(Some("alpha"), high, priority)),
        (Agy, pick(Some("alpha"), None, None)),
        (OpenCode, pick(Some("alpha"), None, None)),
    ] {
        assert!(model_line(cli, &picked, &list).is_err(), "{cli:?} {picked:?}");
    }
    assert!(model_line(Codex, &pick(Some("alpha"), None, None), &[]).is_err(), "an unreadable list types nothing");
}
// app-test #[test]
pub fn each_harness_settles_a_typed_model_line_on_its_own_captured_reply() {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
    macro_rules! capture { ($file:literal) => { include_str!(concat!("../fixtures/native-models/", $file, ".txt")) }; }
    // The pane's output since the line was typed is the screen's new lines.
    let reply = |cli, before: &str, current: &str| {
        let new = current.lines().filter(|line| !before.lines().any(|old| old == *line)).collect::<Vec<_>>().join("\n");
        model_outcome(cli, before, current, &new)
    };
    for (cli, before, current, phase, detail) in [
        (Codex, capture!("codex-082703-model-arg-entered"), capture!("codex-082714-model-arg-reasoning"), Phase::Observed, "Model changed to gpt-6-sol high for this session only"),
        (Codex, capture!("codex-082714-model-arg-reasoning"), capture!("codex-082722-model-arg-only"), Phase::Observed, "Model changed to gpt-6-luna medium for this session only"),
        (Codex, capture!("codex-082722-model-arg-only"), capture!("codex-082726-model-arg-bogus"), Phase::Rejected, "Model 'not-a-model' is unavailable."),
        (Claude, capture!("claude-084111-iso-boot"), capture!("claude-084119-iso-model-arg"), Phase::Observed, "Set model to Sonnet 5.5 and saved"),
        (Claude, capture!("claude-084119-iso-model-arg"), capture!("claude-084124-iso-effort"), Phase::Observed, "Set effort level to high"),
        (Claude, capture!("claude-084124-iso-effort"), capture!("claude-082405-effort-set"), Phase::Rejected, "API error: 400 unknown provider for model not-a-model"),
        (Grok, "", capture!("grok-082940-model-arg"), Phase::Observed, "Switched to Grok 4.6 (high effort)"),
        (Grok, capture!("grok-082940-model-arg"), capture!("grok-082948-model-arg-effort"), Phase::Rejected, "unknown effort level 'xhigh'"),
        (Grok, capture!("grok-082948-model-arg-effort"), capture!("grok-082951-model-bogus"), Phase::Rejected, "Unknown model: not-a-model"),
        (Agy, "", capture!("agy-083227-model-arg"), Phase::Observed, "Model set to Gemini 4 Hydrogen (Medium)"),
        (Agy, capture!("agy-083227-model-arg"), capture!("agy-083235-model-bogus"), Phase::Rejected, "Invalid model \"not-a-model\""),
        (Agy, capture!("agy-084001-model-arg2"), capture!("agy-084011-effort-arg2"), Phase::Observed, "Effort set to medium"),
        (Agy, capture!("agy-084011-effort-arg2"), capture!("agy-084015-effort-bogus"), Phase::Rejected, "Invalid effort \"bogus\""),
    ] {
        let (settled, said) = reply(cli, before, current).unwrap_or_else(|| panic!("{cli:?}: {detail}"));
        assert!(settled == phase && said.starts_with(detail), "{cli:?}: {settled:?} {said}");
    }
    let echoed = capture!("claude-084119-iso-model-arg");
    assert!(model_outcome(Claude, echoed, echoed, "").is_none(), "an unchanged screen and no new output prove nothing");
    assert!(model_outcome(Claude, echoed, &format!("{echoed}\n❯ /model sonnet"), "❯ /model sonnet").is_none(), "the typed echo is not a reply");
}
// app-test #[test]
pub fn prompt_readiness_refuses_busy_and_modal_screens() {
    assert!(idle_prompt("Switched to Grok 4.5 (low effort)\n╭──╮\n│ ❯                │\n╰──╯\nShift+Tab:mode"), "Grok boxes its prompt");
    assert!(!idle_prompt("╭──╮\n│ ❯ draft          │\n╰──╯"));
    assert!(idle_prompt("──\n>\n──\n? for shortcuts"), "agy's prompt is a bare >");
    assert!(!idle_prompt("> /model draft\n──"));
    assert!(idle_prompt("A reply\n❯\n? for shortcuts"));
    assert!(idle_prompt("❯ Try \"fix lint errors\"\n? for shortcuts"));
    assert!(!idle_prompt("✽ Compacting conversation… (14s · ↓ 975 tokens)\n❯"));
    assert!(!idle_prompt("✢ Flambéing… (7s · ↓ 633 tokens)\n❯"));
    assert!(!idle_prompt("· Flambéing… (8s · ↓ 640 tokens)\n❯"), "Claude's `·` spinner frame is busy (cas-1a93)");
    assert!(idle_prompt("✻ Cooked for 20s · done 11:21 PM\n❯"));
    assert!(!idle_prompt("Working · esc to interrupt\n❯"));
    assert!(!idle_prompt("Select model\n❯"));
    assert!(!idle_prompt("Still booting"));
    assert!(!idle_prompt("Compacting conversation…\n│ ❯                │"), "Grok mid-compaction");
    assert!(idle_prompt("Compacting conversation…\nCompaction completed in 5.5s.\n│ ❯                │"), "Grok's finished compaction leaves its start line in history");
    // cas-47995: text admits only Codex's whole placeholder with nothing typed under it; a cut
    // or split one needs the pane's faint cells (native dispatch test).
    assert!(idle_prompt("──────────────────────\n› Ask Codex to do anything\n──────────────────────\n  gpt-5.5 high"));
    assert!(!idle_prompt("──────────────────────\n› Ask Codex to do any\n──────────────────────\n  gpt-5.5 high"), "a typed lookalike");
    assert!(!idle_prompt("› Ask Codex to do\n  anything\n──"), "codex-cli 0.177.3 draws a typed draft of the placeholder's words so");
    assert!(!idle_prompt("› Ask Codex to do anything\n  please\n──"), "draft text under the whole placeholder");
    assert!(!idle_prompt("› Ask\n──"));
    assert!(!idle_prompt("❯\nreply\n❯ draft\n? for shortcuts"), "a prompt in history above a draft");
    assert!(!idle_prompt("› Ask Codex to do anything\n──\n› fix it\n──"), "a placeholder in history above a draft");
}
/// cas-ef1d: live model and effort switches (via Commander `/model` on Claude,
/// Codex, Grok, and Agy, or via observed transcript/hook metadata) update
/// `Mux::supervisor_launch` and survive `restart_supervisor_pane` / auto-clear.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn supervisor_model_switches_persist_across_restart_for_all_harnesses_cas_ef1d() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
    use std::os::unix::fs::PermissionsExt;

    if !fixture_child("ui::factory::daemon::runtime::supervisor_commands::tests::supervisor_model_switches_persist_across_restart_for_all_harnesses_cas_ef1d") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let argv_file = home.join("respawn-argv.txt");
    for (binary, version) in [
        ("cas", "cas 9.99.0"),
        ("codex", "codex-cli 0.177.3"),
        ("claude", "2.1.320 (Claude Code)"),
        ("grok", "grok 2.0.0"),
    ] {
        let script = bin.join(binary);
        let body = if binary == "cas" {
            "#!/bin/sh\nexit 0\n".to_string()
        } else {
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  --version) printf '%s\\n' '{version}'; exit 0 ;;\n  --help) printf '  --effort <level>\\n'; exit 0 ;;\nesac\nfor a in \"$@\"; do [ \"$a\" = \"features\" ] && exit 0; done\nprintf '%s\\n' \"$@\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\nexec /bin/sleep 30\n",
                argv_file.display()
            )
        };
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let agy_script = bin.join("agy");
    std::fs::write(
        &agy_script,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n  --version) printf 'agy 1.5.26\\n'; exit 0 ;;\n  --help) printf '  --effort <level>\\n'; exit 0 ;;\n  models) printf 'gemini-4-neon-xhigh\\tGemini 4 Neon (XHigh)\\ngemini-4-hydrogen-medium\\tGemini 4 Hydrogen (Medium)\\n'; exit 0 ;;\nesac\nprintf '%s\\n' \"$@\" > \"{0}.tmp\" && mv \"{0}.tmp\" \"{0}\"\nexec /bin/sleep 30\n",
            argv_file.display()
        ),
    ).unwrap();
    std::fs::set_permissions(&agy_script, std::fs::Permissions::from_mode(0o700)).unwrap();
    env.set("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--effort");

    // Seed account model caches for Codex and Grok so Commander accepts their picks.
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".codex/models_cache.json"), serde_json::json!({"models":[
        {"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"xhigh"}]},
    ]}).to_string()).unwrap();
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::write(home.join(".grok/models_cache.json"), serde_json::json!({"models":{
        "grok-4.6":{"info":{"id":"grok-4.6","name":"Grok 4.6","hidden":false,"reasoning_efforts":[{"id":"high"},{"id":"low"}]}},
    }}).to_string()).unwrap();

    let owner = MessageAttribution { device_id: Some("device-ef1d".into()), operator_verified: true, ..Default::default() };

    let cases: &[(
        cas_mux::SupervisorCli,
        (&str, &str),
        &str,
        Vec<(ModelPick, &str, bool)>,
        (&str, Option<&str>),
        Vec<&str>,
    )] = &[
        (
            Codex,
            ("gpt-6.1-sol", "high"),
            "\x1bc\x1b[19;1H›",
            vec![
                (
                    ModelPick { id: Some("gpt-6.3-astra".into()), effort: Some(ModelEffort::Xhigh), speed: None },
                    "\x1bc\x1b[19;1H■ Model 'gpt-6.3-astra' is unavailable.\r\n›",
                    false,
                ),
                (
                    ModelPick { id: Some("gpt-6.3-astra".into()), effort: Some(ModelEffort::Xhigh), speed: None },
                    "\x1bc\x1b[19;1H• Model changed to gpt-6.3-astra xhigh for this session only\r\n›",
                    true,
                ),
            ],
            ("gpt-6.3-astra", Some("xhigh")),
            vec!["--model", "gpt-6.3-astra", "model_reasoning_effort=xhigh"],
        ),
        (
            Claude,
            ("claude-opus-5-5", "xhigh"),
            "\x1bc\x1b[19;1H❯",
            vec![
                (
                    ModelPick { id: Some("claude-fable-5-2".into()), effort: None, speed: None },
                    "\x1bc\x1b[19;1HSet model to Fable 5.2 and saved\r\n❯",
                    true,
                ),
                (
                    ModelPick { id: None, effort: Some(ModelEffort::Medium), speed: None },
                    "\x1bc\x1b[19;1HSet effort level to medium\r\n❯",
                    true,
                ),
            ],
            ("claude-fable-5-2", Some("medium")),
            vec!["--model", "claude-fable-5-2", "--effort", "medium"],
        ),
        (
            Grok,
            ("grok-4.5", "high"),
            "\x1bc\x1b[19;1H╭──╮\r\n│ ❯ │\r\n╰──╯",
            vec![(
                ModelPick { id: Some("grok-4.6".into()), effort: Some(ModelEffort::Low), speed: None },
                "\x1bc\x1b[19;1HSwitched to Grok 4.6 (low effort)\r\n╭──╮\r\n│ ❯ │\r\n╰──╯",
                true,
            )],
            ("grok-4.6", Some("low")),
            vec!["-m", "grok-4.6", "--reasoning-effort", "low"],
        ),
        (
            Agy,
            ("gemini-4-neon-xhigh", "xhigh"),
            "\x1bc\x1b[19;1H──\r\n>\r\n──",
            vec![(
                ModelPick { id: Some("gemini-4-hydrogen".into()), effort: Some(ModelEffort::Medium), speed: None },
                "\x1bc\x1b[19;1HModel set to Gemini 4 Hydrogen (Medium)\r\n──\r\n>\r\n──",
                true,
            )],
            ("gemini-4-hydrogen", Some("medium")),
            vec!["--model", "gemini-4-hydrogen-medium"],
        ),
    ];

    for (case_idx, (cli, (boot_model, boot_effort), idle_screen, picks, (want_model, want_effort), want_args)) in cases.iter().enumerate() {
        let _ = std::fs::remove_file(&argv_file);
        let (root, mut daemon) = fixture_for(*cli).await;
        let name = daemon.app.supervisor_name().to_owned();
        let cas = daemon.app.cas_dir().to_path_buf();
        let store = crate::store::open_agent_store(&cas).unwrap();
        let mut agent = store.get("single-sup").unwrap();
        agent.metadata.insert("supervisor_model".into(), (*boot_model).into());
        agent.metadata.insert("supervisor_effort".into(), (*boot_effort).into());
        store.update(&agent).unwrap();
        daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
            name: name.clone(),
            cwd: root.path().to_path_buf(),
            cas_root: Some(cas.clone()),
            cli: *cli,
            worker_cli: *cli,
            model: Some((*boot_model).into()),
            effort: Some((*boot_effort).into()),
            teams: None,
            gateway_routed: false,
        });
        daemon.app.mux.get_mut(&name).unwrap().feed(idle_screen.as_bytes()).unwrap();
        for (step_idx, (pick, reply, expect_observed)) in picks.iter().enumerate() {
            quiet_for(&mut daemon, &name, COMMAND_SETTLE);
            let before_len = std::fs::read(root.path().join("input")).unwrap().len();
            let client_ref = format!("ef1d-{case_idx}-{step_idx}");
            daemon.dispatch_supervisor_command(Request::Model { pick: pick.clone() }, client_ref.clone(), owner.clone()).await.unwrap();
            wait_for_fixture_submit(&daemon, root.path(), before_len).await;
            daemon.app.mux.get_mut(&name).unwrap().feed(reply.as_bytes()).unwrap();
            daemon.buffer_pane_output(&name, reply.as_bytes());
            let settled = daemon.dispatch_supervisor_command(Request::Status, client_ref, owner.clone()).await.unwrap();
            let expected_phase = if *expect_observed { Phase::Observed } else { Phase::Rejected };
            assert!(
                matches!(settled, DaemonMessage::SupervisorCommandReceipt { ref receipt } if receipt.phase == expected_phase),
                "{cli:?} step {step_idx}: {settled:?}"
            );
            if !*expect_observed {
                let launch = daemon.app.mux.supervisor_launch().unwrap();
                assert_eq!(launch.model.as_deref(), Some(*boot_model), "rejected pick must not mutate launch");
                assert_eq!(store.get("single-sup").unwrap().metadata.get("supervisor_model").map(String::as_str), Some(*boot_model));
            }
        }
        let observed = store.get("single-sup").unwrap();
        assert_eq!(observed.metadata.get("supervisor_model").map(String::as_str), Some(*want_model), "{cli:?}");
        assert_eq!(observed.metadata.get("supervisor_effort").map(String::as_str), *want_effort, "{cli:?}");

        // Restart the supervisor pane (same path as auto-clear / restart_supervisor).
        let previous = daemon.app.restart_supervisor_pane(&format!("restarted-{case_idx}")).unwrap();
        drop(previous);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !argv_file.exists() || std::fs::read_to_string(&argv_file).unwrap_or_default().is_empty() {
            assert!(Instant::now() < deadline, "{cli:?}: restarted supervisor stub did not run");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let spawned_args: Vec<String> = std::fs::read_to_string(&argv_file)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        for expected in want_args {
            assert!(
                spawned_args.iter().any(|arg| arg == expected),
                "{cli:?}: expected {expected:?} in restarted supervisor args {spawned_args:?}"
            );
        }
        assert!(
            !spawned_args.iter().any(|arg| arg == boot_model),
            "{cli:?}: restarted supervisor must not revert to boot model {boot_model:?}: {spawned_args:?}"
        );
        daemon.app.mux.remove_pane(&name);
    }

    // Manual pane /model switch observed via transcript/hook metadata (`agent_model::record`)
    // also updates `mux.supervisor_launch` before `restart_supervisor_pane`, while un-observed
    // boot metadata never reverts a live switch.
    let _ = std::fs::remove_file(&argv_file);
    let (root, mut daemon) = fixture_for(Codex).await;
    let name = daemon.app.supervisor_name().to_owned();
    let cas = daemon.app.cas_dir().to_path_buf();
    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
        name: name.clone(),
        cwd: root.path().to_path_buf(),
        cas_root: Some(cas.clone()),
        cli: Codex,
        worker_cli: Codex,
        model: Some("gpt-6.1-sol".into()),
        effort: Some("high".into()),
        teams: None,
        gateway_routed: false,
    });
    // Boot-seeded (un-observed) metadata must not clobber a newer launch recipe.
    let store = crate::store::open_agent_store(&cas).unwrap();
    let mut agent = store.get("single-sup").unwrap();
    agent.metadata.insert("supervisor_model".into(), "gpt-6.1-sol".into());
    store.update(&agent).unwrap();
    daemon.app.mux.set_supervisor_model(Some("gpt-6.2-sol"), Some("medium"));
    daemon.app.sync_supervisor_launch_from_store();
    assert_eq!(daemon.app.mux.supervisor_launch().and_then(|l| l.model.as_deref()), Some("gpt-6.2-sol"));
    assert_eq!(daemon.app.mux.supervisor_launch().and_then(|l| l.effort.as_deref()), Some("medium"));

    // Observed switch recorded by transcript/hook (`agent_model::record`) wins on restart.
    crate::agent_model::record(&cas, "single-sup", Some("gpt-6.3-astra"), Some("xhigh"));
    let previous = daemon.app.restart_supervisor_pane("manual-switch-restart").unwrap();
    drop(previous);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !argv_file.exists() || std::fs::read_to_string(&argv_file).unwrap_or_default().is_empty() {
        assert!(Instant::now() < deadline, "manual-switch restarted supervisor stub did not run");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let spawned_args: Vec<String> = std::fs::read_to_string(&argv_file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(spawned_args.iter().any(|arg| arg == "gpt-6.3-astra"), "{spawned_args:?}");
    assert!(spawned_args.iter().any(|arg| arg == "model_reasoning_effort=xhigh"), "{spawned_args:?}");
    daemon.app.mux.remove_pane(&name);
}
