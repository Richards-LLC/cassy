//! cas-00d5 (GH #1190 Codex, GH #1195 Claude): `shutdown_workers` marked its
//! queue row processed, then left idle workers running. The daemon applies a
//! shutdown inside a loop pass whose store-wait budget (GH #1165) is often
//! already spent. Retiring the worker's Cassy identity then failed fast with
//! "this thread's store wait budget is spent", and the shutdown bailed before
//! it signalled the pane. These tests drive the real queue row, the real
//! pending-spawn consumer and real PTY processes under that condition.
use super::test_mcp_hooks::test_hooks;
use super::super::mcp_hooks::mcp;
use super::super::imports::*;
use super::delivery::delivery_host;
use super::provisioning_tests::daemon;
use cas_store::{SpawnLifecycleState, SpawnQueueStore};

const SESSION: &str = "provision-test";
const REPLACEMENT_STARTUP: &str = "REPLACEMENT CODEX: startup reached";

/// Exercise the real daemon loop out of process: no LLM or operator launch
/// gate, and no signals installed in the test runner itself.
#[cfg(unix)]
// app-test #[test]
pub fn factory_daemon_lifetime_cleans_owned_groups_and_preserves_detach_cas_8fac1() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::{Child, Stdio};

    const NAME: &str = "ui::factory::daemon::runtime::shutdown_tests::factory_daemon_lifetime_cleans_owned_groups_and_preserves_detach_cas_8fac1";
    if let Some(root) = std::env::var_os("CAS_8FAC1_CHILD") {
        let root = std::path::PathBuf::from(root);
        let cas_dir = crate::store::init_cas_dir(&root.join("project")).unwrap();
        let mut daemon = daemon(&cas_dir);
        daemon.listener.set_nonblocking(true).unwrap();
        daemon.gui_listener.set_nonblocking(true).unwrap();
        let pty = cas_mux::Pty::spawn("owned-worker", cas_mux::PtyConfig {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "trap '' HUP TERM; sleep 300 & echo $! > \"$1\"; wait".into(),
                "fixture".into(), root.join("descendant").to_string_lossy().into_owned()],
            cwd: Some(root.clone()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        let pgid = pty.process_group_id().unwrap();
        daemon.app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
            "owned-worker", cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Claude,
        ).unwrap());
        std::fs::write(root.join("group"), pgid.to_string()).unwrap();
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
            .block_on(daemon.run()).unwrap();
        return;
    }

    struct Owned {
        child: Child,
        root: std::path::PathBuf,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            // Only the PTY group recorded by this fixture, never a name scan.
            if let Ok(group) = std::fs::read_to_string(self.root.join("group"))
                && let Ok(group) = group.parse::<i32>()
            {
                unsafe { libc::killpg(group, libc::SIGKILL); }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    fn running(pid: u32) -> bool {
        crate::bounded_process::Command::new("/bin/ps").args(["-o", "stat=", "-p", &pid.to_string()])
            .output().ok().is_some_and(|output| {
                let state = String::from_utf8_lossy(&output.stdout);
                !state.trim().is_empty() && !state.trim().starts_with('Z')
            })
    }

    struct Shared(Child);
    impl Drop for Shared {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut shared = Shared(crate::bounded_process::Command::new("/bin/sleep").arg("300").spawn().unwrap());
    let mut failures = Vec::new();
    for route in ["quit", "term", "int", "hup", "client-death", "detach"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("project")).unwrap();
        let mut command = crate::bounded_process::Command::new(std::env::current_exe().unwrap());
        command.args([NAME, "--exact", "--nocapture", "--test-threads=1"])
            .env_clear().env("HOME", root).env("PATH", "/usr/bin:/bin")
            .env("XDG_CONFIG_HOME", root.join(".config")).env("CAS_8FAC1_CHILD", root);
        let child = super::super::process::spawn_daemon_process(command,
            std::fs::File::create(root.join("daemon.log")).unwrap()).unwrap();
        let mut owned = Owned { child, root: root.into() };
        let socket = root.join("project/.cas/test.sock");
        assert!(wait_until(Duration::from_secs(20), || socket.exists() && root.join("descendant").exists()),
            "{route}: daemon startup: {}", std::fs::read_to_string(root.join("daemon.log")).unwrap());
        let mut client = UnixStream::connect(&socket).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        client.read_exact(&mut [0u8; 1]).unwrap(); // run() has accepted us and installed its lifecycle handlers.
        let group: u32 = std::fs::read_to_string(root.join("group")).unwrap().parse().unwrap();
        let descendant: u32 = std::fs::read_to_string(root.join("descendant")).unwrap().trim().parse().unwrap();
        let daemon_pid = owned.child.id();
        let listing = crate::bounded_process::Command::new("/bin/ps")
            .args(["-o", "pid,ppid,pgid,stat,command", "-p", &format!("{daemon_pid},{group},{descendant},{}", shared.0.id())])
            .stdout(Stdio::piped()).output().unwrap();
        eprintln!("{route} BEFORE\n{}", String::from_utf8_lossy(&listing.stdout));
        if unsafe { libc::getpgid(daemon_pid as i32) } != daemon_pid as i32 {
            failures.push(format!("{route}: daemon still shares its launcher's process group"));
        }
        match route {
            "quit" => client.write_all(&[0x11]).unwrap(),
            "client-death" => {},
            "detach" => {
                let mut detach = CONTROL_PREFIX.to_vec();
                detach.extend_from_slice(b"detach"); detach.push(CONTROL_SUFFIX);
                client.write_all(&detach).unwrap();
            },
            signal => unsafe { libc::kill(daemon_pid as i32, match signal {
                "term" => libc::SIGTERM, "int" => libc::SIGINT, _ => libc::SIGHUP,
            }); },
        }
        drop(client);
        let mut reattached = None;
        if route == "detach" {
            std::thread::sleep(Duration::from_millis(700));
            if owned.child.try_wait().unwrap().is_some() || !running(group) || !running(descendant) {
                failures.push("intentional detach must retain the daemon and its children".into());
            } else {
                let mut stream = UnixStream::connect(&socket).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                stream.read_exact(&mut [0u8; 1]).unwrap();
                stream.write_all(&[0x11]).unwrap();
                reattached = Some(stream);
            }
        }
        let exited = wait_until(Duration::from_secs(12), || owned.child.try_wait().unwrap().is_some());
        drop(reattached);
        let gone = wait_until(Duration::from_secs(2), || !running(group) && !running(descendant));
        if !exited || !gone {
            failures.push(format!("{route}: exited={exited}, children_gone={gone}"));
        }
        let after = crate::bounded_process::Command::new("/bin/ps")
            .args(["-o", "pid,ppid,pgid,stat,command", "-p", &format!("{daemon_pid},{group},{descendant},{}", shared.0.id())])
            .output().unwrap();
        eprintln!("{route} AFTER\n{}", String::from_utf8_lossy(&after.stdout));
        assert!(shared.0.try_wait().unwrap().is_none(), "a shared service must be unaffected");
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A watchdog can leave its 80x24 launch client connected while the operator
/// attaches from a larger terminal. The new owner must drive both the TUI and
/// the kernel PTY sizes; a later resize must also win over that old client.
#[cfg(unix)]
// app-test #[test]
pub fn detached_factory_attach_and_later_resize_use_the_owner_terminal_cas_9631() {
    use crate::factory::protocol::{DaemonMessage, FRAME_HEADER_SIZE, decode_length};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::Child;

    const NAME: &str = "ui::factory::daemon::runtime::shutdown_tests::detached_factory_attach_and_later_resize_use_the_owner_terminal_cas_9631";
    if let Some(root) = std::env::var_os("CAS_9631_CHILD") {
        let root = std::path::PathBuf::from(root);
        let cas_dir = crate::store::init_cas_dir(&root.join("project")).unwrap();
        let mut daemon = daemon(&cas_dir);
        daemon.listener.set_nonblocking(true).unwrap();
        daemon.gui_listener.set_nonblocking(true).unwrap();
        let mut groups = Vec::new();
        for (name, kind) in [
            ("test-supervisor", cas_mux::PaneKind::Supervisor),
            ("owned-worker", cas_mux::PaneKind::Worker),
        ] {
            let size_file = root.join(format!("{name}.size"));
            let pty = cas_mux::Pty::spawn(
                name,
                cas_mux::PtyConfig {
                    command: "/bin/sh".into(),
                    args: vec![
                        "-c".into(),
                        "while :; do stty size > \"$1\"; sleep 0.1; done".into(),
                        "fixture".into(),
                        size_file.to_string_lossy().into_owned(),
                    ],
                    cwd: Some(root.clone()),
                    env: vec![],
                    env_remove: vec![],
                    rows: 24,
                    cols: 80,
                },
            )
            .unwrap();
            groups.push(pty.process_group_id().unwrap());
            let pane =
                cas_mux::Pane::with_pty(name, kind.clone(), pty, 24, 80, cas_mux::SupervisorCli::Claude)
                    .unwrap();
            if kind == cas_mux::PaneKind::Worker {
                daemon.app.adopt_worker_pane_for_test(pane);
            } else {
                daemon.app.mux.add_pane(pane);
            }
        }
        std::fs::write(
            root.join("groups"),
            groups
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(daemon.run())
            .unwrap();
        return;
    }

    struct Owned {
        child: Child,
        root: std::path::PathBuf,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            if let Ok(groups) = std::fs::read_to_string(self.root.join("groups")) {
                for group in groups.lines().filter_map(|line| line.parse::<i32>().ok()) {
                    unsafe {
                        libc::killpg(group, libc::SIGKILL);
                    }
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    fn connect_tui(path: &std::path::Path) -> UnixStream {
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.read_exact(&mut [0u8; 1]).unwrap();
        stream
    }
    fn resize(stream: &mut UnixStream, cols: u16, rows: u16) {
        let mut frame = CONTROL_PREFIX.to_vec();
        frame.extend_from_slice(format!("resize;{cols};{rows}").as_bytes());
        frame.push(CONTROL_SUFFIX);
        stream.write_all(&frame).unwrap();
    }
    fn gui_size(path: &std::path::Path) -> (u16, u16) {
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut header = [0u8; FRAME_HEADER_SIZE];
        stream.read_exact(&mut header).unwrap();
        let len = decode_length(&header);
        assert!(len < 1_000_000, "bounded GUI welcome");
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).unwrap();
        match serde_json::from_slice::<DaemonMessage>(&body).unwrap() {
            DaemonMessage::Welcome { state, .. } => (state.cols, state.rows),
            other => panic!("expected GUI Welcome, got {other:?}"),
        }
    }
    fn pty_size(path: &std::path::Path) -> Option<(u16, u16)> {
        let value = std::fs::read_to_string(path).ok()?;
        let mut parts = value.split_whitespace();
        let rows = parts.next()?.parse().ok()?;
        let cols = parts.next()?.parse().ok()?;
        Some((cols, rows))
    }

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("project")).unwrap();
    let mut command = crate::bounded_process::Command::new(std::env::current_exe().unwrap());
    command
        .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .env("CAS_9631_CHILD", root);
    let child = super::super::process::spawn_daemon_process(
        command,
        std::fs::File::create(root.join("daemon.log")).unwrap(),
    )
    .unwrap();
    let mut owned = Owned {
        child,
        root: root.into(),
    };
    let tui_socket = root.join("project/.cas/test.sock");
    let gui_socket = root.join("project/.cas/gui.sock");
    assert!(
        wait_until(Duration::from_secs(20), || root.join("groups").exists()),
        "daemon startup: {}",
        std::fs::read_to_string(root.join("daemon.log")).unwrap()
    );

    // The watchdog's detached 80x24 client stays connected but stops sending input.
    let mut launch_client = connect_tui(&tui_socket);
    resize(&mut launch_client, 80, 24);
    std::thread::sleep(Duration::from_secs(INPUT_OWNER_IDLE_SECS + 1));
    let mut operator = connect_tui(&tui_socket);
    let mut layout = FactoryApp::for_test_at(root.join("project/.cas"));
    layout.add_worker_name_for_test("owned-worker");
    for (cols, rows) in [(200, 60), (120, 40)] {
        resize(&mut operator, cols, rows);
        layout.handle_resize(cols, rows).unwrap();
        let expected = ["test-supervisor", "owned-worker"].map(|name| {
            let (pane_cols, pane_rows) = layout.dashboard_pane_size(name).unwrap();
            (name, (pane_cols, pane_rows))
        });
        let panes_match = wait_until(Duration::from_secs(5), || {
            expected
                .iter()
                .all(|(name, size)| pty_size(&root.join(format!("{name}.size"))) == Some(*size))
        });
        let tui = gui_size(&gui_socket);
        assert_eq!(tui, (cols, rows), "the attaching owner's TUI size must win");
        assert!(
            panes_match,
            "PTY sizes at {cols}x{rows}: expected {expected:?}, got {:?}; daemon: {}",
            expected.map(|(name, _)| (name, pty_size(&root.join(format!("{name}.size"))))),
            std::fs::read_to_string(root.join("daemon.log")).unwrap()
        );
    }

    // A viewer's resize records its own geometry without replacing the active owner.
    resize(&mut operator, 121, 41);
    assert!(wait_until(Duration::from_secs(5), || gui_size(&gui_socket) == (121, 41)));

    // A narrow viewer needs its own compact frames while the full owner is active.
    let mut narrow_viewer = connect_tui(&tui_socket);
    resize(&mut narrow_viewer, 60, 20);
    narrow_viewer.set_nonblocking(true).unwrap();
    let mut screen = ghostty_vt::Terminal::new(20, 60).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let mut bytes = [0u8; 8192];
            match narrow_viewer.read(&mut bytes) {
                Ok(0) => panic!("narrow viewer disconnected before receiving compact frames"),
                Ok(n) => screen.feed(&bytes[..n]).unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {},
                Err(error) => panic!("narrow viewer read: {error}"),
            }
            screen.dump_viewport().unwrap().lines().next().is_some_and(|line| {
                line.trim_start().starts_with("Cassy") && line.contains("no epic")
            })
        }),
        "narrow non-owner must receive a rendered compact screen; got {:?}",
        screen.dump_viewport().unwrap()
    );
    assert_eq!(gui_size(&gui_socket), (121, 41), "viewer must preserve the owner's full layout");
    drop(narrow_viewer);

    resize(&mut launch_client, 105, 33);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(gui_size(&gui_socket), (121, 41));
    drop(operator);
    assert!(
        wait_until(Duration::from_secs(5), || gui_size(&gui_socket) == (105, 33)),
        "owner loss must use the remaining viewer's latest size"
    );

    let mut operator = connect_tui(&tui_socket);
    resize(&mut operator, 180, 50);
    assert!(wait_until(Duration::from_secs(5), || gui_size(&gui_socket) == (180, 50)));
    std::thread::sleep(Duration::from_secs(INPUT_OWNER_IDLE_SECS + 1));
    launch_client.write_all(b"x").unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || gui_size(&gui_socket) == (105, 33)),
        "typing takeover must apply the new owner's recorded terminal size"
    );
    launch_client.write_all(&[0x11]).unwrap();
    drop(operator);
    drop(launch_client);
    assert!(
        wait_until(Duration::from_secs(12), || owned
            .child
            .try_wait()
            .unwrap()
            .is_some()),
        "daemon did not stop after quit"
    );
}

// app-test #[tokio::test]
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

// app-test #[tokio::test]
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
// app-test #[tokio::test]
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
struct EmptyProcessTable;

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

fn idle_worker_pane(name: &str, harness: cas_mux::SupervisorCli) -> cas_mux::Pane {
    let pty = cas_mux::Pty::spawn(
        name,
        cas_mux::PtyConfig {
            command: "sleep".to_string(),
            args: vec!["300".to_string()],
            cwd: Some(std::env::temp_dir()),
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        },
    )
    .expect("spawn an idle worker stand-in");
    cas_mux::Pane::with_pty(name, cas_mux::PaneKind::Worker, pty, 24, 80, harness).unwrap()
}

/// Alive means the process exists and is not a zombie awaiting reaping.
fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 || !cas_runtime::process_liveness::pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
            })
            .is_some_and(|state| state != "Z" && state != "X")
    }
    #[cfg(not(target_os = "linux"))]
    {
        // macOS has no /proc. Signal 0 above probes existence; ps keeps the
        // same zombie exclusion as the Linux check and the daemon fixture.
        crate::bounded_process::Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .ok()
            .is_some_and(|output| {
                let state = String::from_utf8_lossy(&output.stdout);
                let state = state.trim();
                output.status.success() && !state.is_empty() && !state.starts_with(['Z', 'X'])
            })
    }
}

fn register_idle_worker(cas_dir: &std::path::Path, name: &str) {
    let mut agent = cas_types::Agent::new(format!("agent-{name}"), name.to_string());
    agent.role = cas_types::AgentRole::Worker;
    agent.agent_type = cas_types::AgentType::Worker;
    open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
}

/// Hold a foreign SQLite write lock for `hold`, the contention a busy factory
/// has. Returns once the lock is held.
fn hold_write_lock(cas_dir: &std::path::Path, hold: Duration) -> std::thread::JoinHandle<()> {
    let db = cas_dir.join("cas.db");
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let blocker = rusqlite::Connection::open(db).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        held_tx.send(()).unwrap();
        std::thread::sleep(hold);
        blocker.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().unwrap();
    handle
}

struct Fixture {
    _dir: tempfile::TempDir,
    daemon: FactoryDaemon,
    request_id: i64,
    pids: Vec<(String, u32)>,
}

/// Two idle, clean workers (one Claude, one Codex) and a shutdown row the
/// daemon has already dequeued: `processed_at` is set, nothing has run yet.
fn processed_but_unexecuted_shutdown() -> Fixture {
    processed_but_unexecuted_shutdown_with_dead_worker(false)
}

fn processed_but_unexecuted_shutdown_with_dead_worker(include_dead: bool) -> Fixture {
    processed_shutdown_fixture(include_dead, false, false)
}

fn processed_shutdown_fixture(include_dead: bool, finish_tasks: bool, force: bool) -> Fixture {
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

fn shutdown_row_state(cas_dir: &std::path::Path, id: i64) -> (Option<String>, Option<String>) {
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    conn.query_row(
        "SELECT spawn_state, spawn_detail FROM spawn_queue WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

// app-test #[tokio::test(flavor = "current_thread")]
pub async fn retirement_waits_for_close_outcome_and_attempts_shutdown_once_cas_bb34() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (fail, bound, before_launch) in [(false, true, true), (true, false, false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let mut daemon = daemon(&root);
        let name = "retiring-worker";
        let agents = open_agent_store(&root).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let queue = open_spawn_queue_store(&root).unwrap();
        let mut predecessor = cas_types::Agent::new(format!("agent-{name}-earlier"), name.into());
        predecessor.role = cas_types::AgentRole::Worker;
        predecessor.agent_type = cas_types::AgentType::Worker;
        predecessor.factory_session = Some(SESSION.into());
        predecessor.registered_at = chrono::Utc::now() - chrono::Duration::days(121);
        agents.register(&predecessor).unwrap();
        let mut earlier = cas_types::Task::new("cas-earlier".into(), "Earlier delivery".into());
        earlier.assignee = Some(name.into());
        earlier.status = cas_types::TaskStatus::Closed;
        earlier.closed_at = Some(chrono::Utc::now() - chrono::Duration::days(120));
        tasks.add(&earlier).unwrap();
        let mut exited = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
        exited.set_harness_session_id(&predecessor.id);
        exited.mark_exited(None);
        daemon.app.mux.add_pane(exited);
        let mut task = cas_types::Task::new("cas-retiring".into(), "Merged delivery".into());
        task.assignee = Some(name.into());
        task.created_at = chrono::Utc::now() - chrono::Duration::days(1);
        tasks.add(&task).unwrap();
        let spawn_id = queue
            .enqueue_spawn(1, &[name.to_string()], true, None, Some(SESSION), Some(task.id.as_str()))
            .unwrap();
        assert_eq!(queue.poll(SESSION, 1).unwrap()[0].id, spawn_id);
        daemon.spawn_task = Some((
            name.into(), Some(spawn_id), None, Some(task.id.clone()), tokio::spawn(std::future::pending()),
        ));
        crate::worker_lifecycle::retire_after_delivery(&root, &earlier.id).unwrap();
        let stale = queue.peek(10).unwrap();
        assert_eq!(stale.len(), 1, "the still-active predecessor retires for its own delivery");
        if before_launch {
            consume_queued_shutdowns(&mut daemon).await;
        }
        assert!(
            !daemon.cancelled_spawns.contains(name),
            "the predecessor's exited pane let its retirement cancel the successor's launch"
        );

        daemon.spawn_task = None;
        daemon.app.mux.remove_worker(name).unwrap();
        register_idle_worker(&root, name);
        let mut worker = agents.get(&format!("agent-{name}")).unwrap();
        worker.factory_session = Some(SESSION.into());
        agents.update(&worker).unwrap();
        let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
        pane.set_harness_session_id(&worker.id);
        let pid = pane.process_group_id().unwrap();
        daemon.app.adopt_worker_pane_for_test(pane);
        consume_queued_shutdowns(&mut daemon).await;
        assert!(
            daemon.app.worker_names().contains(&name.to_string()) && alive(pid),
            "the predecessor's retirement stopped the successor that reused its name"
        );
        assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(name));

        let mut legacy = earlier.clone();
        legacy.id = "cas-legacy".into();
        legacy.created_at = worker.registered_at - chrono::Duration::days(120);
        legacy.closed_at = None;
        tasks.add(&legacy).unwrap();
        tasks.append_note(&legacy.id, "A later note on the earlier delivery").unwrap();
        crate::worker_lifecycle::retire_after_delivery(&root, &legacy.id).unwrap();
        crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
        crate::worker_lifecycle::ensure_assignment(tasks.as_ref(), &worker, &task).unwrap();
        task.status = cas_types::TaskStatus::InProgress;
        tasks.update(&task).unwrap();
        if bound {
            crate::worker_lifecycle::bind_task(&root, &worker.id, &task.id).unwrap();
        }
        crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
        assert!(queue.peek(10).unwrap().is_empty(), "an earlier worker's task retired this one");

        let mut worker = agents.get(&worker.id).unwrap();
        if fail {
            worker.metadata.insert("worker_retired_task".into(), "cas-retiring".into());
            agents.update(&worker).unwrap();
        }
        task.status = cas_types::TaskStatus::Closed;
        tasks.update(&task).unwrap();
        tasks.update(&task).unwrap();
        let close = test_hooks().shutdown_guards(
            &root, [worker.id.as_str()],
        ).unwrap();
        fs2::FileExt::lock_shared(&close[0]).unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();

        crate::worker_lifecycle::retire_after_delivery(&root, &task.id).unwrap();
        for _ in 0..3 {
            crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
            daemon.enqueue_spawn_requests().unwrap();
            daemon.process_pending_spawns().await;
        }
        assert!(queue.peek(10).unwrap().is_empty());
        assert!(prompts.peek_all(10).unwrap().is_empty());
        assert!(alive(pid));

        tasks.append_note(&task.id, "CLOSE_OUTCOME: continuation=retirement-test").unwrap();
        drop(close);
        crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
        let requests = queue.peek(10).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].action, cas_store::SpawnAction::Shutdown);
        assert_eq!(requests[0].worker_names, vec![name.to_string()]);
        let request_id = requests[0].id;
        let deadline = Instant::now() + Duration::from_secs(10);
        while daemon.pending_spawns.is_empty() {
            daemon.enqueue_spawn_requests().unwrap();
            assert!(Instant::now() < deadline, "retirement request was not dequeued");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut lost = agents.get(&worker.id).unwrap();
        lost.metadata.remove("worker_retirement_request");
        agents.update(&lost).unwrap();
        crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
        assert!(queue.peek(10).unwrap().is_empty());
        assert_eq!(
            agents.get(&worker.id).unwrap().metadata.get("worker_retirement_request"),
            Some(&request_id.to_string()),
        );

        if fail {
            std::fs::rename(root.join("worker-close-locks"), root.join("saved-close-locks")).unwrap();
            std::fs::write(root.join("worker-close-locks"), b"injected shutdown failure").unwrap();
        }
        daemon.process_pending_spawns().await;
        if fail {
            std::fs::remove_file(root.join("worker-close-locks")).unwrap();
            std::fs::rename(root.join("saved-close-locks"), root.join("worker-close-locks")).unwrap();
        }
        for _ in 0..3 {
            crate::worker_lifecycle::reconcile(&root, SESSION).unwrap();
            daemon.enqueue_spawn_requests().unwrap();
            daemon.process_pending_spawns().await;
        }
        let expected = if fail { SpawnLifecycleState::Failed } else { SpawnLifecycleState::Stopped };
        assert_eq!(shutdown_row_state(&root, request_id).0.as_deref(), Some(expected.as_str()));
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let attempts: i64 = conn.query_row(
            "SELECT COUNT(*) FROM spawn_queue WHERE action = 'shutdown' AND id != ?1",
            [stale[0].id],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(attempts, 1);
        assert_eq!(prompts.peek_all(10).unwrap().len(), usize::from(fail));
        if fail {
            assert!(alive(pid));
            daemon.app.shutdown_worker(name, false).await.unwrap();
        }
        assert!(wait_until(Duration::from_secs(5), || !alive(pid)));
        let closed = tasks.get(&task.id).unwrap();
        assert_eq!(closed.status, cas_types::TaskStatus::Closed);
        assert!(closed.closed_at.is_some_and(|at| at >= worker.registered_at));
    }
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    done()
}

/// The incident: idle, clean Claude and Codex workers, a processed shutdown
/// row, a pass whose store budget is spent, and brief write contention.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn processed_shutdown_stops_idle_claude_and_codex_workers_under_a_spent_budget_cas_00d5() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let Fixture {
        _dir,
        mut daemon,
        request_id,
        pids,
    } = processed_shutdown_fixture(false, true, false);
    let cas_dir = daemon.app.cas_dir().to_path_buf();

    let lock = hold_write_lock(&cas_dir, Duration::from_millis(300));
    {
        let _spent = cas_store::wait_budget::bound_waits_until(Instant::now());
        daemon.process_pending_spawns().await;
    }
    lock.join().unwrap();
    for _ in 1..pids.len() { daemon.process_pending_spawns().await; }

    for (name, pid) in &pids {
        assert!(
            wait_until(Duration::from_secs(5), || !alive(*pid)),
            "{name} (pid {pid}) must stop"
        );
        assert!(
            !daemon.app.worker_names().contains(name),
            "{name} is no longer tracked"
        );
        let agent = open_agent_store(&cas_dir)
            .unwrap()
            .get(&format!("agent-{name}"))
            .unwrap();
        assert_eq!(
            agent.status,
            cas_types::AgentStatus::Shutdown,
            "{name} unregistered"
        );
    }
    let (state, detail) = shutdown_row_state(&cas_dir, request_id);
    assert_eq!(
        state.as_deref(),
        Some(SpawnLifecycleState::Stopped.as_str()),
        "the processed row reaches a terminal state: {detail:?}"
    );
}

// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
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
        task_id: Some(task.id.clone()), launched_wall: std::time::SystemTime::now(),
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
// app-test #[tokio::test(flavor = "current_thread")]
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
        let close = test_hooks().shutdown_guards(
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
// app-test #[tokio::test(flavor = "current_thread")]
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
        task_id: None, launched_wall: std::time::SystemTime::now(),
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
// app-test #[tokio::test(flavor = "current_thread")]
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

fn register_supervisor(cas_dir: &std::path::Path) -> String {
    let mut agent = cas_types::Agent::new("agent-test-supervisor".into(), "test-supervisor".into());
    agent.role = cas_types::AgentRole::Supervisor;
    open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
    agent.id
}

/// cas-b06f (spec-6194 P2.6, GH #197): a shutdown the supervisor asked for is
/// not N deaths. Two workers stopped on request yield one recorded outcome
/// naming each worker and the task it released, and no Critical `worker_died`
/// relay. The held task is still released, as GH #197 requires.
// app-test #[tokio::test(flavor = "current_thread")]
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
    // cas-3e412: the outcome is recorded on the request row (and the spawn
    // audit), not sent to the supervisor who asked for it.
    assert!(wait_until(Duration::from_secs(10), || shutdown_row_state(&cas_dir, request_id).1.is_some()));
    let detail = shutdown_row_state(&cas_dir, request_id).1.unwrap();
    for (name, _) in &pids {
        assert!(detail.contains(name.as_str()), "{name} is listed: {detail}");
    }
    assert!(detail.contains("cas-held1"), "the released task is listed: {detail}");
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
// app-test #[tokio::test(flavor = "current_thread")]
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
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn long_transcript_recycle_timeout_quotes_only_replacement_cas_c1a2() {
    if !run_hermetic_recycle_child(
        "long_transcript_recycle_timeout_quotes_only_replacement_cas_c1a2",
    ) {
        long_transcript_recycle(false, cas_mux::SupervisorCli::Codex).await;
    }
}

/// The old output must also be gone when the replacement registers normally.
/// This is the successful control for the deliberately unregistered child.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn long_transcript_recycle_registers_fresh_session_cas_c1a2() {
    if !run_hermetic_recycle_child("long_transcript_recycle_registers_fresh_session_cas_c1a2") {
        long_transcript_recycle(true, cas_mux::SupervisorCli::Codex).await;
    }
}

// app-test #[tokio::test(flavor = "current_thread")]
pub async fn claude_no_worktree_recycle_preserves_two_lanes_and_recipe_cas_08e6() {
    if !run_hermetic_recycle_child("claude_no_worktree_recycle_preserves_two_lanes_and_recipe_cas_08e6") {
        long_transcript_recycle(true, cas_mux::SupervisorCli::Claude).await;
    }
}

/// Block the store worker until the real recycle has queued the replacement's
/// brief, reproducing cleanup that loses a race with an unregistered successor.
// app-test #[tokio::test(flavor = "current_thread")]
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
    // cas-c71e: selection runs while the old registration is Shutdown and
    // the new same-name pane exists, but has not registered yet.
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

/// A dead-worker recovery request must not stop a same-name successor that
/// has a live pane but has not registered its new identity yet.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn dead_recycle_refuses_unregistered_live_replacement_cas_35f6() {
    const TEST: &str = "dead_recycle_refuses_unregistered_live_replacement_cas_35f6";
    if run_hermetic_recycle_child(TEST) { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let account = env.home().join(".codex");
    std::fs::create_dir(&account).unwrap();
    std::fs::write(account.join("auth.json"), "{}").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(dir.path()).unwrap();
    let name = "replacement-before-register";
    let mut daemon = daemon(&cas);
    daemon.app.set_factory_session_name_for_test(SESSION);
    register_idle_worker(&cas, name);
    let agents = open_agent_store(&cas).unwrap();
    let mut old = agents.get(&format!("agent-{name}")).unwrap();
    old.factory_session = Some(SESSION.into());
    old.status = cas_types::AgentStatus::Shutdown;
    old.pid = Some(i32::MAX as u32);
    old.metadata.insert("worker_cli".into(), "codex".into());
    old.metadata.insert("worker_model".into(), "gpt-6.1-sol".into());
    agents.update(&old).unwrap();
    let tasks = crate::store::open_task_store_local(&cas).unwrap();
    let mut task = cas_types::Task::new("cas-live-replacement".into(), "Keep replacement's work".into());
    task.assignee = Some(name.into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let core = test_hooks().core(cas.clone());
    let service = core.service();
    service.factory_request(rmcp::handler::server::wrapper::Parameters(
        serde_json::from_value(serde_json::json!({"action":"recycle_worker", "target":name})).unwrap()))
        .await.unwrap();
    let request = open_spawn_queue_store(&cas).unwrap().peek(10).unwrap().remove(0).id;
    // The successor is running before the queued dead-path recycle is applied.
    let pane = idle_worker_pane(name, cas_mux::SupervisorCli::Codex);
    let pid = pane.process_group_id().unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    daemon.enqueue_spawn_requests().unwrap();
    daemon.process_pending_spawns().await;
    let same_pane = daemon.app.mux.pane_process_group_id(name) == Some(pid) && alive(pid);
    if daemon.app.mux.get(name).is_some() { daemon.app.mux.kill_worker(name, true).await.unwrap(); }
    assert!(same_pane, "dead-path recycle stopped an unregistered live replacement");
    assert_eq!(shutdown_row_state(&cas, request).0.as_deref(), Some("failed"));
    assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(name));
}

/// cas-35f6: both supervisor recovery routes keep the dead worker's checkout.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn same_name_spawn_recovers_dead_pane_cas_35f6() {
    if !run_hermetic_recycle_child("same_name_spawn_recovers_dead_pane_cas_35f6") {
        recover_worker(false, Some(cas_types::AgentStatus::Stale), "own").await;
    }
}

// app-test #[tokio::test(flavor = "current_thread")]
pub async fn recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6() {
    if let Some(root) = std::env::var_os("CAS_63ED_BUILD") {
        use std::io::Read;
        let root = std::path::PathBuf::from(root);
        let worker = std::path::PathBuf::from(std::env::var_os("CAS_63ED_WORKTREE").unwrap());
        let run = std::env::var("CAS_63ED_RUN").unwrap();
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set_current_dir(&worker);
        // Simulate a compiler still draining after a stop request.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN); }
        crate::factory_worker_runs::bind(&root, &run, std::process::id()).unwrap();
        let lease = crate::factory_target_cache::owner::acquire(&root, &worker).unwrap().unwrap();
        std::fs::write(root.join("build-ready"), std::process::id().to_string()).unwrap();
        let mut release = [0_u8];
        std::io::stdin().read_exact(&mut release).unwrap();
        assert_eq!(release, [1]);
        drop(lease);
        crate::factory_worker_runs::finish(&root, &run, 0, chrono::Utc::now()).unwrap();
        return;
    }
    if !run_hermetic_recycle_child("recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6") {
        for status in [cas_types::AgentStatus::Stale, cas_types::AgentStatus::Shutdown] {
            for ownership in ["own", "own-stuck", "foreign-session", "unregistered", "completed"] {
                recover_worker(true, Some(status), ownership).await;
            }
        }
    }
}

/// GH #2185: a live, idle worker whose clean worktree holds only local commits is
/// recycled, and the replacement runs on the same branch and HEAD.
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn recycle_keeps_a_live_workers_local_commits_gh_2185() {
    if !run_hermetic_recycle_child("recycle_keeps_a_live_workers_local_commits_gh_2185") {
        recover_worker(true, None, "lost-package-run").await;
    }
}

/// Recover a worker holding a local-only commit: by recycle or same-name spawn when
/// it died with `death`, or by recycle while it is still alive (`None`). `ownership`
/// names who holds a build in its worktree, or `none` for no build.
async fn recover_worker(recycle: bool, death: Option<cas_types::AgentStatus>, ownership: &str) {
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
            .args(["--exact", "ui::factory::daemon::runtime::shutdown_tests::recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6", "--test-threads=1"])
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
        // cas-59af: replay the queue runner's low-disk condition regardless of
        // the filesystem hosting this fixture.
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
fn run_hermetic_recycle_child(test_name: &str) -> bool {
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
        .arg(format!(
            "ui::factory::daemon::runtime::shutdown_tests::{test_name}"
        ))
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
    crate::test_child::assert_passed(&stdout, &format!("ui::factory::daemon::runtime::shutdown_tests::{test_name}"));
    true
}

/// cas-b492: `factory action=restart_supervisor` replaces only the supervisor
/// pane, through the real request file, exit event and PTYs. The worker keeps its
/// process, row and lease across either requested restart or native exit (cas-382b).
// app-test #[tokio::test(flavor = "current_thread")]
pub async fn supervisor_exit_and_restart_keep_live_worker_ownership_cas_382b() {
    const TEST: &str = "supervisor_exit_and_restart_keep_live_worker_ownership_cas_382b";
    if run_hermetic_recycle_child(TEST) {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    let mut daemon = daemon(&cas_dir);
    let supervisor = daemon.app.supervisor_name().to_string();
    let launch = cas_mux::SupervisorLaunch {
        name: supervisor.clone(),
        cwd: dir.path().to_path_buf(),
        cas_root: Some(cas_dir.clone()),
        cli: cas_mux::SupervisorCli::Claude,
        worker_cli: cas_mux::SupervisorCli::Claude,
        model: None,
        effort: None,
        teams: Some(cas_mux::TeamsSpawnConfig {
            team_name: SESSION.into(),
            agent_id: format!("supervisor@{SESSION}"),
            agent_name: "supervisor".into(),
            agent_color: "green".into(),
            agent_type: "team-lead".into(),
            parent_session_id: None,
            lead_session_id: Some("first-lead".into()),
            settings_path: None,
        }),
    };
    daemon.app.mux.set_supervisor_launch(launch.clone());
    assert!(daemon.app.mux.restart_supervisor(&[], None).unwrap().is_none());
    let first_pid = daemon.app.mux.pane_process_group_id(&supervisor).unwrap();
    let team = super::teams::TeamsManager::new(SESSION);
    team.init_team_config(&[], dir.path(), &HashMap::new(), "first-lead").unwrap();
    let team_config = team.teams_dir().join("config.json");
    daemon.teams = Some(team);

    let worker = "kept-worker";
    let metadata = crate::factory::session::create_metadata(
        SESSION, std::process::id(), &supervisor, &[worker.into()], None, dir.path().to_str(), None,
    );
    daemon.session_manager.save_daemon_metadata(metadata, &cas_dir).unwrap();
    register_idle_worker(&cas_dir, worker);
    let agents = open_agent_store(&cas_dir).unwrap();
    let mut registration = agents.get(&format!("agent-{worker}")).unwrap();
    registration.factory_session = Some(SESSION.into());
    agents.update(&registration).unwrap();
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let mut task = cas_types::Task::new("cas-kept".into(), "Survives the restart".into());
    task.assignee = Some(worker.into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, &registration.id, 1800, None).unwrap();
    let writes = dir.path().join("writes");
    let pty = cas_mux::Pty::spawn(worker, cas_mux::PtyConfig {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "printf 'before\\n' > \"$1\"; read -r row; printf '%s\\n' \"$row\" >> \"$1\"; exec /bin/sleep 300".into(),
            worker.into(), writes.display().to_string()],
        cwd: Some(dir.path().to_path_buf()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    let pane = cas_mux::Pane::with_pty(worker, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex).unwrap();
    let worker_pid = pane.process_group_id().unwrap();
    daemon.app.adopt_worker_pane_for_test(pane);
    assert!(wait_until(Duration::from_secs(5), || std::fs::read_to_string(&writes).is_ok_and(|rows| rows == "before\n")));
    let register_supervisor = |id: &str| {
        let mut row = cas_types::Agent::new(id.into(), supervisor.clone());
        row.role = cas_types::AgentRole::Supervisor;
        row.factory_session = Some(SESSION.into());
        row.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        agents.register(&row).unwrap();
        agents.get(id).unwrap()
    };
    register_supervisor("supervisor-before");

    // A restart that cannot relaunch leaves the supervisor running.
    daemon.app.mux.set_supervisor_launch(cas_mux::SupervisorLaunch {
        cwd: dir.path().join("gone"),
        ..launch.clone()
    });
    crate::factory_daemon_health::request_supervisor_restart(&cas_dir, SESSION, "supervisor-before").unwrap();
    daemon.take_supervisor_restart_request();
    daemon.advance_supervisor_restart().await;
    assert_eq!(daemon.app.mux.pane_process_group_id(&supervisor), Some(first_pid));
    assert!(alive(first_pid), "a refused restart must not stop the supervisor");
    daemon.app.mux.set_supervisor_launch(launch);

    let exit_on_input = cas_dir.join("exit-on-input");
    std::fs::File::create(&exit_on_input).unwrap();
    crate::factory_daemon_health::request_supervisor_restart(&cas_dir, SESSION, "supervisor-before").unwrap();
    daemon.take_supervisor_restart_request();
    let deadline = Instant::now() + Duration::from_secs(15);
    while daemon.app.mux.pane_process_group_id(&supervisor) == Some(first_pid) {
        assert!(Instant::now() < deadline, "the supervisor pane was never replaced");
        let (_, events) = daemon.app.mux.poll_batch();
        for event in events {
            daemon.handle_mux_event(event).await;
        }
        daemon.advance_supervisor_restart().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let second_pid = daemon.app.mux.pane_process_group_id(&supervisor).unwrap();
    assert!(wait_until(Duration::from_secs(5), || !alive(first_pid)), "the old supervisor is gone");
    assert!(alive(second_pid), "the replacement is running");
    assert!(alive(worker_pid), "the worker's process survives the restart");
    assert_eq!(daemon.app.mux.pane_process_group_id(worker), Some(worker_pid), "same worker pane");
    assert!(!daemon.shutdown.load(Ordering::Relaxed), "a requested restart is no shutdown");
    // Claude's --session-id cannot reuse a session, and it ignores its inbox
    // unless the team config names the session it launched with.
    let lead = daemon.app.mux.get(&supervisor).unwrap().harness_session_id().unwrap();
    assert_ne!(lead, "first-lead");
    let team_config: serde_json::Value = serde_json::from_slice(&std::fs::read(&team_config).unwrap()).unwrap();
    assert_eq!(team_config["leadSessionId"], lead.as_str());
    let prompts = open_prompt_queue_store(&cas_dir).unwrap();
    assert!(
        wait_until(Duration::from_secs(15), || prompts.peek_all(50).unwrap().iter().any(|row| {
            row.target == supervisor && row.factory_session.as_deref() == Some(SESSION)
        })),
        "the new session is told its workers are still running"
    );

    // The successor's registration retires its predecessor, not the fleet.
    register_supervisor("supervisor-after");
    assert_eq!(agents.get("supervisor-before").unwrap().status, cas_types::AgentStatus::Shutdown);
    let kept = agents.get(&registration.id).unwrap();
    assert_eq!(kept.status, registration.status);
    assert_eq!(kept.factory_session.as_deref(), Some(SESSION));
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, registration.id);
    assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(worker));

    crate::supervisor_continuity::record_end(&cas_dir, "supervisor-after", Some("prompt_input_exit")).unwrap();
    agents.unregister("supervisor-after").unwrap();
    daemon.app.mux.send_input_to(&supervisor, b"exit\r").await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !daemon.app.mux.supervisor().unwrap().has_exited() {
        assert!(Instant::now() < deadline, "the native supervisor did not exit");
        let (_, events) = daemon.app.mux.poll_batch();
        for event in events {
            daemon.handle_mux_event(event).await;
        }
        daemon.advance_supervisor_restart().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!daemon.shutdown.load(Ordering::Relaxed));
    assert_eq!(daemon.app.mux.supervisor().unwrap().exit_code(), Some(0));
    assert!(alive(worker_pid));
    assert!(crate::factory_session_scope::foreign_owner_of_worker(
        Some(&cas_dir), &agents.list(None).unwrap(), Some("another-factory"), worker, chrono::Utc::now(),
    ).is_some());
    daemon.app.mux.send_input_to(worker, b"after\r").await.unwrap();
    assert!(wait_until(Duration::from_secs(5), || std::fs::read_to_string(&writes).is_ok_and(|rows| rows == "before\nafter\n")));

    std::fs::remove_file(exit_on_input).unwrap();
    daemon.listener.set_nonblocking(true).unwrap();
    let mut client = UnixStream::connect(cas_dir.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    client.write_all(b"\x1b]777;recover-supervisor\x07").unwrap();
    daemon.process_client_input().await.unwrap();
    daemon.advance_supervisor_restart().await;
    let successor_pid = daemon.app.mux.pane_process_group_id(&supervisor).unwrap();
    assert_ne!(successor_pid, second_pid);
    assert!(alive(successor_pid));
    let successor = register_supervisor("supervisor-reattached");
    crate::supervisor_continuity::resume(&cas_dir, &successor).unwrap();
    let handoffs = cas_store::SqliteAgentStore::open(&cas_dir).unwrap().supervisor_handoffs_claimed_by(&successor).unwrap();
    let fresh = handoffs.iter().find(|handoff| handoff.agent_id == "supervisor-after").unwrap();
    assert_eq!(fresh.reason, "prompt_input_exit");
    assert!(fresh.workers.iter().any(|row| row["id"] == registration.id));
    assert!(fresh.tasks.iter().any(|row| row["id"] == task.id));
    assert_eq!(daemon.app.mux.pane_process_group_id(worker), Some(worker_pid));
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, registration.id);
    let owned = tasks.get(&task.id).unwrap();
    assert_eq!(owned.status, cas_types::TaskStatus::InProgress);
    assert_eq!(owned.assignee.as_deref(), Some(worker));
    daemon.app.mux.kill_all();
}

/// Reproduce the lane environment inside the capped test runner: no login
/// profile, local bin directory, inherited CAS identity, or installed harness.
// app-test #[test]
pub fn shutdown_module_and_env_policy_pass_without_local_harnesses_cas_c1a2() {
    if std::env::var_os("CAS_C1A2_CLEAN_SUITE").is_some() {
        return; // The child runs this same module; do not recursively spawn it.
    }
    let home = tempfile::tempdir().unwrap();
    for filter in [
        "ui::factory::daemon::runtime::shutdown_tests::",
        "test_support::lib_test_process_env_mutation_is_isolated",
    ] {
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .env("PATH", "/usr/bin:/bin")
            .env("CAS_C1A2_CLEAN_SUITE", "1")
            .arg(filter)
            .arg("--test-threads=1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "scrubbed {filter}:\n{stdout}\n{stderr}"
        );
        let summary = stdout
            .lines()
            .find(|line| line.starts_with("test result:"))
            .unwrap();
        assert!(
            !summary.contains(" 0 passed;"),
            "no tests executed: {summary}"
        );
        eprintln!("scrubbed {filter}: {summary}");
    }
}

async fn consume_queued_shutdowns(daemon: &mut FactoryDaemon) -> Vec<i64> {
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

async fn long_transcript_recycle(register_replacement: bool, cli: cas_mux::SupervisorCli) {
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
    // cas-83b8: the checkpoint the old worker left for its replacement.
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
            // cas-83b8: the replacement's launch prompt already names the task it
            // holds and its checkpoint, so it resumes without a supervisor message.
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
            let path = mcp().worker_transcript_path_for_agent(&cas_dir, &replacement).unwrap();
            assert_eq!(test_hooks().worker_context_usage(&cas_dir, &replacement, &path), None);
            // Valid current-session usage can precede CAS registration.
            write_usage(427372);
            let current_at: std::time::SystemTime = (boundary + (replacement.registered_at - boundary) / 2).into();
            std::fs::File::open(&rollout).unwrap().set_modified(current_at).unwrap();
            assert_eq!(test_hooks().worker_context_usage(&cas_dir, &replacement, &path).unwrap().input_tokens, 427372);
            write_usage(28000);
            assert_eq!(test_hooks().worker_context_usage(&cas_dir, &replacement, &path).unwrap().input_tokens, 28000);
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

/// The same stop operation backs shutdown and same-name replacement. Both must
/// drop regenerable scratch output while preserving the checkout and its proof.
// app-test #[tokio::test]
pub async fn shutdown_and_replacement_reclaim_scratch_target_cas_2e6e() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    use cas_types::TaskStatus::{AwaitingMerge, Closed, InProgress};
    for (index, (replacement, status, unpushed, reclaimed)) in [
        (false, Closed, false, true),
        (true, Closed, false, true),
        (true, AwaitingMerge, false, true),
        (false, InProgress, false, false),
        (true, InProgress, false, false),
        (true, AwaitingMerge, true, false),
        (false, Closed, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let repo = env.home().join(format!("case-{index}"));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        std::fs::write(repo.join("source"), "keep source").unwrap();
        git(&["add", "source"]);
        git(&["commit", "-qm", "fixture"]);
        let remote = env.home().join(format!("origin-{index}.git"));
        git(&["init", "--bare", "-q", remote.to_str().unwrap()]);
        git(&["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&["push", "-q", "origin", "HEAD"]);
        let cas = crate::store::init_cas_dir(&repo).unwrap();
        let scratch = env.home().join("scratch");
        std::fs::write(
            cas.join("config.toml"),
            format!(
                "[factory]\nscratch_root = {:?}\nartifacts_root = {:?}\n",
                scratch.display().to_string(),
                env.home().join("artifacts").display().to_string()
            ),
        )
        .unwrap();
        let name = "retiring-worker";
        let worker = cas.join("worktrees").join(name);
        std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
        git(&[
            "worktree",
            "add",
            "-qb",
            "factory/retiring-worker",
            worker.to_str().unwrap(),
        ]);
        drop(
            crate::factory_target_cache::owner::acquire(&cas, &worker)
                .unwrap()
                .unwrap(),
        );
        let target = crate::factory_scratch::worker_target_dir(&worker);
        std::fs::create_dir_all(target.join("debug")).unwrap();
        std::fs::write(target.join("debug/output"), "regenerable").unwrap();
        let proof = b"proof survives";
        std::fs::write(target.join("worker-check.log"), proof).unwrap();
        register_idle_worker(&cas, name);
        let agents = open_agent_store(&cas).unwrap();
        let mut agent = agents.get(&format!("agent-{name}")).unwrap();
        agent
            .metadata
            .insert("clone_path".into(), worker.display().to_string());
        agents.update(&agent).unwrap();
        let mut task = cas_types::Task::new("cas-retiring".into(), "Delivered task".into());
        task.assignee = Some(name.into());
        task.status = status;
        crate::store::open_task_store(&cas).unwrap().add(&task).unwrap();
        if unpushed {
            git(&[
                "-C",
                worker.to_str().unwrap(),
                "commit",
                "--allow-empty",
                "-qm",
                "unpublished",
            ]);
        }
        let mut runtime = daemon(&cas);
        runtime
            .app
            .adopt_worker_pane_for_test(idle_worker_pane(name, cas_mux::SupervisorCli::Codex));
        if replacement {
            runtime.app.shutdown_worker_for_recycle(name).await.unwrap();
        } else {
            runtime.app.shutdown_worker(name, false).await.unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while runtime.app.worker_worktree_cleanups_pending() {
            runtime.app.poll_worker_worktree_cleanups();
            assert!(Instant::now() < deadline, "target cleanup did not finish");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert_eq!(
            !target.exists(),
            reclaimed,
            "replacement={replacement}, status={status}, unpushed={unpushed}: {}",
            target.display()
        );
        assert_eq!(
            std::fs::read_to_string(worker.join("source")).unwrap(),
            "keep source"
        );
        if !reclaimed {
            assert_eq!(
                std::fs::read(target.join("worker-check.log")).unwrap(),
                proof
            );
            continue;
        }
        // pin: retirement preserves capped runner proof-log bytes under its durable artifact basename.
        assert!(
            walkdir::WalkDir::new(env.home().join("artifacts"))
                .into_iter()
                .flatten()
                .any(|entry| {
                    // pin: retirement must preserve the capped runner proof log by its artifact basename.
                    entry.file_name() == "worker-check.log"
                        && std::fs::read(entry.path()).unwrap() == proof
                }),
            "proof must be durable before scratch is removed"
        );
    }
}
