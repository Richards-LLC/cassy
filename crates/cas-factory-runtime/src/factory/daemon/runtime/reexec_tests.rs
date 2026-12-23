//! Refusal must leave the running session's handles and terminal untouched.
use super::test_mcp_hooks::test_hooks;
use super::provisioning_tests::daemon;
use cas_mux::{Pane, PaneKind, Pty, PtyConfig, SupervisorCli};
use std::os::fd::AsRawFd;

#[tokio::test(flavor = "current_thread")]
pub async fn refused_reexec_preflight_leaves_live_session_untouched() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let mut daemon = daemon(&root);
    let pty = Pty::spawn(
        "kept",
        PtyConfig {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                "read line; printf '%s\\n' \"$line\"; read end".into(),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let mut pane =
        Pane::with_pty("kept", PaneKind::Worker, pty, 24, 80, SupervisorCli::Codex).unwrap();
    pane.feed(b"scrollback before refusal\r\n").unwrap();
    let pid = pane.process_group_id().unwrap();
    let before = pane.dump_viewport().unwrap();
    daemon.app.mux.add_pane(pane);
    let fd = daemon.listener.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    let error = daemon
        .reexec(
            std::path::Path::new("/usr/bin/false"),
            "next",
            None,
            "refusal",
        )
        .await
        .unwrap_err();

    assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, flags);
    let pane = daemon.app.mux.get_mut("kept").unwrap();
    assert_eq!(pane.process_group_id(), Some(pid));
    assert_eq!(pane.dump_viewport().unwrap(), before);
    assert_eq!(unsafe { libc::kill(pid as i32, 0) }, 0);
    pane.deliver_user_input(b"still-live\r", cas_mux::UserInputKind::KeyStream)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            pane.drain_output();
            if pane.dump_viewport().unwrap().contains("still-live") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    pane.kill_tree_force();
}

#[tokio::test(flavor = "current_thread")]
pub async fn reexec_names_timed_out_cleanup_without_releasing_name_cas_624d2() {
    use crate::factory::app::render_and_ops::epic_workers::{
        CrashCleanupOutcome, WorkerCleanupJob, WORKER_CLEANUP_DEADLINE, WORKER_CLEANUP_WARN_AFTER,
        crash_cleanup_io,
    };
    use super::super::PendingSpawn;
    use super::relay_jobs::{PendingCrashCleanup, RelayOutput};
    use std::time::{Duration, Instant};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    let repo = root.parent().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
        "commit", "--allow-empty", "-qm", "fixture"]);
    for worker in ["held-worker", "completed-crash"] {
        git(&["worktree", "add", "-qb", &format!("factory/{worker}"), worker]);
    }
    let mut daemon = daemon(&root);
    daemon.app.set_factory_session("held-session".into());
    let candidate = root.join("candidate");
    std::fs::write(&candidate, "#!/bin/sh\nprintf '%s\n' '{\"supported_schemas\":[1]}'\n").unwrap();
    std::fs::set_permissions(&candidate, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let (finish_spawn, wait_spawn) = tokio::sync::oneshot::channel::<()>();
    daemon.spawn_task = Some(("booting-worker".into(), Some(4242), None, None,
        tokio::spawn(async move {
            let _ = wait_spawn.await;
            Err(anyhow::anyhow!("fixture provisioning completed"))
        })));
    daemon.spawn_started_at = Some(Instant::now());
    daemon.app.add_pending_worker("booting-worker".into(), true);

    let error = daemon.reexec(&candidate, "next", None, "active-spawn").await.unwrap_err().to_string();
    assert!(error.contains("booting-worker"), "{error}");
    assert!(error.contains("4242"), "{error}");
    assert!(daemon.spawn_task.is_some());

    let lock_path = root.join("mutator.lock");
    let held_lock = std::fs::File::create(&lock_path).unwrap();
    fs2::FileExt::lock_exclusive(&held_lock).unwrap();
    let lock_probe = std::fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap();
    let (finish_cleanup, wait_cleanup) = std::sync::mpsc::channel::<()>();
    let mut job = WorkerCleanupJob::new("held-worker".into(), std::thread::spawn(move || {
        let _ = wait_cleanup.recv();
        drop(held_lock);
        CrashCleanupOutcome { worktree: None }
    }));
    let occurrence = job.occurrence.clone();
    job.started = Instant::now() - WORKER_CLEANUP_WARN_AFTER;
    daemon.app.register_worker_cleanup(job);
    daemon.app.warn_worker_cleanups_at(Instant::now());
    daemon.app.mark_worker_crashed_in_memory("crashed-worker");
    daemon.pending_spawns.push_back(PendingSpawn::Named {
        request_id: Some(4343), name: "queued-worker".into(), isolate: true,
        spec: None, task_id: None,
    });

    let error = daemon.reexec(&candidate, "next", None, "mixed").await.unwrap_err().to_string();
    // These are caller identities, independent of the diagnostic wording.
    for identity in ["booting-worker", "4242", "held-worker", occurrence.as_str(), "queued-worker", "4343"] {
        assert!(error.contains(identity), "missing blocker {identity}: {error}");
    }
    // GH #2356: a reservation no job carries cannot finish, so it neither
    // blocks nor stays held.
    assert!(!error.contains("crashed-worker"), "{error}");
    assert!(!daemon.app.crash_cleanup_pending("crashed-worker"));
    assert!(!daemon.spawn_task.as_ref().unwrap().4.is_finished());
    assert!(daemon.app.worker_worktree_cleanups_pending());
    assert!(daemon.app.crash_cleanup_pending("held-worker"));
    assert_eq!(daemon.app.pending_workers.len(), 1);
    assert_eq!(daemon.pending_spawns.len(), 1);

    drop(finish_spawn);
    assert!(daemon.spawn_task.take().unwrap().4.await.unwrap().is_err());
    daemon.pending_spawns.clear();
    daemon.app.pending_workers.clear();
    let error = daemon.app.prepare_handoff().await.err().unwrap().to_string();
    assert!(error.contains(&occurrence), "{error}");
    for worker in ["held-worker", "completed-crash"] {
        git(&["worktree", "remove", worker]);
        git(&["branch", "-d", &format!("factory/{worker}")]);
        assert!(!repo.join(worker).exists());
    }
    let crash = daemon.app.mark_worker_crashed_in_memory("completed-crash");
    let crash_key = super::queue_and_events::worker_crash_cleanup_key("completed-crash", chrono::Utc::now());
    daemon.relay_jobs.crash_cleanups.insert(crash_key.clone(), PendingCrashCleanup {
        worker: "completed-crash".into(), at: None, record_key: None, cleanup: crash.clone(), attempts: 1,
    });
    let error = daemon.reexec(&candidate, "next", None, "manual-removal").await.unwrap_err().to_string();
    assert!(error.contains(&occurrence), "{error}");
    assert!(error.contains(&crash_key), "{error}");
    assert!(daemon.app.crash_cleanup_pending("held-worker"));
    assert!(daemon.app.crash_cleanup_pending("completed-crash"));
    assert_eq!(
        fs2::FileExt::try_lock_exclusive(&lock_probe).unwrap_err().kind(),
        fs2::lock_contended_error().kind(),
    );

    let cleanup_key = crash_key.clone();
    assert!(daemon.relay_jobs.submit_blocking_write(&mut daemon.queue_jobs, &crash_key, move || {
        RelayOutput::WorkerCrashCleaned { cleanup_key, outcome: crash_cleanup_io(&crash) }
    }));
    drop(finish_cleanup);
    tokio::time::timeout(Duration::from_secs(5), async {
        while daemon.app.worker_cleanup_threads_running() {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    daemon.pending_spawns.push_back(PendingSpawn::Named {
        request_id: Some(4343), name: "queued-worker".into(), isolate: true,
        spec: None, task_id: None,
    });
    let error = daemon.reexec(&candidate, "next", None, "completed").await.unwrap_err().to_string();
    assert!(error.contains("queued-worker"), "{error}");
    assert!(!error.contains(&occurrence), "{error}");
    assert!(!error.contains(&crash_key), "{error}");
    daemon.pending_spawns.clear();
    assert!(!daemon.app.worker_worktree_cleanups_pending());
    assert!(!daemon.app.crash_cleanup_pending("held-worker"));
    assert!(!daemon.app.crash_cleanup_pending("completed-crash"));
    assert!(!daemon.relay_jobs.crash_cleanups.contains_key(&crash_key));
    fs2::FileExt::try_lock_exclusive(&lock_probe).unwrap();
    // With nothing live left, an unowned reservation does not stop the handoff.
    daemon.app.mark_worker_crashed_in_memory("leaked-worker");
    daemon.app.prepare_handoff().await.unwrap();
    assert!(!daemon.app.crash_cleanup_pending("leaked-worker"));

    // cas-c7bf: four cleanups wedged for 13 h refused every reexec. Past its
    // deadline a job is marked failed, releases its name and is reported, not
    // listed as a blocker. While its thread still runs, a recycle of that name
    // fails at once instead of queueing behind it forever.
    let (_release_wedged, wedged) = std::sync::mpsc::channel::<()>();
    let job = WorkerCleanupJob::new("wedged-worker".into(), std::thread::spawn(move || {
        let _ = wedged.recv();
        CrashCleanupOutcome { worktree: None }
    }));
    let wedged_occurrence = job.occurrence.clone();
    daemon.app.register_worker_cleanup(job);
    daemon.pending_spawns.push_back(PendingSpawn::Recycle {
        request_id: 4545, name: "wedged-worker".into(), spec: None,
        dead_worker_recovery: false, stopped: true, hold_until: None,
    });
    daemon.process_pending_spawns().await;
    assert_eq!(daemon.pending_spawns.len(), 1, "before its deadline the recycle waits");
    assert_eq!(daemon.app.expire_worker_cleanups_at(Instant::now() + WORKER_CLEANUP_DEADLINE).len(), 1);
    assert!(!daemon.app.crash_cleanup_pending("wedged-worker"));
    daemon.process_pending_spawns().await;
    assert!(daemon.pending_spawns.is_empty());
    // Its thread still runs, so a same-name spawn starts no provisioner.
    daemon.pending_spawns.push_back(PendingSpawn::Named {
        request_id: None, name: "wedged-worker".into(), isolate: false, spec: None, task_id: None,
    });
    daemon.app.spawning_count += 1;
    daemon.process_pending_spawns().await;
    assert!(daemon.spawn_task.is_none() && daemon.pending_spawns.is_empty());
    daemon.pending_spawns.push_back(PendingSpawn::Named {
        request_id: Some(4444), name: "queued-worker".into(), isolate: true,
        spec: None, task_id: None,
    });
    let error = daemon.reexec(&candidate, "next", None, "wedged").await.unwrap_err().to_string();
    let (blocking, cleared) = error.split_once("Marked failed:").expect(&error);
    assert!(blocking.contains("4444") && !blocking.contains(&wedged_occurrence), "{error}");
    assert!(cleared.contains(&wedged_occurrence), "{error}");
    daemon.pending_spawns.clear();
    let cleared = daemon.app.ensure_reexec_jobs_idle(Vec::new(), []).unwrap();
    assert!(cleared.len() == 1 && cleared[0].contains(&wedged_occurrence), "{cleared:?}");
    daemon.app.prepare_handoff().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
pub async fn reexec_refuses_while_spawn_ingress_holds_a_dequeued_batch_cas_c7bf() {
    use super::queue_control_jobs::SpawnPollRequest;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    let mut daemon = daemon(&root);
    let candidate = root.join("candidate");
    std::fs::write(&candidate, "#!/bin/sh\nprintf '%s\n' '{\"supported_schemas\":[1]}'\n").unwrap();
    std::fs::set_permissions(&candidate, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let id = crate::store::open_spawn_queue_store(&root).unwrap()
        .enqueue_spawn(1, &[], false, None, Some("provision-test"), None).unwrap();
    // The poll marks the row processed; control has not taken the batch yet.
    let mut ingress = std::mem::take(&mut daemon.queue_jobs.spawn_ingress);
    ingress.advance(&mut daemon.queue_jobs, || SpawnPollRequest {
        cas_dir: root.clone(), session: "provision-test".into(), supervisor: "lead".into(),
        scan_stalls: false, reported: Default::default(),
    }, std::time::Instant::now());
    daemon.queue_jobs.spawn_ingress = ingress;
    let error = daemon.reexec(&candidate, "next", None, "held").await.unwrap_err().to_string();
    assert_eq!(error, format!("Spawn batch in flight (spawn requests {id}); retry reexec"));

    // Once control has the batch and has run it, reexec passes the guard and
    // reaches the rollback pin, blocked here so the test image is never replaced.
    daemon.enqueue_spawn_requests().unwrap();
    assert_eq!(daemon.pending_spawns.len(), 1);
    daemon.pending_spawns.clear();
    let versions = env.home().join(".local/lib/cassy/hub/versions");
    std::fs::create_dir_all(versions.parent().unwrap()).unwrap();
    std::fs::write(&versions, "").unwrap();
    let error = daemon.reexec(&candidate, "next", None, "delivered").await.unwrap_err();
    let io = error.downcast_ref::<std::io::Error>().unwrap_or_else(|| panic!("{error:#}"));
    assert_eq!(io.kind(), std::io::ErrorKind::AlreadyExists, "{error:#}");
}

pub async fn finish_exec_probe(
    daemon: &mut super::super::FactoryDaemon,
    receipt: &super::super::reexec::ReexecReceipt,
) -> anyhow::Result<()> {
    let root = daemon.app.cas_dir().to_path_buf();
    let before: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("before.json"))?)?;
    assert_eq!(before["pid"].as_u64(), Some(std::process::id() as u64));
    assert_eq!(
        before["argv"],
        serde_json::to_value(std::env::args_os().collect::<Vec<_>>())?
    );
    let state = daemon.build_session_state();
    let scrollback = daemon.build_scrollback(&state);
    let panes = before["panes"].as_array().unwrap();
    for original in panes {
        let name = original[0].as_str().unwrap();
        let replay: Vec<u8> = scrollback
            .get(name)
            .expect("reconnecting clients need the adopted pane replay")
            .iter()
            .flatten()
            .copied()
            .collect();
        assert!(
            String::from_utf8_lossy(&replay).contains(&format!("{name} history 0")),
            "reconnecting clients must retain historical lines"
        );
        let pane = daemon.app.mux.get_mut(name).unwrap();
        assert_eq!(
            pane.process_group_id(),
            original[1].as_u64().map(|pid| pid as u32)
        );
        assert!(pane.scrollback_info().total_scrollback > 4);
        let payload = format!("after-{name}");
        pane.deliver_user_input(
            format!("{payload}\r").as_bytes(),
            cas_mux::UserInputKind::KeyStream,
        )
        .await?;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                pane.drain_output();
                if pane
                    .dump_viewport()
                    .unwrap()
                    .contains(&format!("received:{payload}"))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
    }
    for pane in daemon.app.mux.panes_mut() {
        pane.kill_tree_force();
    }
    std::fs::write(root.join("after.json"), serde_json::to_vec(receipt)?)?;
    Ok(())
}
