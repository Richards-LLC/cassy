//! `crates/cas-factory-runtime/src/factory/daemon/runtime/supervisor_commands/tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::supervisor_commands::COMMAND_SETTLE;
use crate::ui::factory::daemon::runtime::supervisor_commands::PendingRestart;
use crate::ui::factory::daemon::runtime::supervisor_commands::registered_cassy_server;
use crate::ui::factory::daemon::runtime::supervisor_commands::registered_cassy_servers;
use crate::ui::factory::daemon::runtime::supervisor_commands::reload_observation;
use crate::ui::factory::daemon::runtime::supervisor_commands::start_clock_at;
use crate::ui::factory::daemon::runtime::supervisor_commands::verify_claude_reload_version;
use crate::ui::factory::daemon::runtime::supervisor_commands::tests::*;
use crate::ui::factory::daemon::runtime::supervisor_commands::*;
use chrono::Utc;
use crate::ui::factory::{DaemonMessage, MessageAttribution};
use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;
use crate::ui::factory::daemon::runtime::supervisor_commands::reload_menu::{Menu, Stage};
use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::known_build_hash;
use crate::ui::factory::supervisor_commands::{SupervisorCommand as Command, SupervisorCommandPhase as Phase, SupervisorCommandRequest as Request};
use std::time::{Duration, Instant};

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

#[tokio::test(flavor = "current_thread")]
async fn reload_cassy_requires_a_replacement_live_registry_pid_and_version() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for};
    use cas_store::HistoryStore;
    if !fixture_child("factory_app_tests::supervisor_commands::reload_cassy_requires_a_replacement_live_registry_pid_and_version") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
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
        if cli == cas_mux::SupervisorCli::OpenCode {
            let own = "single-sup";
            daemon.app.mux.supervisor().unwrap().set_harness_session_id(own);
            let cas = daemon.app.cas_dir().to_path_buf();
            let state_path = cas_mux::opencode_session_state_path(&cas, own);
            let request = state_path.with_extension("reload-request.json");
            let mut state = cas_mux::OpenCodeSessionState::new(own, root.path().to_string_lossy());
            state.reload_supported = true;
            state.liveness = cas_mux::OpenCodeLiveness::Busy;
            state.last_event_at = Utc::now().timestamp_millis() as u64;
            cas_mux::persist_opencode_session_state(&state_path, &state).unwrap();
            let old = process();
            record(&daemon, old.0.id(), Some("9.99.1"));
            daemon.advance_queued_command();
            tokio::time::timeout(Duration::from_secs(5), async {
                while daemon.supervisor_commands.auto_reload.waiting.is_none() {
                    daemon.advance_auto_reload();
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("OpenCode detects the installed build during the active turn");
            assert!(daemon.supervisor_commands.auto_reload.waiting.unwrap().contains("turn"));
            assert!(!request.exists());
            daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc┃\r\n┃ Cassy-Supervisor · OpenCode over ACP\r\n╹▀▀".as_bytes()).unwrap();
            state.liveness = cas_mux::OpenCodeLiveness::Idle;
            cas_mux::persist_opencode_session_state(&state_path, &state).unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !request.exists() {
                    daemon.advance_auto_reload();
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("the first quiet turn requests a plugin reconnect");
            assert!(daemon.supervisor_commands.auto_reload.waiting.is_none());
            std::fs::remove_file(&request).unwrap();
            state.liveness = cas_mux::OpenCodeLiveness::Busy;
            cas_mux::persist_opencode_session_state(&state_path, &state).unwrap();
            let receipt = daemon.dispatch_supervisor_command(run, "reload".into(), owner.clone()).await.unwrap();
            assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued && receipt.can_reload_now));
            let step = Request::Step { key: crate::ui::factory::supervisor_commands::SupervisorCommandKey::ReloadNow };
            daemon.dispatch_supervisor_command(step.clone(), "reload".into(), owner.clone()).await.unwrap();
            assert!(request.exists());
            std::fs::remove_file(&request).unwrap();
            daemon.dispatch_supervisor_command(step, "reload".into(), owner.clone()).await.unwrap();
            assert!(!request.exists(), "a repeated click never reconnects twice");
            assert!(daemon.supervisor_commands.restart.is_none());
            assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
            continue;
        }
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
        *crate::factory_binary_skew::INSTALLED_BUILD_FOR_TEST.lock().unwrap() = Some("another-build".into());
        let rebuilt = daemon.dispatch_supervisor_command(Request::Run { command, confirmed: false }, "reload-rebuild".into(), owner.clone()).await.unwrap();
        assert!(matches!(rebuilt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase != Phase::Observed));
        assert!(reload_observation(daemon.app.cas_dir(), &daemon.session_name, &name, &[old.0.id()], sent).is_some_and(|(phase, _)| phase == Phase::Unconfirmed),
            "the same-version replacement on the old build does not prove the reload");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory_app_tests::supervisor_commands::reload_cassy_recovers_a_disconnected_or_duplicated_supervisor_mcp_cas_b8ab") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // A Codex reload restarts the supervisor; a stand-in codex takes the relaunch.
    // The relaunched child's PATH starts with its private stand-in directory.
    let bin = std::env::split_paths(&std::env::var_os("PATH").unwrap()).next().unwrap();
    assert!(bin.starts_with(std::env::temp_dir()), "{}", bin.display());
    for (tool, script) in [("codex", "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.0.0-test'; exit 0; fi\nif [ \"$1\" = login ]; then exit 0; fi\nexec /bin/sleep 300\n"),
        ("codex-code-mode-host", "#!/bin/sh\nexit 0\n")] {
        std::fs::write(bin.join(tool), script).unwrap();
        std::fs::set_permissions(bin.join(tool), <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755)).unwrap();
    }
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
#[tokio::test(flavor = "current_thread")]
async fn grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory_app_tests::supervisor_commands::grok_usage_is_read_from_its_panel_recorded_and_the_panel_closed") { return; }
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

#[tokio::test(flavor = "current_thread")]
async fn a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory_app_tests::supervisor_commands::a_busy_supervisor_on_an_older_cassy_reconnects_once_when_its_turn_ends_cas_cc14") { return; }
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
