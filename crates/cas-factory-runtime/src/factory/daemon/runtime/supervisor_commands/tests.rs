use super::super::lifecycle::lifecycle_test_hooks;
use super::super::supervisor_single_turn_tests::known_build_hash;
use super::*;

#[test]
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

/// OpenCode 2.6.7's own screens: its start page, and a conversation with its composer below.
#[test]
pub fn opencode_takes_a_command_only_at_its_empty_composer() {
    let rule = "  ╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀";
    let footer = "  ┃  Cassy-Supervisor auto · mock Stand-in";
    let chat = |draft: &str, status: &str| format!("  ┃\n  ┃  hello there\n  ┃\n\n     MOCKOK hello there\n\n  ┃\n{draft}  ┃\n{footer}\n{rule}\n  {status}shift+tab agents  ctrl+p commands");
    let start = format!("          ┃\n          ┃  Ask anything… \"Fix a TODO in the codebase\"\n          ┃\n{footer}\n{rule}\n\n\n  ⊙ 1 MCP /mcps");
    assert!(opencode_prompt(&start, false));
    assert!(opencode_prompt(&chat("", ""), false));
    assert!(!opencode_prompt(&chat("  ┃  draft words\n", ""), true));
    assert!(!opencode_prompt(&chat("  ┃ /compact      Compact session      ┃\n  ┃\n  ┃  /\n", ""), true));
    assert!(!opencode_prompt(&chat("", "⬝⬝⬝⬝ esc interrupt   "), false));
    assert!(!opencode_prompt("", true));
    // Its timeline, as opened and with text typed to search it, over an empty composer.
    for title in ["Search timeline", "zzz"] {
        let open = chat("", "").replace("MOCKOK hello there", &format!("MOCKOK hel    {title}                         esc"));
        assert!(!opencode_prompt(&open, true), "{title}");
        assert!(native_observation(Command::Rewind, &chat("", ""), &open, "").is_some_and(|(_, open)| open), "{title}");
    }
    assert!(native_observation(Command::Rewind, "", &chat("", ""), "").is_none());
    // `/clear` returns it to the start page; over ACP the pane host says so.
    let over_acp = chat("", "").replace("MOCKOK hello there", "● New conversation");
    for (now, cleared) in [(&start, true), (&over_acp, true), (&chat("", "").replace("MOCKOK hello there", "✗ No new conversation: no room"), false)] {
        assert_eq!(native_observation(Command::Clear, &chat("", ""), now, "").is_some(), cleared, "{now}");
    }
    let agy_over_acp = format!("● New conversation\n────\n>\n────\nAntigravity over ACP{}", "\n".repeat(40));
    assert!(native_observation(Command::Clear, "MANGO\n>", &agy_over_acp, "").is_some(), "a cleared pane draws its prompt at the top");
}

#[test]
pub fn opencode_shell_output_is_the_row_of_that_line() {
    let at = Utc::now();
    let rows = [serde_json::json!({"type":"shell","timestamp":at,"command":"echo hi","output":"hi\n"})];
    assert_eq!(opencode_shell_output(&rows, at, "echo hi").as_deref(), Some("hi"));
    assert_eq!(opencode_shell_output(&rows, at, "echo other"), None);
    assert_eq!(opencode_shell_output(&rows, at + chrono::Duration::seconds(1), "echo hi"), None);
}

#[test]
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
pub struct Child(pub std::process::Child);
impl Drop for Child { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
pub fn process() -> Child { Child(crate::bounded_process::Command::new("/bin/sleep").arg("120").spawn().unwrap()) }
/// Register `pid` as the supervisor's live Cassy MCP, running `version`.
pub fn record(daemon: &FactoryDaemon, pid: u32, version: Option<&str>) {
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
pub fn quiet_for(daemon: &mut FactoryDaemon, name: &str, quiet: Duration) {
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

#[tokio::test(flavor = "current_thread")]
pub async fn queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::queued_command_survives_daemon_restart_and_is_typed_once_cas_7d2d") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::an_mcp_panel_on_screen_keeps_the_pane_held_whoever_owns_it") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::finish_accepts_an_idle_supervisor_with_a_repainting_background_shell_cas_88ca") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn command_immediately_after_real_reply_waits_for_silence_then_sends() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::command_immediately_after_real_reply_waits_for_silence_then_sends") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::queued_finish_can_be_cancelled_without_typing_then_exit_is_accepted_cas_f1a2") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::native_dispatch_refuses_busy_and_foreign_callers_and_recovers_a_closed_chooser") { return; }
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
    let pick = |id: &str, effort| Request::Model { pick: ModelPick { variant: None, id: Some(id.into()), effort, speed: None } };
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
#[tokio::test(flavor = "current_thread")]
pub async fn command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::command_receipts_expire_after_the_replay_window_but_replays_inside_it_do_not_rerun") { return; }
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
        tokio::task::yield_now().await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(200)).await;
        tokio::time::resume();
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
#[tokio::test(flavor = "current_thread")]
pub async fn a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture, fixture_for};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::a_bang_line_is_typed_once_and_its_output_comes_back_cas_4039") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::finish_resolves_after_the_native_turn_outlasts_the_timeout_cas_5b8a") { return; }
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
    let prompt = serde_json::json!({"type":"user","timestamp":at,"message":{"role":"user","content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}});
    std::fs::write(&path, format!("{prompt}\n")).unwrap();
    let pending = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
    assert!(matches!(pending, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let DaemonMessage::SupervisorCommandReceipt { receipt } = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap()
                else { panic!("status returns a receipt") };
            if receipt.phase == Phase::Submitted { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("a running Finish turn is reported as running");
    let exit = daemon.dispatch_supervisor_command(Request::Run { command: Command::Exit, confirmed: true }, "exit-late".into(), owner.clone()).await.unwrap();
    assert!(matches!(exit, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    daemon.dispatch_supervisor_command(Request::Cancel, "exit-late".into(), owner.clone()).await.unwrap();
    let record = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap();
    record.started -= REPLAY_WINDOW;
    let lost = daemon.dispatch_supervisor_command(Request::Status, "finish-late".into(), owner.clone()).await.unwrap();
    assert!(matches!(lost, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Unconfirmed));
    if let Some(job) = daemon.supervisor_commands.records.get_mut(&("device-a".into(), "finish-late".into())).unwrap().hook.take() { job.await.unwrap(); }
    let done = serde_json::json!({"type":"assistant","timestamp":at + chrono::Duration::seconds(104),"message":{"role":"assistant","stop_reason":"end_turn"}});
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
    let late = ("device-a".to_owned(), "finish-late".to_owned());
    let record = daemon.supervisor_commands.records.get_mut(&late).unwrap();
    record.receipt.phase = Phase::Submitted;
    record.turn_running = true;
    record.started = Instant::now() - Duration::from_secs(104);
    let owner = MessageAttribution { device_id: Some("device-b".into()), operator_verified: true, ..Default::default() };
    let next = daemon.dispatch_supervisor_command(Request::Run { command: Command::Finish, confirmed: true }, "finish-next".into(), owner).await.unwrap();
    assert!(matches!(next, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued));
    assert_eq!(daemon.supervisor_commands.records[&late].receipt.phase, Phase::Observed);
}
#[test]
pub fn finish_needs_its_own_completed_harness_turn_not_an_echo_or_unrelated_reply() {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
    use serde_json::json;
    let at = DateTime::from_timestamp(1_798_387_274, 128_653_162).unwrap();
    let grok = |update: serde_json::Value| json!({"timestamp":at.timestamp(),"timestamp_us":at.timestamp_micros() + 1,"method":"session/update","params":{"update":update}});
    for (cli, prompt, wake, done) in [
        (Claude, json!({"type":"user","timestamp":at,"message":{"content":"<command-message>finish</command-message>\n<command-name>/finish</command-name>"}}),
            json!({"type":"user","timestamp":at,"message":{"role":"user","content":"wake: message from quick-newt-65 (msg 187)"}}),
            json!({"type":"assistant","timestamp":at,"message":{"stop_reason":"end_turn"}})),
        (Codex, json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"finish"}]}}),
            json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"wake: message from quick-newt-65 (msg 187)"}]}}),
            json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_complete"}})),
        (OpenCode, json!({"type":"prompt","timestamp":at,"id":"msg_1","text":"finish"}),
            json!({"type":"prompt","timestamp":at,"id":"msg_2","text":"wake: message from quick-newt-65 (msg 187)"}),
            json!({"type":"turn_ended","timestamp":at,"outcome":"succeeded","text":"Done."})),
        (Agy, json!({"type":"USER_INPUT","status":"DONE","created_at":"2026-12-27T16:01:14Z","content":"<USER_REQUEST>\n/finish\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n/standby is a [Slash Command]"}),
            json!({"type":"USER_INPUT","status":"DONE","created_at":"2026-12-27T16:01:14Z","content":"<USER_REQUEST>\nwake: message from quick-newt-65 (msg 187)\n</USER_REQUEST>"}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-27T16:01:14Z","content":"Done."})),
        (Grok, grok(json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"/finish"}})),
            grok(json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"wake: message from quick-newt-65 (msg 187)"}})),
            grok(json!({"sessionUpdate":"turn_completed","stop_reason":"end_turn"}))),
    ] {
        assert_eq!(skill_turn(&[prompt.clone()], cli, at, "finish"), SkillTurn::Running);
        assert_eq!(skill_turn(&[done.clone()], cli, at, "finish"), SkillTurn::Unseen);
        assert_eq!(skill_turn(&[prompt.clone(), done.clone()], cli, at, "finish"), SkillTurn::Completed);
        assert_eq!(skill_turn(&[prompt.clone(), wake.clone()], cli, at, "finish"), SkillTurn::Running, "{cli:?} wake mid-turn");
        assert_eq!(skill_turn(&[prompt.clone(), wake, done.clone()], cli, at, "finish"), SkillTurn::Completed, "{cli:?} wake mid-turn");
        // The standby request is its own turn: a finish turn never satisfies it.
        assert_eq!(skill_turn(&[prompt.clone(), done.clone()], cli, at, "standby"), SkillTurn::Unseen);
        assert_eq!(skill_turn(&[prompt, done], cli, at + chrono::Duration::seconds(1), "finish"), SkillTurn::Unseen);
    }
    let codex = |kind: &str| json!({"type":"event_msg","timestamp":at,"payload":{"type":kind}});
    let asked = json!({"type":"response_item","timestamp":at,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"finish"}]}});
    assert_eq!(skill_turn(&[codex("task_started"), asked, codex("task_started"), codex("task_complete")], Codex, at, "finish"), SkillTurn::Unseen);
    let asked = json!({"type":"user","timestamp":at,"message":{"role":"user","content":"<command-name>/finish</command-name>"}});
    assert_eq!(skill_turn(&[asked, json!({"type":"system","subtype":"turn_duration","timestamp":at})], Claude, at, "finish"), SkillTurn::Unseen);
    let agy = |kind: &str, extra: serde_json::Value| { let mut row = json!({"type":kind,"status":"DONE","created_at":"2026-12-27T16:01:15Z"}); row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone()); row };
    let mut rows = vec![agy("USER_INPUT", json!({"content":"<USER_REQUEST>\n/standby\n</USER_REQUEST>"})), agy("PLANNER_RESPONSE", json!({"tool_calls":[{"name":"run"}]})), agy("GENERIC", json!({})), agy("SYSTEM_MESSAGE", json!({}))];
    assert_eq!(skill_turn(&rows, Agy, at, "standby"), SkillTurn::Running, "mid-turn rows keep the request");
    rows.push(agy("PLANNER_RESPONSE", json!({})));
    assert_eq!(skill_turn(&rows, Agy, at, "standby"), SkillTurn::Completed);
    let old = |update: serde_json::Value| json!({"timestamp":at.timestamp(),"params":{"update":update}});
    for (stop, expected) in [("end_turn", SkillTurn::Completed), ("cancelled", SkillTurn::Unseen), ("error", SkillTurn::Unseen)] {
        let rows = [old(json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"/standby"}})), old(json!({"sessionUpdate":"turn_completed","stop_reason":stop}))];
        assert_eq!(skill_turn(&rows, Grok, at, "standby"), expected, "{stop}");
    }
}
#[test]
pub fn a_finish_turn_larger_than_one_tail_window_keeps_its_request() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let at = DateTime::from_timestamp(1_798_387_274, 128_653_162).unwrap();
    let step = |kind: &str, time: &str, content: &str| json!({"type":kind,"status":"DONE","created_at":time,"content":content}).to_string() + "\n";
    let work = step("GENERIC", "2026-12-27T16:02:00Z", &"x".repeat(1024)).repeat(1200);
    std::fs::write(&path, step("USER_INPUT", "2026-12-27T16:01:14Z", "<USER_REQUEST>\n/finish\n</USER_REQUEST>") + &work + &step("PLANNER_RESPONSE", "2026-12-27T16:02:57Z", "Done.")).unwrap();
    let rows = rows_since(&path, cas_mux::SupervisorCli::Agy, at).unwrap();
    assert_eq!(skill_turn(&rows, cas_mux::SupervisorCli::Agy, at, "finish"), SkillTurn::Completed);
}
#[test]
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
#[test]
pub fn command_echo_is_not_execution_and_codex_model_selection_reads_only_its_own_info_cell() {
    let reload: Command = serde_json::from_str("\"mcp\"").expect("Commander must accept its semantic Reload Cassy command");
    assert_eq!(reload.mapping(cas_mux::SupervisorCli::Claude), Some("/mcp reconnect cas"));
    assert_eq!((reload.mapping(cas_mux::SupervisorCli::Grok), reload.mapping(cas_mux::SupervisorCli::Agy)), (Some("/mcps"), Some("/mcp")));
    for cli in [cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::OpenCode] {
        assert_eq!(reload.mapping(cli), None);
    }
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex, cas_mux::SupervisorCli::Grok, cas_mux::SupervisorCli::Agy, cas_mux::SupervisorCli::OpenCode] {
        assert_eq!(Command::Clear.mapping(cli), Some("/clear"));
    }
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
#[tokio::test(flavor = "current_thread")]
pub async fn a_rewind_picker_can_be_observed_and_closed_even_after_timeout() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::a_rewind_picker_can_be_observed_and_closed_even_after_timeout") { return; }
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
#[tokio::test(flavor = "current_thread")]
pub async fn native_clear_and_a_repeat_codex_compact_are_observed() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::native_clear_and_a_repeat_codex_compact_are_observed") { return; }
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
        daemon.checked_model_line(ModelPick { variant: None, id: Some(id.into()), effort: None, speed: None }).await
    })
}

#[test]
pub fn a_model_pick_types_only_what_the_served_list_holds_in_each_harness_own_form() {
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok, OpenCode};
    let model = |id: &str, efforts: &[&str], speeds: &[&str]| ModelOption {
        id: id.into(), label: id.into(), group: String::new(), default_effort: None,
        efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
        speeds: speeds.iter().map(|speed| crate::factory::model_catalog::ModelSpeed { id: (*speed).to_owned(), label: (*speed).to_owned() }).collect(),
    };
    let list = [model("alpha", &["low", "high"], &["standard", "priority"]), model("beta", &[], &[])];
    let pick = |id: Option<&str>, effort: Option<ModelEffort>, speed: Option<ModelSpeed>| ModelPick { variant: None, id: id.map(str::to_owned), effort, speed };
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
#[test]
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
#[test]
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
#[tokio::test(flavor = "current_thread")]
pub async fn supervisor_model_switches_persist_across_restart_for_all_harnesses_cas_ef1d() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    use cas_mux::SupervisorCli::{Agy, Claude, Codex, Grok};
    use std::os::unix::fs::PermissionsExt;

    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::supervisor_model_switches_persist_across_restart_for_all_harnesses_cas_ef1d") { return; }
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
                    ModelPick { variant: None, id: Some("gpt-6.3-astra".into()), effort: Some(ModelEffort::Xhigh), speed: None },
                    "\x1bc\x1b[19;1H■ Model 'gpt-6.3-astra' is unavailable.\r\n›",
                    false,
                ),
                (
                    ModelPick { variant: None, id: Some("gpt-6.3-astra".into()), effort: Some(ModelEffort::Xhigh), speed: None },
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
                    ModelPick { variant: None, id: Some("claude-fable-5-2".into()), effort: None, speed: None },
                    "\x1bc\x1b[19;1HSet model to Fable 5.2 and saved\r\n❯",
                    true,
                ),
                (
                    ModelPick { variant: None, id: None, effort: Some(ModelEffort::Medium), speed: None },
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
                ModelPick { variant: None, id: Some("grok-4.6".into()), effort: Some(ModelEffort::Low), speed: None },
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
                ModelPick { variant: None, id: Some("gemini-4-hydrogen".into()), effort: Some(ModelEffort::Medium), speed: None },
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

        let config = cas.join("config.toml");
        std::fs::write(&config, "[llm]\nlocal_only = true\n").unwrap();
        let refusal = daemon.begin_supervisor_restart("test").unwrap_err();
        assert!(refusal.contains("llm.supervisor.harness") && refusal.contains(cli.backend().name()), "{refusal}");
        assert!(!daemon.app.mux.supervisor().unwrap().has_exited());
        let refusal = daemon.app.restart_supervisor_pane("recover").err().unwrap().to_string();
        assert!(refusal.contains("llm.supervisor.harness"), "{refusal}");
        assert!(!argv_file.exists());
        std::fs::write(config, "[llm]\nlocal_only = false\n").unwrap();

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

/// The plugin's side is `scripts/test-opencode-slack-policy.mjs`; this answers as it does.
#[tokio::test(flavor = "current_thread")]
pub async fn an_opencode_pick_goes_to_its_plugin_and_only_a_switch_changes_the_recorded_model() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::an_opencode_pick_goes_to_its_plugin_and_only_a_switch_changes_the_recorded_model") { return; }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let cli = cas_mux::SupervisorCli::OpenCode;
    let (root, mut daemon) = fixture_for(cli).await;
    let (name, cas) = (daemon.app.supervisor_name().to_owned(), daemon.app.cas_dir().to_path_buf());
    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
        name: name.clone(), cwd: root.path().to_path_buf(), cas_root: Some(cas.clone()), cli, worker_cli: cli,
        model: Some("studio/model-a".into()), effort: Some("high".into()), teams: None, gateway_routed: false,
    });
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc  ┃\r\n  ┃\r\n  ┃  Cassy-Supervisor auto · studio model-a\r\n  ╹▀▀▀▀▀▀▀▀▀▀▀▀\r\n  shift+tab agents".as_bytes()).unwrap();
    let owner = MessageAttribution { operator_verified: true, device_id: Some("phone".into()), ..Default::default() };
    let pick = |id: &str| Request::Model { pick: ModelPick { variant: None, id: Some(id.into()), effort: None, speed: None } };
    let request = cas_mux::opencode_model_request_path(&cas, "single-sup");
    let launch = |daemon: &FactoryDaemon| daemon.app.mux.supervisor_launch().map(|launch| (launch.model.clone(), launch.effort.clone())).unwrap();

    let transcript = cas_mux::opencode_session_transcript_path(&cas, "single-sup");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let row = |kind: &str| serde_json::json!({"timestamp": Utc::now().to_rfc3339(), "type": kind, "outcome": "succeeded"}).to_string() + "\n";
    std::fs::write(&transcript, row("turn_started")).unwrap();
    daemon.dispatch_supervisor_command(pick("bench/org/model-b"), "busy".into(), owner.clone()).await.unwrap_err();
    assert!(!request.exists(), "a busy turn is not asked to switch");
    std::fs::write(&transcript, row("turn_started") + &row("turn_ended")).unwrap();

    std::fs::write(cas.join("config.toml"), r#"
[llm]
local_only = true
[llm.local]
harnesses = ["opencode"]
models = ["studio/model-c", "bench/org/Model B"]
"#).unwrap();
    quiet_for(&mut daemon, &name, COMMAND_SETTLE);
    let refused = daemon.dispatch_supervisor_command(pick("studio/unlisted"), "unlisted".into(), owner.clone()).await.unwrap_err();
    assert!(refused.to_string().contains("llm.supervisor.model=\"studio/unlisted\""), "{refused}");
    assert!(!request.exists());

    for (client_ref, model, variant, detail, phase, recorded) in [
        ("stale", "studio/model-c", None, "studio/model-c is no longer loaded", Phase::Rejected, ("studio/model-a", Some("high"))),
        // The browser reloads here and never asks again.
        ("moved", "bench/org/Model B", None, "", Phase::Observed, ("bench/org/Model B", None)),
        ("level", "bench/org/Model B", Some("medium"), "", Phase::Observed, ("bench/org/Model B", Some("medium"))),
        ("reset", "bench/org/Model B", Some("default"), "", Phase::Observed, ("bench/org/Model B", Some("default"))),
    ] {
        quiet_for(&mut daemon, &name, COMMAND_SETTLE);
        let mut request_pick = pick(model);
        if let Request::Model { pick } = &mut request_pick { pick.variant = variant.map(str::to_owned); }
        daemon.dispatch_supervisor_command(request_pick, client_ref.into(), owner.clone()).await.unwrap();
        let asked: cas_mux::OpenCodeModelRequest = serde_json::from_slice(&std::fs::read(&request).unwrap()).unwrap();
        assert_eq!(asked.variant.as_deref(), variant);
        assert_eq!((asked.id.as_str(), asked.model.as_str()), (format!("phone/{client_ref}").as_str(), model));
        let settle = |answered: DaemonMessage| match answered { DaemonMessage::SupervisorCommandReceipt { receipt } => receipt, other => panic!("{other:?}") };
        // Until the plugin answers this request, an earlier answer proves nothing.
        let waiting = settle(daemon.dispatch_supervisor_command(Request::Status, client_ref.into(), owner.clone()).await.unwrap());
        assert_eq!(waiting.phase, Phase::Submitted);
        let answer = cas_mux::OpenCodeModelAnswer { id: asked.id, model: model.into(), switched: detail.is_empty(), detail: detail.into(), active: detail.is_empty().then(|| model.into()), active_variant: variant.map(str::to_owned) };
        std::fs::write(cas_mux::opencode_model_answer_path(&cas, "single-sup"), serde_json::to_vec(&answer).unwrap()).unwrap();
        if client_ref == "moved" {
            tokio::time::timeout(Duration::from_secs(10), async {
                while launch(&daemon).0.as_deref() != Some(model) {
                    daemon.advance_opencode_model();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }).await.expect("the daemon reads the answer on its own");
            assert_eq!(daemon.supervisor_commands.records[&("phone".to_owned(), client_ref.to_owned())].receipt.phase, phase);
        }
        let receipt = settle(daemon.dispatch_supervisor_command(Request::Status, client_ref.into(), owner.clone()).await.unwrap());
        assert!(receipt.phase == phase && receipt.detail.contains(model), "{receipt:?}");
        if let Some(level) = variant { assert!(receipt.detail.contains(level)); }
        assert_eq!(launch(&daemon), (Some(recorded.0.to_owned()), recorded.1.map(str::to_owned)));
    }
    let store = crate::store::open_agent_store(&cas).unwrap();
    assert_eq!(store.get("single-sup").unwrap().metadata.get("supervisor_model").map(String::as_str), Some("bench/org/Model B"));
    assert_eq!(store.get("single-sup").unwrap().metadata.get("supervisor_effort").map(String::as_str), Some("default"));
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty(), "nothing is typed into OpenCode");
    daemon.app.mux.remove_pane(&name);
}

/// OpenCode has no SessionStart hook. Its killed predecessor kept the name, so
/// the restarted supervisor's Cassy server was refused and never registered.
#[tokio::test(flavor = "current_thread")]
pub async fn a_restarted_opencode_supervisor_replaces_the_one_it_killed() {
    use super::super::supervisor_single_turn_tests::fixture_child;
    use std::os::unix::fs::PermissionsExt;

    if !fixture_child("factory::daemon::runtime::supervisor_commands::tests::a_restarted_opencode_supervisor_replaces_the_one_it_killed") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [
        ("cas", "exit 0"),
        ("opencode", r#"[ "$1" = models ] && { echo qwencloud/qwen3.8-max; exit 0; }
[ "$1" = debug ] && { echo '[]'; exit 0; }
for flag; do [ "$flag" = --cassy-flag-check ] && { echo "Unrecognized flag: $flag" >&2; exit 1; }; done
printf '%s\n' "$CAS_SESSION_ID" "$CAS_OPENCODE_SESSION_ID" "$@" > "$CAS_ROOT/launch"
exec /bin/sleep 30"#),
    ] {
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    env.set("PATH", format!("{}:/usr/bin:/bin", bin.display()));

    for automatic in [true, false] {
        legacy_opencode_reload(automatic).await;
    }
}

async fn legacy_opencode_reload(automatic: bool) {
    use super::super::supervisor_single_turn_tests::fixture_for;
    use cas_types::AgentStatus::Active;

    let cli = cas_mux::SupervisorCli::OpenCode;
    let (root, mut daemon) = fixture_for(cli).await;
    let (name, cas) = (daemon.app.supervisor_name().to_owned(), daemon.app.cas_dir().to_path_buf());
    daemon.app.set_factory_session(daemon.session_name.clone());
    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
        name: name.clone(),
        cwd: root.path().to_path_buf(),
        cas_root: Some(cas.clone()),
        cli,
        worker_cli: cli,
        model: Some("qwencloud/qwen3.8-max".into()),
        effort: None,
        teams: None,
        gateway_routed: false,
    });
    // The row the running supervisor's own server wrote.
    let store = crate::store::open_agent_store(&cas).unwrap();
    let own = "single-sup";
    let mut running = store.get(own).unwrap();
    running.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    store.update(&running).unwrap();
    std::fs::write(cas.join("config.toml"), "[harness.opencode]\ntransport = 'pty'\n").unwrap();
    daemon.app.mux.supervisor().unwrap().set_harness_session_id(own);
    let path = cas_mux::opencode_session_state_path(&cas, own);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Exactly the fields written by the pre-reconnect plugin on an adopted pane.
    let mut state = serde_json::json!({
        "schema_version": 1, "directory": root.path(), "cas_session_id": own,
        "opencode_session_id": "ses_after_clear", "liveness": "busy",
        "last_event_at": Utc::now().timestamp_millis(),
    });
    std::fs::write(&path, state.to_string()).unwrap();
    let request = path.with_extension("reload-request.json");
    daemon.app.mux.get_mut(&name).unwrap().feed("\x1bc┃\r\n┃ Cassy-Supervisor · OpenCode over ACP\r\n╹▀▀".as_bytes()).unwrap();
    daemon.restore_supervisor_commands().unwrap();
    // The build scan already found an update.
    daemon.supervisor_commands.auto_reload.lagging = Some("new-build".into());
    daemon.supervisor_commands.auto_reload.scanned = Some(Instant::now());
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.supervisor_commands.auto_reload.waiting.is_none() {
            daemon.advance_auto_reload();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the active turn holds the legacy upgrade");
    assert!(daemon.build_session_state().queued_reload_requires_restart);
    if !automatic {
        let owner = MessageAttribution { operator_verified: true, device_id: Some("phone".into()), ..Default::default() };
        let run = Request::Run { command: Command::ReloadCassy, confirmed: true };
        let receipt = daemon.dispatch_supervisor_command(run, "legacy".into(), owner).await.unwrap();
        assert!(matches!(receipt, DaemonMessage::SupervisorCommandReceipt { receipt } if receipt.phase == Phase::Queued && !receipt.can_reload_now));
    }
    assert!(daemon.supervisor_commands.restart.is_none());
    state["liveness"] = serde_json::json!("idle");
    std::fs::write(&path, state.to_string()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.supervisor_commands.restart.is_none() {
            if automatic { daemon.advance_auto_reload(); } else { daemon.advance_queued_command(); }
            assert!(!request.exists(), "the old plugin cannot read reconnect requests");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the first idle turn restarts the old plugin");
    tokio::time::timeout(Duration::from_secs(15), async {
        while daemon.supervisor_commands.restart.is_some() {
            let (_, events) = daemon.app.mux.poll_batch();
            for event in events { daemon.handle_mux_event(event).await; }
            daemon.advance_supervisor_restart().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the replacement supervisor starts");

    let session = daemon.app.mux.get(&name).unwrap().harness_session_id().unwrap();
    let args = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(cas.join("launch")) && text.contains("--session\nses_after_clear") { break text; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("restart uses the conversation selected after /clear");
    assert!(args.starts_with(&format!("{session}\nses_after_clear\n")));
    assert_ne!(session, own);
    let live: Vec<_> = store.list(Some(Active)).unwrap()
        .into_iter().filter(|agent| agent.name == name).map(|agent| (agent.id, agent.machine_id)).collect();
    assert_eq!(live, [(session, None)], "a named machine would refuse the new server its own row");
    daemon.app.mux.remove_pane(&name);
}
