//! cas-00d5 (GH #1190 Codex, GH #1195 Claude): `shutdown_workers` marked its
//! queue row processed, then left idle workers running. The daemon applies a
//! shutdown inside a loop pass whose store-wait budget (GH #1165) is often
//! already spent. Retiring the worker's Cassy identity then failed fast with
//! "this thread's store wait budget is spent", and the shutdown bailed before
//! it signalled the pane. These tests drive the real queue row, the real
//! pending-spawn consumer and real PTY processes under that condition.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/shutdown_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::shutdown_tests::*;
use cas_store::SpawnLifecycleState;
use crate::store::{open_agent_store, open_prompt_queue_store, open_spawn_queue_store};
use crate::ui::factory::app::FactoryApp;
use crate::ui::factory::daemon::{CONTROL_PREFIX, CONTROL_SUFFIX, INPUT_OWNER_IDLE_SECS};
use crate::ui::factory::daemon::runtime::provisioning_tests::daemon;
use crate::ui::factory::daemon::runtime::shutdown_tests::fixtures::{alive, hold_write_lock, idle_worker_pane, register_idle_worker};
use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Exercise the real daemon loop out of process: no LLM or operator launch
/// gate, and no signals installed in the test runner itself.
#[cfg(unix)]
#[test]
fn factory_daemon_lifetime_cleans_owned_groups_and_preserves_detach_cas_8fac1() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::{Child, Stdio};

    const NAME: &str = "factory_app_tests::shutdown::factory_daemon_lifetime_cleans_owned_groups_and_preserves_detach_cas_8fac1";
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
        let child = crate::ui::factory::daemon::process::spawn_daemon_process(command,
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
#[test]
fn detached_factory_attach_and_later_resize_use_the_owner_terminal_cas_9631() {
    use cas_delivery::factory_wire::protocol::{DaemonMessage, FRAME_HEADER_SIZE, decode_length};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::Child;

    const NAME: &str = "factory_app_tests::shutdown::detached_factory_attach_and_later_resize_use_the_owner_terminal_cas_9631";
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
    let child = crate::ui::factory::daemon::process::spawn_daemon_process(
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

#[tokio::test(flavor = "current_thread")]
async fn retirement_waits_for_close_outcome_and_attempts_shutdown_once_cas_bb34() {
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
        let close = cas_recovery::close_guards::shutdown_guards(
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

/// The incident: idle, clean Claude and Codex workers, a processed shutdown
/// row, a pass whose store budget is spent, and brief write contention.
#[tokio::test(flavor = "current_thread")]
async fn processed_shutdown_stops_idle_claude_and_codex_workers_under_a_spent_budget_cas_00d5() {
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

/// The old output must also be gone when the replacement registers normally.
/// This is the successful control for the deliberately unregistered child.
#[tokio::test(flavor = "current_thread")]
async fn long_transcript_recycle_registers_fresh_session_cas_c1a2() {
    if !run_hermetic_recycle_child("factory_app_tests::shutdown::long_transcript_recycle_registers_fresh_session_cas_c1a2") {
        long_transcript_recycle(true, cas_mux::SupervisorCli::Codex).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn claude_no_worktree_recycle_preserves_two_lanes_and_recipe_cas_08e6() {
    if !run_hermetic_recycle_child("factory_app_tests::shutdown::claude_no_worktree_recycle_preserves_two_lanes_and_recipe_cas_08e6") {
        long_transcript_recycle(true, cas_mux::SupervisorCli::Claude).await;
    }
}

/// A dead-worker recovery request must not stop a same-name successor that
/// has a live pane but has not registered its new identity yet.
#[tokio::test(flavor = "current_thread")]
async fn dead_recycle_refuses_unregistered_live_replacement_cas_35f6() {
    const TEST: &str = "factory_app_tests::shutdown::dead_recycle_refuses_unregistered_live_replacement_cas_35f6";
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

#[tokio::test(flavor = "current_thread")]
async fn recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6() {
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
    if !run_hermetic_recycle_child("factory_app_tests::shutdown::recycle_recovers_dead_worker_with_unpushed_commits_cas_35f6") {
        for status in [cas_types::AgentStatus::Stale, cas_types::AgentStatus::Shutdown] {
            for ownership in ["own", "own-stuck", "foreign-session", "unregistered", "completed"] {
                recover_worker(true, Some(status), ownership).await;
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn recycle_keeps_a_live_workers_local_commits_gh_2185() {
    if !run_hermetic_recycle_child("factory_app_tests::shutdown::recycle_keeps_a_live_workers_local_commits_gh_2185") {
        recover_worker(true, None, "lost-package-run").await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn supervisor_exit_and_restart_keep_live_worker_ownership_cas_382b() {
    const TEST: &str = "factory_app_tests::shutdown::supervisor_exit_and_restart_keep_live_worker_ownership_cas_382b";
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
        gateway_routed: false,
    };
    daemon.app.set_factory_session_name_for_test(SESSION);
    daemon.app.mux.set_supervisor_launch(launch.clone());
    assert!(daemon.app.mux.restart_supervisor(&[], None).unwrap().is_none());
    let first_pid = daemon.app.mux.pane_process_group_id(&supervisor).unwrap();
    let team = crate::ui::factory::daemon::runtime::teams::TeamsManager::new(SESSION);
    team.init_team_config(&[], dir.path(), &HashMap::new(), "first-lead").unwrap();
    let team_config = team.teams_dir().join("config.json");
    daemon.teams = Some(team);

    let worker = "kept-worker";
    let metadata = crate::ui::factory::session::create_metadata(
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
    // Each supervisor's own MCP server: its pane's environment, and no SessionStart hook.
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", &supervisor);
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_SESSION_ID", "supervisor-before");
    let server = || crate::mcp::tools::service::CasService::new(
        crate::mcp::CasCore::with_daemon(cas_dir.clone(), None, None), #[cfg(feature = "mcp-proxy")] None,
    );
    let whoami = || rmcp::handler::server::wrapper::Parameters(
        serde_json::from_value(serde_json::json!({"action": "whoami"})).unwrap(),
    );
    let before = server();
    before.coordination(whoami()).await.unwrap();
    assert!(before.inner.resolve_live_supervisor_authority().is_ok());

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

    env.set("CAS_SESSION_ID", &lead);
    let after = server();
    after.coordination(whoami()).await.expect("the first call recognizes the current supervisor");
    assert_eq!(after.inner.resolve_live_supervisor_authority().unwrap().id, lead);
    assert!(before.inner.resolve_live_supervisor_authority().is_err(), "the replaced supervisor stays refused");
    assert_eq!(agents.get("supervisor-before").unwrap().status, cas_types::AgentStatus::Shutdown);
    let kept = agents.get(&registration.id).unwrap();
    assert_eq!(kept.status, registration.status);
    assert_eq!(kept.factory_session.as_deref(), Some(SESSION));
    assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().agent_id, registration.id);
    assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(worker));

    crate::supervisor_continuity::record_end(&cas_dir, &lead, Some("prompt_input_exit")).unwrap();
    agents.unregister(&lead).unwrap();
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
    let fresh = handoffs.iter().find(|handoff| handoff.agent_id == lead).unwrap();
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
#[test]
fn shutdown_module_and_env_policy_pass_without_local_harnesses_cas_c1a2() {
    if std::env::var_os("CAS_C1A2_CLEAN_SUITE").is_some() {
        return; // The child runs this same module; do not recursively spawn it.
    }
    let home = tempfile::tempdir().unwrap();
    for filter in [
        "factory_app_tests::shutdown::",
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

/// The same stop operation backs shutdown and same-name replacement. Both must
/// drop regenerable scratch output while preserving the checkout and its proof.
#[tokio::test]
async fn shutdown_and_replacement_reclaim_scratch_target_cas_2e6e() {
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
